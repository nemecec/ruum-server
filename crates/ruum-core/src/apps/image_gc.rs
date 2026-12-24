//! The app images in the cluster registry: their sweep, their quota and their erasure (card
//! REG-CAP; backlog T-287 and I613-4; `docs/STEP3.md` "App images: sweep, quota, erasure").
//!
//! The registry keeps every manifest (its retention policy never deletes one, card APPS-STG):
//! only the platform knows which images can still run, so only the platform deletes them,
//! through [`ImageRegistry`] with a registry user of its own that may read and delete app
//! images and nothing else (no push, no base images).
//!
//! # What stays
//!
//! An image stays while a deployment of its app that names it (by its digest, or by the tag of
//! its build) is kept ([`ImageDeployment::keep`]): a live deployment of the release history (the
//! versions that a rollback offers, `listVersions`), a preview that
//! has not ended (`pending`, `running`, `ready`), or a deployment whose sandbox slot still runs
//! (so a live sandbox never loses its image, also after its preview ended). A trashed app keeps
//! its images (it can be restored); a purge deletes them. A row that is no longer kept still
//! protects its image for the grace time ([`IMAGE_GRACE`]) after a sweep first saw it so: a
//! publish or a sandbox wake that read it just before it ended finishes in that time (Kimi
//! review of REG-CAP, findings 1 and 2), and a publish checks its image again right before the
//! release commits. The sweep deletes the images of an app under the app's live switch, with
//! the rows read again under it, so it never runs between that check and the release.
//!
//! # The sweep
//!
//! [`AppService::sweep_images`] works on one tenant: it lists the tenant's repositories and their
//! tagged images **first**, then reads the tenant's deployment rows. A build pushes only after its
//! row exists, so a listed tag whose row is missing belongs to no deployment that can come back
//! (a purged app's, or a row that is gone). An image goes when no kept row names it: the tagged
//! image of a failed, expired, superseded or rolled back preview, the image a build pushed after
//! its preview ended (it was never recorded), and the recorded digest of an ended row (also an
//! untagged image pushed before this card). Each ended row is marked once
//! ([`AppStore::mark_images_swept`]) so later sweeps skip it. A row can only stop being kept,
//! never start again (a preview that ended never comes back; a release stays while its app
//! exists), so a row read after the registry list never needs an image the sweep deletes.
//!
//! [`AppService::sweep_images_all`] runs the sweep for every tenant that has a repository, each
//! tenant on its own. It runs every [`IMAGE_SWEEP_EVERY`] in a task of the preview sweeper, and
//! on demand (`ruum-server registry-sweep`). A missing row alone never erases much (review of
//! REG-CAP, change 3; a server started against a wrong or restored database sees many rows
//! missing): the repositories of a tenant whose row is missing stay, with an error log, until
//! `ruum-server registry-sweep <tenant>` ([`AppService::sweep_images`], the runbook of an
//! erasure request) erases them; the repository of an app whose row is missing (a build that
//! pushed after the purge of its app) goes after the grace time, and only while one run finds
//! at most [`GHOST_BRAKE`] missing tenants and apps together.
//!
//! # Quota and headroom
//!
//! Before a node22 build is admitted (before the `202` of `createAppDeployment`, and again in the
//! stage `build` once a build slot is held), [`AppService::check_image_room`] measures:
//!
//! - the tenant's app images: the bytes of its repositories, each blob once per repository
//!   ([`super::super::runtime::images::repo_bytes`]). With the room for one more build
//!   ([`ImageRoom::reserve`]) it must stay within [`ImageRoom::tenant_quota`], else
//!   `403 quota_exceeded`;
//! - every tenant's app images together (measured at most every [`TOTAL_MAX_AGE`] per process):
//!   with the reserve within [`ImageRoom::budget`], else `409 conflict` (`registry_full`), so a
//!   full registry stops new builds before pushes fail for every tenant.
//!
//! A registry that does not answer is `409 conflict` (`registry_unavailable`): fail closed. The
//! numbers are provisional ([`TENANT_IMAGE_QUOTA`], [`REGISTRY_BUDGET`], [`BUILD_RESERVE`]) until
//! they are measured. Two builds of one tenant that run at the same time can each pass the check,
//! so a tenant can pass its quota by at most one build per build slot it holds (one by default).
//!
//! # Erasure
//!
//! The purge of an app deletes every image of its repository ([`ImagePurge`], a purge hook of the
//! provider; a registry error keeps the app rows, and the platform delivers the hook again). A
//! deleted tenant's repositories go with `ruum-server registry-sweep <tenant>`. Both delete
//! manifests: the bytes of their layers stay on the registry volume until the registry's
//! garbage collection removes the blobs that no manifest names (zot: `gcDelay` 24 h after the
//! push, checked every `gcInterval` of 6 h, so within about 30 hours; zot counts blob age;
//! `docs/STEP3.md`).

use super::AppService;
use super::store::{ImageClock, ImageDeployment};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::runtime::images::{ImageRegistry, ImageRepo, StoredImage, repo_bytes};
use crate::runtime::{OciDigest, RuntimeError};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The registry bytes a tenant's app images may use (provisional: 2 GiB, a tenth of the staging
/// volume; to be measured).
pub const TENANT_IMAGE_QUOTA: u64 = 2 * 1024 * 1024 * 1024;

/// The registry bytes that the app images of all tenants may use together (provisional: 14 GiB
/// of the 20 GiB staging volume; the rest holds the base images, the blobs of deleted manifests
/// until the registry's garbage collection runs, and failed pushes).
pub const REGISTRY_BUDGET: u64 = 14 * 1024 * 1024 * 1024;

/// The room a new build needs: the largest output a build may push (`RUUM_BUILD_OUTPUT_MAX`,
/// default 64 MiB) and the base layers it brings into a new repository (provisional: 64 MiB).
pub const BUILD_RESERVE: u64 = 128 * 1024 * 1024;

/// How often the server sweeps the app images of every tenant.
pub const IMAGE_SWEEP_EVERY: Duration = Duration::from_secs(15 * 60);

/// How long one server holds the platform-wide image sweep lease without renewal (backlog T-303).
pub const IMAGE_SWEEP_LEASE: Duration = Duration::from_secs(5 * 60);

/// Minimum pause between completed platform-wide image sweeps so two replicas never sweep twice
/// in the same window (backlog T-303).
pub const IMAGE_SWEEP_COOLDOWN: Duration = Duration::from_secs(14 * 60);

/// How many candidate image digests the sweep deletes per hold of an app's live switch before
/// releasing the switch so a waiting publish or rollback can proceed (backlog T-303).
pub const SWEEP_DELETE_BATCH: usize = 5;

/// How long a server waits after its start before its first sweep.
pub const IMAGE_SWEEP_FIRST_DELAY: Duration = Duration::from_secs(5 * 60);

/// How old the measure of all tenants' images may be when a build is admitted.
pub const TOTAL_MAX_AGE: Duration = Duration::from_secs(60);

/// The base layers a build may bring into a new repository (provisional: 64 MiB, the node22
/// base image); with the largest build output it is the room a build needs.
pub const BASE_ALLOWANCE: u64 = 64 * 1024 * 1024;

/// The most kept rows without a listed image that one sweep asks the registry about per tenant
/// (card APP-HEAL).
pub const HEAL_CHECKS_PER_SWEEP: usize = 20;

/// The most rebuilds of lost images that one sweep begins per tenant (card APP-HEAL); the
/// tenant's bound of rebuilds holds on top of it ([`super::image_heal::BACKGROUND_SHARE`]).
pub const HEALS_PER_SWEEP: u64 = 2;

/// How long the sweep waits for the live switch of an app; a busy app waits for the next sweep.
pub const SWEEP_SWITCH_WAIT: Duration = Duration::from_secs(2);

/// How many deletes of one app's images may fail in a row before the sweep stops the rest of the
/// app for this run (card SWEEP-FIX; provisional): the sweep holds the app's live switch.
pub const DELETE_FAILURES_MAX: usize = 3;

/// The longest time the sweep deletes one app's images in one run, under the app's live switch
/// (card SWEEP-FIX; provisional). A delete still running at the end is stopped (Kimi review of
/// SWEEP-FIX, round 3, finding 3); the rest wait for the next run.
pub const DELETE_BUDGET: Duration = Duration::from_secs(120);

/// A new random order of `digests` for one delete run ([`delete_images`]). Each run draws its
/// own order, so no digest has a fixed place behind others: digests that the registry refuses
/// for good, new candidates that fail, or a delete that hangs until the budget ends cannot keep
/// another image from its delete for ever. With `n` candidates, of which some always fail, each
/// other one is tried in a run with a chance of at least `DELETE_FAILURES_MAX / n` (at least
/// `1 / n` when a hanging delete ends the run). No state: nothing to keep across runs, replicas
/// or restarts, and the same rule for the sweep, an app's purge and a tenant's erasure (review
/// of SWEEP-FIX, change 1; Kimi review of SWEEP-FIX, rounds 4 to 8, where orders kept in memory
/// were reset by restarts, other callers or memory bounds).
fn shuffled(digests: &[OciDigest]) -> Vec<&OciDigest> {
    let mut order: Vec<&OciDigest> = digests.iter().collect();
    for i in (1..order.len()).rev() {
        let j = (rand::random::<u64>() % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    order
}

/// How long a deployment must not have been kept before the sweep deletes its image: longer
/// than a publish or a sandbox wake that read the deployment just before it ended needs
/// (provisional: 1 hour; a publish checks the image again before it commits). The periodic
/// sweep also waits this long before it erases the repository of an app whose row is missing.
pub const IMAGE_GRACE: Duration = Duration::from_secs(60 * 60);

/// How long the stage `build` waits for this server's room to check and push one more image
/// ([`ImageRoom::pushes`]); then it fails as "try again", as the builder does when its own build
/// slots stay busy (the same wait, 120 s).
pub const IMAGE_GATE_WAIT: Duration = Duration::from_secs(120);

/// The most repositories with a missing tenant or app row that one periodic sweep accepts as
/// purged or deleted (provisional). When it finds more, it erases none of them and logs an
/// error: so many missing rows point to a wrong or restored database, not to purges (review of
/// REG-CAP, change 3).
pub const GHOST_BRAKE: usize = 3;

/// How long a `pending` or `running` deployment counts as a build that may still push (the
/// build timeout is 10 minutes, the wait for a build slot shorter; provisional: 2 hours). The
/// purge of an app waits for such builds.
pub const BUILD_DRAIN: Duration = Duration::from_secs(2 * 60 * 60);

/// The limits and times of the app images (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageRoom {
    pub tenant_quota: u64,
    pub budget: u64,
    pub reserve: u64,
    pub grace: Duration,
    pub drain: Duration,
    /// The builds of this server that may be between their last room check and the end of
    /// their push at the same time (the builder's `RUUM_BUILD_MAX_PARALLEL`, default 1): so
    /// the registry budget can be passed by at most this many builds per server (Kimi
    /// re-check of the REG-CAP fixes).
    pub pushes: u32,
}

impl Default for ImageRoom {
    fn default() -> Self {
        Self {
            tenant_quota: TENANT_IMAGE_QUOTA,
            budget: REGISTRY_BUDGET,
            reserve: BUILD_RESERVE,
            grace: IMAGE_GRACE,
            drain: BUILD_DRAIN,
            pushes: 1,
        }
    }
}

impl ImageRoom {
    /// The defaults with the room of a build whose output may be `output_max` bytes (Kimi
    /// review of REG-CAP, finding 8: `RUUM_BUILD_OUTPUT_MAX` can be raised).
    pub fn for_output(output_max: u64) -> Self {
        Self {
            reserve: output_max.saturating_add(BASE_ALLOWANCE).max(BUILD_RESERVE),
            ..Self::default()
        }
    }

    /// These limits with `pushes` builds of this server between their last room check and the
    /// end of their push (at least 1).
    pub fn with_pushes(self, pushes: u32) -> Self {
        Self {
            pushes: pushes.max(1),
            ..self
        }
    }

    fn clock(&self) -> ImageClock {
        ImageClock {
            grace: self.grace,
            drain: self.drain,
        }
    }
}

/// The app images of the server: the registry, the limits and the last measure of all tenants.
pub(crate) struct Images {
    pub(super) registry: Arc<dyn ImageRegistry>,
    room: ImageRoom,
    total: std::sync::Mutex<Option<(u64, Instant)>>,
    /// The repositories of an app whose row is missing, with the time the periodic sweep of
    /// this process first saw them so (their grace time, [`ImageRoom::grace`]).
    ghosts: std::sync::Mutex<HashMap<ImageRepo, Instant>>,
    /// The builds of this server between their last room check and the end of their push
    /// ([`ImageRoom::pushes`] permits).
    gate: Arc<tokio::sync::Semaphore>,
}

/// What one sweep did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageSweepReport {
    /// Manifests deleted.
    pub deleted: u64,
    /// The bytes of the deleted images, as their repositories counted them (blobs that another
    /// image of the repository still names stay).
    pub bytes: u64,
    /// Deployments marked as swept.
    pub marked: u64,
    /// Repositories erased whole (a purged app's or a deleted tenant's).
    pub erased: u64,
    /// Tenants whose sweep failed (left for the next run).
    pub failed: u64,
    /// Manifest deletes that failed (logged; the others of the run still ran, and the rows
    /// whose image they were stay unmarked, so the next run tries again; card SWEEP-FIX).
    pub delete_failed: u64,
    /// Repositories that the sweep left although their tenant or app row is missing: a
    /// deleted tenant's (only `ruum-server registry-sweep <tenant>` erases them), an app's
    /// within its grace time, or all of them when the sweep found more than [`GHOST_BRAKE`].
    pub held: u64,
    /// Releases whose lost image this sweep began to rebuild (card APP-HEAL).
    pub rebuilding: u64,
    /// The erasure of a deleted tenant deleted images in this run, so it is not proven yet: a
    /// build that still ran may push after it (card APP-HEAL). It is once a run at least
    /// [`BUILD_DRAIN`] after the deletion finds no image.
    pub unsettled: bool,
    /// Old published releases beyond the retention window that would be reclaimed if
    /// `RUUM_APP_VERSION_RECLAIM` were enabled (card IMAGE-LIFE, backlog T-304).
    pub would_reclaim_releases: u64,
    /// Image manifests of those old releases (not shared with any kept deployment) that would
    /// be deleted if `RUUM_APP_VERSION_RECLAIM` were enabled.
    pub would_delete_release_images: u64,
    /// Bytes of those old-release images that would be freed.
    pub would_free_release_bytes: u64,
    /// Repositories of purged apps with a durable purge tombstone (backlog T-301) that stayed
    /// held because `RUUM_APP_TOMBSTONE_ERASE` is off and would be erased if it were enabled.
    pub would_erase_tombstoned: u64,
}

impl std::ops::AddAssign for ImageSweepReport {
    fn add_assign(&mut self, o: Self) {
        self.deleted += o.deleted;
        self.bytes += o.bytes;
        self.marked += o.marked;
        self.erased += o.erased;
        self.failed += o.failed;
        self.delete_failed += o.delete_failed;
        self.held += o.held;
        self.rebuilding += o.rebuilding;
        self.unsettled |= o.unsettled;
        self.would_reclaim_releases += o.would_reclaim_releases;
        self.would_delete_release_images += o.would_delete_release_images;
        self.would_free_release_bytes += o.would_free_release_bytes;
        self.would_erase_tombstoned += o.would_erase_tombstoned;
    }
}

fn registry_unavailable(e: &RuntimeError) -> Error {
    tracing::warn!(error = %e, "the registry of app images did not answer");
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the registry of app images did not answer, so nothing was started or changed",
        )
        .with_hint("try again in a minute")
        .with_retry_after(30)
        .with_details(serde_json::json!({ "reason": "registry_unavailable" })),
    )
}

/// Why a measure failed: the registry (the build is refused, fail closed) or the store.
enum Measure {
    Registry(RuntimeError),
    Store(Error),
}

fn registry_error(e: RuntimeError) -> Error {
    Error::Internal(format!("the registry of app images: {e}"))
}

/// `403 quota_exceeded`: the tenant's app images use their quota.
pub(crate) fn image_quota_exceeded(used: u64, room: &ImageRoom) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::QuotaExceeded,
            format!(
                "the app images of this space use {used} of {} bytes, and a new build needs room \
                 for {} more",
                room.tenant_quota, room.reserve
            ),
        )
        .with_hint(
            "delete previews or apps you do not need: the image of an ended preview goes at the \
             next sweep (within 15 minutes); published versions stay for a rollback",
        )
        .with_details(serde_json::json!({
            "scope": "app_images",
            "used_bytes": used,
            "quota_bytes": room.tenant_quota,
            "needed_bytes": room.reserve,
        })),
    )
}

/// `409 conflict`: the version's image or static files were reclaimed to make room, so a
/// rollback cannot restore it (card IMAGE-LIFE, decision 0011-2).
pub(crate) fn version_reclaimed(deployment: Uuid) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the files of this version were removed to make room, so you cannot roll back to it",
        )
        .with_hint(
            "choose the live version or one of the last 10 versions, or deploy a new preview",
        )
        .with_details(serde_json::json!({
            "reason": "version_reclaimed",
            "deployment_id": deployment,
        })),
    )
}

/// `409 conflict`: the registry of app images is nearly full for every tenant.
pub(crate) fn registry_full() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the platform's storage for app images is nearly full, so new builds wait until it \
             has room",
        )
        .with_hint(
            "try again later; the platform deletes the images of ended previews every 15 minutes",
        )
        .with_retry_after(600)
        .with_details(serde_json::json!({ "reason": "registry_full" })),
    )
}

impl AppService {
    /// Turns on the sweep, the quota and the erasure of app images (card REG-CAP) with the
    /// registry of the node22 builder. Without it (the laptop, tests) no quota is checked and
    /// nothing is swept; the server turns node22 deployments on only together with it.
    pub fn set_image_registry(&self, registry: Arc<dyn ImageRegistry>, room: ImageRoom) {
        self.images_required
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *self.images.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Images {
            registry,
            room,
            total: std::sync::Mutex::new(None),
            ghosts: std::sync::Mutex::new(HashMap::new()),
            gate: Arc::new(tokio::sync::Semaphore::new(room.pushes.max(1) as usize)),
        }));
    }

    /// Says that this server's apps may have images in a registry although it may have no
    /// client for it (a Kubernetes runtime: a builder without the sweep user, or with the
    /// builder turned off after it built images): the purge of an app with images then fails
    /// and is delivered again, instead of leaving images that no row names any more (Kimi
    /// review of REG-CAP, finding 3, and Kimi re-review, finding 1).
    pub fn require_image_registry(&self) {
        self.images_required
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn images_required(&self) -> bool {
        self.images_required
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the app images have a registry ([`AppService::set_image_registry`]).
    pub fn has_image_registry(&self) -> bool {
        self.images().is_some()
    }

    pub(crate) fn images(&self) -> Option<Arc<Images>> {
        self.images
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The repositories of `tenant`.
    async fn tenant_repos(images: &Images, tenant: TenantId) -> Result<Vec<ImageRepo>> {
        let mut repos: Vec<ImageRepo> = images
            .registry
            .repositories()
            .await
            .map_err(registry_error)?
            .into_iter()
            .filter(|r| r.tenant == tenant)
            .collect();
        repos.sort();
        repos.dedup();
        Ok(repos)
    }

    /// The images of one repository: its tagged images, and the recorded digests of `rows`
    /// (of its app) that no tag lists (images pushed without a tag, before card REG-CAP).
    async fn repo_images(
        images: &Images,
        repo: ImageRepo,
        rows: &[ImageDeployment],
    ) -> std::result::Result<Vec<StoredImage>, RuntimeError> {
        let mut found = images.registry.tagged(repo).await?;
        let mut seen: HashSet<String> = found.iter().map(|i| i.digest.to_string()).collect();
        for row in rows
            .iter()
            .filter(|r| r.app_node_id == repo.app && !r.swept)
        {
            let Some(d) = row.image_digest.as_deref() else {
                continue;
            };
            if !seen.insert(d.to_owned()) {
                continue;
            }
            let Ok(digest) = OciDigest::parse(d) else {
                continue;
            };
            if let Some(i) = images.registry.image(repo, &digest).await? {
                found.push(i);
            }
        }
        Ok(found)
    }

    /// The registry bytes of the tenant's app images.
    pub async fn image_bytes(&self, tenant: TenantId) -> Result<u64> {
        let Some(images) = self.images() else {
            return Ok(0);
        };
        match Self::tenant_bytes(&images, &*self.deps.store, tenant).await {
            Ok(n) => Ok(n),
            Err(Measure::Registry(e)) => Err(registry_error(e)),
            Err(Measure::Store(e)) => Err(e),
        }
    }

    /// The known app repositories of `tenant` derived from its app rows (backlog T-303: avoids
    /// paging the global `_catalog` of every tenant on each `createAppDeployment`).
    async fn tenant_app_repos(
        store: &dyn super::store::AppStore,
        tenant: TenantId,
    ) -> Result<Vec<ImageRepo>> {
        let mut repos = Vec::new();
        let mut after = None;
        loop {
            let page = store.list_app_ids(tenant, after, 500).await?;
            let Some(&last) = page.last() else {
                break;
            };
            for app in page {
                repos.push(ImageRepo { tenant, app });
            }
            after = Some(last);
        }
        Ok(repos)
    }

    async fn tenant_bytes(
        images: &Images,
        store: &dyn super::store::AppStore,
        tenant: TenantId,
    ) -> std::result::Result<u64, Measure> {
        let repos = Self::tenant_app_repos(store, tenant)
            .await
            .map_err(Measure::Store)?;
        if repos.is_empty() {
            return Ok(0);
        }
        let rows = store
            .image_deployments(tenant, None, images.room.clock())
            .await
            .map_err(Measure::Store)?;
        let mut total = 0u64;
        for repo in repos {
            let found = Self::repo_images(images, repo, &rows)
                .await
                .map_err(Measure::Registry)?;
            total = total.saturating_add(repo_bytes(&found));
        }
        Ok(total)
    }

    /// The registry bytes of every tenant's app images, measured at most every
    /// [`TOTAL_MAX_AGE`] by this process: per tenant as [`Self::tenant_bytes`], so the untagged
    /// images that rows recorded count too (Kimi review of REG-CAP, finding 7).
    async fn registry_bytes(
        images: &Images,
        store: &dyn super::store::AppStore,
        fresh: bool,
    ) -> std::result::Result<u64, Measure> {
        if !fresh
            && let Some((bytes, at)) = *images.total.lock().unwrap_or_else(|e| e.into_inner())
            && at.elapsed() < TOTAL_MAX_AGE
        {
            return Ok(bytes);
        }
        let mut by_tenant: BTreeMap<TenantId, Vec<ImageRepo>> = BTreeMap::new();
        for repo in images
            .registry
            .repositories()
            .await
            .map_err(Measure::Registry)?
        {
            by_tenant.entry(repo.tenant).or_default().push(repo);
        }
        let mut total = 0u64;
        for (tenant, mut repos) in by_tenant {
            repos.sort();
            repos.dedup();
            let rows = store
                .image_deployments(tenant, None, images.room.clock())
                .await
                .map_err(Measure::Store)?;
            for repo in repos {
                let found = Self::repo_images(images, repo, &rows)
                    .await
                    .map_err(Measure::Registry)?;
                total = total.saturating_add(repo_bytes(&found));
            }
        }
        *images.total.lock().unwrap_or_else(|e| e.into_inner()) = Some((total, Instant::now()));
        Ok(total)
    }

    /// Refuses a new node22 build when the tenant's app images or the registry have no room
    /// for it (see the module docs). Nothing is checked without an image registry. `fresh`
    /// measures all tenants now instead of using a measure up to [`TOTAL_MAX_AGE`] old: the
    /// stage `build` asks so right before it pushes (Kimi re-review of REG-CAP, finding 3).
    pub(crate) async fn check_image_room(&self, tenant: TenantId, fresh: bool) -> Result<()> {
        let Some(images) = self.images() else {
            return Ok(());
        };
        let room = images.room;
        let used = match Self::tenant_bytes(&images, &*self.deps.store, tenant).await {
            Ok(n) => n,
            Err(Measure::Registry(e)) => return Err(registry_unavailable(&e)),
            Err(Measure::Store(e)) => return Err(e),
        };
        if used.saturating_add(room.reserve) > room.tenant_quota {
            return Err(image_quota_exceeded(used, &room));
        }
        let total = match Self::registry_bytes(&images, &*self.deps.store, fresh).await {
            Ok(n) => n,
            Err(Measure::Registry(e)) => return Err(registry_unavailable(&e)),
            Err(Measure::Store(e)) => return Err(e),
        };
        if total.saturating_add(room.reserve) > room.budget {
            tracing::warn!(
                total,
                budget = room.budget,
                "the registry of app images is nearly full: builds are refused"
            );
            return Err(registry_full());
        }
        Ok(())
    }

    /// A place among the builds of this server between their last room check and the end of
    /// their push ([`ImageRoom::pushes`]): the stage `build` holds it from its room check to
    /// the end of the build, so a build that passed the check never waits in the builder's
    /// queue while others push. `Ok(None)` without an image registry; `Err` after `wait`.
    pub(crate) async fn image_push_place(
        &self,
        wait: Duration,
    ) -> std::result::Result<Option<tokio::sync::OwnedSemaphorePermit>, ()> {
        let Some(images) = self.images() else {
            return Ok(None);
        };
        match tokio::time::timeout(wait, images.gate.clone().acquire_owned()).await {
            Ok(Ok(p)) => Ok(Some(p)),
            _ => Err(()),
        }
    }

    /// Refuses a release whose image is gone from the registry (`409 conflict`, reason
    /// `image_gone`) or cannot be seen (`registry_unavailable`). The caller holds the app's
    /// live switch, which the sweep takes before it deletes images of the app, so the image
    /// cannot go between this check and the release. Nothing without an image registry.
    pub(crate) async fn check_image_present(
        &self,
        tenant: TenantId,
        app: NodeId,
        digest: &str,
    ) -> Result<()> {
        let Some(images) = self.images() else {
            return Ok(());
        };
        let Ok(digest) = OciDigest::parse(digest) else {
            return Ok(());
        };
        // Asks the registry, not a cache: another server may have deleted the image since this
        // one read it.
        match images
            .registry
            .contains(ImageRepo { tenant, app }, &digest)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    "the image of this deployment is no longer in the registry",
                )
                .with_hint("deploy a new preview and publish it")
                .with_details(serde_json::json!({ "reason": "image_gone" })),
            )),
            // Fail closed: a release never commits an image it could not see (Kimi re-check of
            // REG-CAP, finding 1).
            Err(e) => Err(registry_unavailable(&e)),
        }
    }

    /// The sweep of one tenant's app images now (see the module docs), as the operator's
    /// command `ruum-server registry-sweep <tenant>` runs it: the repositories of a deleted
    /// tenant, and of an app of the tenant whose row is missing, go at once (the command names
    /// the tenant, so no grace time and no brake).
    pub async fn sweep_images(&self, tenant: TenantId) -> Result<ImageSweepReport> {
        let Some(images) = self.images() else {
            return Ok(ImageSweepReport::default());
        };
        let repos = Self::tenant_repos(&images, tenant).await?;
        match self.deps.tenants.find(tenant).await {
            Ok(_) => {
                let (report, _) = self
                    .sweep_tenant(&images, tenant, repos, GhostApps::Now)
                    .await?;
                Ok(report)
            }
            // A deleted tenant: its repositories go whole. An erasure that left images is an
            // error, never a success (Kimi review of SWEEP-FIX, 1).
            Err(e) if crate::nodes::rules::is_not_found(&e) => {
                let mut report = self.erase_repos(&images, tenant, &repos, &[]).await?;
                if report.delete_failed > 0 {
                    return Err(Error::Internal(format!(
                        "{} images of a deleted tenant could not be deleted from the registry",
                        report.delete_failed
                    )));
                }
                // A build or a rebuild that ran when the tenant was deleted may push after the
                // listing (Kimi re-check of APP-HEAL): the command says so and is run again.
                let mut left = 0;
                for repo in Self::tenant_repos(&images, tenant).await? {
                    left += images
                        .registry
                        .tagged(repo)
                        .await
                        .map_err(registry_error)?
                        .len();
                }
                if left > 0 {
                    return Err(Error::Internal(format!(
                        "{left} images of a deleted tenant are in the registry after the \
                         erasure (a build pushed meanwhile): run it again"
                    )));
                }
                // One look at the registry proves nothing about a push that is still on its way
                // (Kimi review 2 of APP-HEAL): the caller says that the erasure is not proven.
                report.unsettled = report.deleted > 0;
                Ok(report)
            }
            Err(e) => Err(e),
        }
    }

    async fn sweep_tenant(
        &self,
        images: &Images,
        tenant: TenantId,
        repos: Vec<ImageRepo>,
        ghosts: GhostApps<'_>,
    ) -> Result<(ImageSweepReport, u64)> {
        let reg = &images.registry;
        let store = &self.deps.store;
        let reclaim = self.reclaim_old_versions();
        let mut report = ImageSweepReport::default();
        // The registry first, then the rows (see the module docs).
        let mut listed: Vec<(ImageRepo, Vec<StoredImage>)> = Vec::new();
        for repo in repos {
            let found = reg.tagged(repo).await.map_err(registry_error)?;
            listed.push((repo, found));
        }
        let rows = store
            .image_deployments(tenant, None, images.room.clock())
            .await?;
        let mut tenant_total_before = 0u64;
        for (repo, found) in &listed {
            let mut full = found.clone();
            let mut seen: HashSet<String> = full.iter().map(|i| i.digest.to_string()).collect();
            for row in rows
                .iter()
                .filter(|r| r.app_node_id == repo.app && !r.swept)
            {
                let Some(d) = row.image_digest.as_deref() else {
                    continue;
                };
                if !seen.insert(d.to_owned()) {
                    continue;
                }
                let Ok(digest) = OciDigest::parse(d) else {
                    continue;
                };
                if let Some(i) = reg.image(*repo, &digest).await.map_err(registry_error)? {
                    full.push(i);
                }
            }
            tenant_total_before = tenant_total_before.saturating_add(repo_bytes(&full));
        }
        // Rule 3 (dry-run count): when old-version reclamation is off, count what would be
        // reclaimed without modifying or deleting any old release.
        if !reclaim {
            let dry = count_would_reclaim(&listed, &rows);
            report.would_reclaim_releases += dry.0;
            report.would_delete_release_images += dry.1;
            report.would_free_release_bytes += dry.2;
        }
        // The rows: a row seen not kept for the first time starts its grace time; a row kept
        // again ends it.
        let first_unkept: Vec<Uuid> = rows
            .iter()
            .filter(|r| !effectively_kept(r, reclaim) && !r.unkept && !r.swept)
            .map(|r| r.id)
            .collect();
        store
            .mark_images_unkept(tenant, &first_unkept, true)
            .await?;
        let kept_again: Vec<Uuid> = rows
            .iter()
            .filter(|r| effectively_kept(r, reclaim) && r.unkept)
            .map(|r| r.id)
            .collect();
        store.mark_images_unkept(tenant, &kept_again, false).await?;
        // The candidates per app, from this read: tagged images that no protecting row names,
        // and the recorded images of rows whose grace time passed (also an untagged image
        // pushed before card REG-CAP).
        let plan = deletion_plan_with(&listed, &rows, reclaim);
        for (app, (repo_found, candidates, ripe_rows)) in plan {
            let repo = ImageRepo { tenant, app };
            let app_alive = store.get_app(tenant, app).await?.is_some();
            // A missing app row: its repository goes only when the caller allows it (review of
            // REG-CAP, change 3: a wrong or restored database must not erase live images).
            if !app_alive && !ghosts.may_erase(&repo) {
                if repo_found.is_some() {
                    report.held += 1;
                    if ghosts.would_erase_by_tombstone(&repo) {
                        report.would_erase_tombstoned += 1;
                    }
                }
                continue;
            }
            if !app_alive {
                // A purged app: every image of its repository goes.
                let mut all = candidates;
                if let Some(found) = &repo_found {
                    all.extend(found.iter().map(|i| i.digest.clone()));
                }
                let done = delete_images(reg.as_ref(), repo, &all, DELETE_BUDGET).await;
                if let Some(found) = &repo_found {
                    let before = repo_bytes(found.iter());
                    let after = repo_bytes(found.iter().filter(|i| !done.gone(&i.digest)));
                    report.bytes += before.saturating_sub(after);
                }
                report.deleted += done.deleted;
                report.delete_failed += done.failed.len() as u64;
                if repo_found.is_some() && done.failed.is_empty() {
                    report.erased += 1;
                    if ghosts.tombstone_drained(&repo, images.room.drain) {
                        let _ = store.clear_purge_tombstone(tenant, app).await;
                    }
                }
                if done.deleted > 0 {
                    tracing::info!(%tenant, %app, images = done.deleted, app_alive = false,
                        "deleted app images that no deployment needs");
                }
                let marked: Vec<Uuid> = ripe_rows
                    .into_iter()
                    .filter(|id| {
                        !rows.iter().any(|r| {
                            r.id == *id
                                && r.image_digest
                                    .as_deref()
                                    .and_then(|d| OciDigest::parse(d).ok())
                                    .is_some_and(|d| done.failed.contains(&d))
                        })
                    })
                    .collect();
                store.mark_images_swept(tenant, &marked).await?;
                report.marked += marked.len() as u64;
                continue;
            }

            // An app that exists: delete in small batches under its live switch (backlog T-303),
            // re-reading only this app's rows under each hold, trying never-failed digests first
            // (backlog T-311), and marking old releases reclaimed BEFORE any registry delete
            // (card IMAGE-LIFE, Rule 5).
            let app_rows_initial: Vec<&ImageDeployment> =
                rows.iter().filter(|r| r.app_node_id == app).collect();
            let ordered = order_candidates(&candidates, &app_rows_initial, reclaim);
            let mut app_deleted = 0u64;
            let mut app_gone: HashSet<OciDigest> = HashSet::new();
            let mut app_failed: HashSet<OciDigest> = HashSet::new();
            let mut app_marked_total = 0u64;
            let mut already_marked: HashSet<Uuid> = HashSet::new();
            let mut in_a_row = 0usize;
            let app_start = tokio::time::Instant::now();

            if ordered.is_empty() && ripe_rows.is_empty() {
                continue;
            }
            if ordered.is_empty() {
                // Only ripe rows whose digests are shared with a kept deployment (or None).
                let _switch = match self
                    .lock_live_switch_within(tenant, app, SWEEP_SWITCH_WAIT)
                    .await
                {
                    Ok(l) => l,
                    Err(Error::Api(e)) if e.code == ErrorCode::Conflict => {
                        tracing::info!(%tenant, %app,
                            "a publish of the app runs: its images wait for the next sweep");
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let fresh = store
                    .image_deployments(tenant, Some(app), images.room.clock())
                    .await?;
                let reclaim_ids: Vec<Uuid> = fresh
                    .iter()
                    .filter(|r| !protects_row(r, reclaim) && r.old_release && !r.reclaimed)
                    .map(|r| r.id)
                    .collect();
                store.mark_versions_reclaimed(tenant, &reclaim_ids).await?;
                let still: HashSet<Uuid> = fresh
                    .iter()
                    .filter(|r| !protects_row(r, reclaim) && !r.swept)
                    .map(|r| r.id)
                    .collect();
                let marked: Vec<Uuid> = ripe_rows
                    .into_iter()
                    .filter(|id| still.contains(id))
                    .collect();
                store.mark_images_swept(tenant, &marked).await?;
                report.marked += marked.len() as u64;
                continue;
            }

            let mut busy = false;
            for chunk in ordered.chunks(SWEEP_DELETE_BATCH) {
                let left = DELETE_BUDGET.saturating_sub(app_start.elapsed());
                if in_a_row >= DELETE_FAILURES_MAX || left.is_zero() {
                    for d in chunk {
                        app_failed.insert(d.clone());
                    }
                    continue;
                }
                let _switch = match self
                    .lock_live_switch_within(tenant, app, SWEEP_SWITCH_WAIT)
                    .await
                {
                    Ok(l) => l,
                    Err(Error::Api(e)) if e.code == ErrorCode::Conflict => {
                        tracing::info!(%tenant, %app,
                            "a publish of the app runs: its remaining images wait for the next sweep");
                        busy = true;
                        break;
                    }
                    Err(e) => return Err(e),
                };
                let fresh = store
                    .image_deployments(tenant, Some(app), images.room.clock())
                    .await?;
                let protected =
                    protected_digests_with(&fresh, repo_found.as_deref().unwrap_or(&[]), reclaim);
                let batch_gone: Vec<OciDigest> = chunk
                    .iter()
                    .filter(|d| !protected.contains(*d))
                    .cloned()
                    .collect();
                let batch_set: HashSet<&OciDigest> = batch_gone.iter().collect();
                // Rule 5: commit `artifacts_reclaimed_at` BEFORE deleting any manifest in this
                // batch, so a crash mid-delete never leaves a version that looks usable.
                let reclaim_ids: Vec<Uuid> = fresh
                    .iter()
                    .filter(|r| !protects_row(r, reclaim) && r.old_release && !r.reclaimed)
                    .filter(|r| {
                        r.image_digest
                            .as_deref()
                            .and_then(|d| OciDigest::parse(d).ok())
                            .is_none_or(|d| batch_set.contains(&d) || protected.contains(&d))
                    })
                    .map(|r| r.id)
                    .collect();
                store.mark_versions_reclaimed(tenant, &reclaim_ids).await?;

                let done = delete_images_ordered(
                    reg.as_ref(),
                    repo,
                    &batch_gone,
                    left,
                    &mut in_a_row,
                )
                .await;
                app_deleted += done.deleted;
                for d in &batch_gone {
                    if done.gone(d) {
                        app_gone.insert(d.clone());
                    } else if done.failed.contains(d) {
                        app_failed.insert(d.clone());
                    }
                }
                // T-311: record deployments whose digest actually failed so later sweeps try
                // never-failed candidates first.
                if !done.actually_failed.is_empty() {
                    let failed_rows: Vec<Uuid> = fresh
                        .iter()
                        .filter(|r| !protects_row(r, reclaim) && !r.swept)
                        .filter(|r| {
                            r.image_digest
                                .as_deref()
                                .and_then(|d| OciDigest::parse(d).ok())
                                .is_some_and(|d| done.actually_failed.contains(&d))
                        })
                        .map(|r| r.id)
                        .collect();
                    store
                        .mark_images_delete_failed(tenant, &failed_rows)
                        .await?;
                }
                // Mark rows whose image is gone (or shared with a kept deployment, or none).
                let batch_marked: Vec<Uuid> = fresh
                    .iter()
                    .filter(|r| {
                        !protects_row(r, reclaim)
                            && !r.swept
                            && !already_marked.contains(&r.id)
                            && ripe_rows.contains(&r.id)
                    })
                    .filter(|r| {
                        r.image_digest
                            .as_deref()
                            .and_then(|d| OciDigest::parse(d).ok())
                            .is_none_or(|d| {
                                !done.failed.contains(&d)
                                    && (done.gone(&d) || protected.contains(&d))
                            })
                    })
                    .map(|r| r.id)
                    .collect();
                store.mark_images_swept(tenant, &batch_marked).await?;
                for id in &batch_marked {
                    already_marked.insert(*id);
                }
                app_marked_total += batch_marked.len() as u64;
            }
            if !busy && !app_failed.is_empty() {
                tracing::warn!(tenant = %repo.tenant, app = %repo.app, failed = app_failed.len(),
                    "some app image deletes failed or were deferred: they wait for the next sweep");
            }
            if let Some(found) = &repo_found {
                let before = repo_bytes(found.iter());
                let after = repo_bytes(found.iter().filter(|i| !app_gone.contains(&i.digest)));
                report.bytes += before.saturating_sub(after);
            }
            report.deleted += app_deleted;
            report.delete_failed += app_failed.len() as u64;
            report.marked += app_marked_total;
            if app_deleted > 0 {
                tracing::info!(%tenant, %app, images = app_deleted, app_alive = true,
                    "deleted app images that no deployment needs");
            }
        }
        report.rebuilding += self.heal_lost_releases(tenant, &listed, &rows).await;
        let tenant_total_after = tenant_total_before.saturating_sub(report.bytes);
        Ok((report, tenant_total_after))
    }

    /// The sweep's own inventory of lost images (card APP-HEAL): [`lost_releases`] picks at most
    /// [`HEAL_CHECKS_PER_SWEEP`] releases from the rows the sweep read; each is read in full and
    /// begins a rebuild ([`AppService::request_image_heal`], which asks the registry itself, so
    /// an image pushed without a tag before card REG-CAP counts as held). At most
    /// [`HEALS_PER_SWEEP`] rebuilds begin per tenant and sweep. The count of rebuilds begun.
    async fn heal_lost_releases(
        &self,
        tenant: TenantId,
        listed: &[(ImageRepo, Vec<StoredImage>)],
        rows: &[ImageDeployment],
    ) -> u64 {
        if self.node22().is_none() {
            return 0;
        }
        let mut begun = 0u64;
        for r in lost_releases(listed, rows) {
            if begun >= HEALS_PER_SWEEP {
                break;
            }
            let dep = match self
                .deps
                .store
                .get_deployment(tenant, r.app_node_id, r.id)
                .await
            {
                Ok(Some(dep)) => dep,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(%tenant, deployment = %r.id, error = %e,
                        "the sweep could not read a release whose image it did not list");
                    continue;
                }
            };
            let answer = self
                .request_image_heal(&dep, super::store::HealTrigger::Sweep)
                .await;
            if answer == super::image_heal::HealAnswer::Rebuilding {
                tracing::info!(%tenant, app = %dep.app_node_id, deployment = %dep.id,
                    "the sweep found the image of a release lost: it is rebuilt");
                begun += 1;
            }
        }
        begun
    }

    /// The sweep of every tenant that has a repository (see the module docs): the periodic
    /// sweep, and the command `ruum-server registry-sweep` without a tenant. A tenant whose
    /// sweep fails is left for the next run (logged).
    ///
    /// It erases nothing only because a row is missing, unless the absence is plausible (review
    /// of REG-CAP, change 3): a tenant whose row is missing is never erased here (an error log
    /// names it; `registry-sweep <tenant>` erases it), and the repository of an app whose row
    /// is missing goes only after this process saw it so for the grace time, and only when the
    /// run finds at most [`GHOST_BRAKE`] such tenants and apps together.
    pub async fn sweep_images_all(&self) -> Result<ImageSweepReport> {
        let (report, _) = self.sweep_images_all_inner(None).await?;
        Ok(report)
    }

    /// Runs [`AppService::sweep_images_all`] under the platform-wide image sweep lease so two
    /// server replicas never run the same sweep twice (card IMAGE-LIFE, backlog T-303).
    /// Returns `Ok(None)` when another replica holds the lease or the cooldown has not passed.
    pub async fn sweep_images_all_scheduled(
        &self,
        lease: Duration,
        cooldown: Duration,
    ) -> Result<Option<ImageSweepReport>> {
        if self.images().is_none() {
            return Ok(Some(ImageSweepReport::default()));
        }
        let holder = Uuid::now_v7();
        if !self
            .deps
            .store
            .claim_sweep_lease(super::store::SweepKind::ImageGc, holder, lease)
            .await?
        {
            return Ok(None);
        }
        let res = self.sweep_images_all_inner(Some((holder, lease))).await;
        match res {
            Ok((report, completed)) => {
                if completed
                    && let Err(e) = self
                        .deps
                        .store
                        .finish_sweep_lease(super::store::SweepKind::ImageGc, holder, cooldown)
                        .await
                {
                    tracing::warn!(error = %e, "could not finish the image sweep lease");
                }
                Ok(Some(report))
            }
            Err(e) => {
                let _ = self
                    .deps
                    .store
                    .finish_sweep_lease(super::store::SweepKind::ImageGc, holder, Duration::ZERO)
                    .await;
                Err(e)
            }
        }
    }

    async fn sweep_images_all_inner(
        &self,
        lease_hold: Option<(Uuid, Duration)>,
    ) -> Result<(ImageSweepReport, bool)> {
        let Some(images) = self.images() else {
            return Ok((ImageSweepReport::default(), true));
        };
        let tombstone_erase = self.tombstone_erase();
        let mut by_tenant: BTreeMap<TenantId, Vec<ImageRepo>> = BTreeMap::new();
        for repo in images
            .registry
            .repositories()
            .await
            .map_err(registry_error)?
        {
            by_tenant.entry(repo.tenant).or_default().push(repo);
        }
        let mut total = ImageSweepReport::default();
        // First the missing rows: the tenants and the apps that have a repository but no row.
        let mut live: Vec<(TenantId, Vec<ImageRepo>)> = Vec::new();
        let mut ghost_tenants: Vec<(TenantId, usize)> = Vec::new();
        let mut ghost_apps: HashSet<ImageRepo> = HashSet::new();
        let mut tombstoned: HashMap<ImageRepo, time::OffsetDateTime> = HashMap::new();
        for (tenant, mut repos) in by_tenant {
            repos.sort();
            repos.dedup();
            match self.deps.tenants.find(tenant).await {
                Ok(_) => {}
                Err(e) if crate::nodes::rules::is_not_found(&e) => {
                    ghost_tenants.push((tenant, repos.len()));
                    continue;
                }
                Err(e) => {
                    total.failed += 1;
                    tracing::warn!(%tenant, error = %e, "the sweep of a tenant's app images failed");
                    continue;
                }
            }
            let mut ok = true;
            for repo in &repos {
                match self.deps.store.get_app(tenant, repo.app).await {
                    Ok(Some(_)) => {}
                    Ok(None) => match self.deps.store.purge_tombstone(tenant, repo.app).await {
                        Ok(Some(purged_at)) => {
                            tombstoned.insert(*repo, purged_at);
                            if !tombstone_erase {
                                // Rule 3: while tombstone-based erasure is off, tombstoned
                                // repos still follow the existing brake and grace rules.
                                ghost_apps.insert(*repo);
                            }
                        }
                        Ok(None) => {
                            ghost_apps.insert(*repo);
                        }
                        Err(e) => {
                            total.failed += 1;
                            ok = false;
                            tracing::warn!(%tenant, error = %e,
                                "the sweep of a tenant's app images failed");
                            break;
                        }
                    },
                    Err(e) => {
                        total.failed += 1;
                        ok = false;
                        tracing::warn!(%tenant, error = %e,
                            "the sweep of a tenant's app images failed");
                        break;
                    }
                }
            }
            if ok {
                live.push((tenant, repos));
            }
        }
        let missing = ghost_tenants.len() + ghost_apps.len();
        let braked = missing > GHOST_BRAKE;
        if braked {
            tracing::error!(
                tenants = ghost_tenants.len(),
                apps = ghost_apps.len(),
                brake = GHOST_BRAKE,
                "many app image repositories have no tenant or app row: the sweep erases none of \
                 them (a wrong or restored database?); check the database, then erase deleted \
                 tenants with `ruum-server registry-sweep <tenant>`"
            );
        }
        for (tenant, repos) in &ghost_tenants {
            if !braked {
                tracing::error!(%tenant, repositories = repos,
                    "app images of a tenant whose row is missing: the periodic sweep keeps them; \
                     erase them with `ruum-server registry-sweep <tenant>` once the tenant is \
                     known to be deleted");
            }
            total.held += *repos as u64;
        }
        // The grace time of the missing apps, in this process's memory: a restart starts it
        // again, which only delays an erasure.
        let mut ripe: HashSet<ImageRepo> = {
            let mut seen = images.ghosts.lock().unwrap_or_else(|e| e.into_inner());
            seen.retain(|r, _| ghost_apps.contains(r));
            let now = Instant::now();
            for r in &ghost_apps {
                seen.entry(*r).or_insert(now);
            }
            if braked {
                HashSet::new()
            } else {
                seen.iter()
                    .filter(|(_, at)| at.elapsed() >= images.room.grace)
                    .map(|(r, _)| *r)
                    .collect()
            }
        };
        if tombstone_erase {
            ripe.extend(tombstoned.keys().copied());
        }
        let mut global_bytes = 0u64;
        let mut completed = true;
        for (tenant, repos) in live {
            if let Some((holder, lease)) = lease_hold {
                match self
                    .deps
                    .store
                    .renew_sweep_lease(super::store::SweepKind::ImageGc, holder, lease)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!("the image sweep lost its lease: stopping early");
                        completed = false;
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "could not renew the image sweep lease: stopping early");
                        completed = false;
                        break;
                    }
                }
            }
            match self
                .sweep_tenant(
                    &images,
                    tenant,
                    repos,
                    GhostApps::Ripe {
                        ripe: &ripe,
                        tombstoned: &tombstoned,
                    },
                )
                .await
            {
                Ok((r, bytes_after)) => {
                    total += r;
                    global_bytes = global_bytes.saturating_add(bytes_after);
                }
                Err(e) => {
                    total.failed += 1;
                    tracing::warn!(%tenant, error = %e, "the sweep of a tenant's app images failed");
                }
            }
        }
        // T-303: when the periodic sweep visited every tenant cleanly with no held ghost
        // tenants, update the process's cached global total so `createAppDeployment` reuses it.
        if completed && total.failed == 0 && ghost_tenants.is_empty() {
            *images.total.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((global_bytes, Instant::now()));
        }
        if total.deleted > 0
            || total.erased > 0
            || total.held > 0
            || total.delete_failed > 0
            || total.would_reclaim_releases > 0
            || total.would_erase_tombstoned > 0
        {
            tracing::info!(
                deleted = total.deleted,
                bytes = total.bytes,
                erased = total.erased,
                held = total.held,
                delete_failed = total.delete_failed,
                would_reclaim_releases = total.would_reclaim_releases,
                would_delete_release_images = total.would_delete_release_images,
                would_free_release_bytes = total.would_free_release_bytes,
                would_erase_tombstoned = total.would_erase_tombstoned,
                "swept app images"
            );
        }
        Ok((total, completed))
    }

    /// Deletes every image of `repos` (all of one tenant): their tagged images and the
    /// recorded digests of `rows`.
    async fn erase_repos(
        &self,
        images: &Images,
        tenant: TenantId,
        repos: &[ImageRepo],
        rows: &[ImageDeployment],
    ) -> Result<ImageSweepReport> {
        let mut report = ImageSweepReport::default();
        for repo in repos {
            debug_assert_eq!(repo.tenant, tenant);
            let found = Self::repo_images(images, *repo, rows)
                .await
                .map_err(registry_error)?;
            let digests: Vec<OciDigest> = found.iter().map(|i| i.digest.clone()).collect();
            let done =
                delete_images(images.registry.as_ref(), *repo, &digests, DELETE_BUDGET).await;
            report.deleted += done.deleted;
            report.delete_failed += done.failed.len() as u64;
            report.bytes += repo_bytes(found.iter().filter(|i| done.gone(&i.digest)));
            if done.failed.is_empty() {
                report.erased += 1;
                tracing::info!(%tenant, app = %repo.app, images = done.tried.len(),
                    "erased the app images of a repository");
            }
        }
        Ok(report)
    }

    /// Deletes every image of `app` (the purge of the app): its tagged images and every image
    /// its deployment rows recorded, then checks that no tagged image is left. Fails (and the
    /// platform delivers the purge again) while a build of the app may still push (Kimi review
    /// of REG-CAP, finding 5), and when the app has images but the server has no client of the
    /// registry (finding 3). Nothing on a server without image registry (the laptop, tests).
    pub async fn erase_app_images(&self, tenant: TenantId, app: NodeId) -> Result<u64> {
        let room = self.images().map(|i| i.room).unwrap_or_default();
        let rows: Vec<ImageDeployment> = if self.images_required() {
            self.deps
                .store
                .image_deployments(tenant, Some(app), room.clock())
                .await?
        } else {
            Vec::new()
        };
        let Some(images) = self.images() else {
            if !rows.is_empty() {
                tracing::error!(%tenant, %app,
                    "the purge of an app with images waits: this server has no client of the \
                     registry of app images (RUUM_BUILDER=kubernetes with RUUM_BUILD_SWEEP_USER \
                     and RUUM_BUILD_SWEEP_PASSWORD_FILE)");
                return Err(Error::Api(
                    ApiError::new(
                        ErrorCode::Conflict,
                        "the app has images in the registry, and this server cannot delete them",
                    )
                    .with_hint(
                        "turn the node22 builder on with RUUM_BUILD_SWEEP_USER and \
                         RUUM_BUILD_SWEEP_PASSWORD_FILE",
                    )
                    .with_retry_after(600),
                ));
            }
            return Ok(0);
        };
        // A rebuild of a lost image of the app may still push (card APP-HEAL; Kimi review of
        // APP-HEAL): the purge waits for it as for a build.
        if self.deps.store.image_heal_running(tenant, app).await? {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    "a rebuild of a lost image of this app may still push it, so the purge waits",
                )
                .with_retry_after(60),
            ));
        }
        if rows.iter().any(|r| r.in_flight) {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    "a build of this app may still push its image, so the purge waits",
                )
                .with_retry_after(60),
            ));
        }
        let repo = ImageRepo { tenant, app };
        let erased = self.erase_repos(&images, tenant, &[repo], &rows).await?;
        if erased.delete_failed > 0 {
            // The rows stay, and the platform delivers the purge again.
            return Err(Error::Internal(format!(
                "{} images of a purged app could not be deleted from the registry",
                erased.delete_failed
            )));
        }
        let deleted = erased.deleted;
        let left = images.registry.tagged(repo).await.map_err(registry_error)?;
        if !left.is_empty() {
            return Err(Error::Internal(format!(
                "{} images of a purged app are still in the registry",
                left.len()
            )));
        }
        Ok(deleted)
    }

    /// Runs [`AppService::sweep_images_all_scheduled`] after [`IMAGE_SWEEP_FIRST_DELAY`] and then
    /// every [`IMAGE_SWEEP_EVERY`] (a task of the preview sweeper). Without an image registry it
    /// only waits.
    pub async fn run_image_sweep(self: Arc<Self>) {
        tokio::time::sleep(IMAGE_SWEEP_FIRST_DELAY).await;
        loop {
            if let Err(e) = self
                .sweep_images_all_scheduled(IMAGE_SWEEP_LEASE, IMAGE_SWEEP_COOLDOWN)
                .await
            {
                tracing::warn!(error = %e, "the sweep of app images failed");
            }
            tokio::time::sleep(IMAGE_SWEEP_EVERY).await;
        }
    }

    /// The purge hook of app images (register it with the provider's purge hooks).
    pub fn image_purge(self: &Arc<Self>) -> ImagePurge {
        ImagePurge {
            service: Arc::downgrade(self),
        }
    }
}

/// The kept releases of the release history among `rows` whose recorded digest the listing of
/// the tenant's repositories does not hold (card APP-HEAL): the live ones first, then the newest,
/// at most [`HEAL_CHECKS_PER_SWEEP`]. The bound comes before any read of a full row or question
/// to the registry, so a long release history costs a sweep no more (Kimi review 2 of
/// APP-HEAL).
fn lost_releases<'a>(
    listed: &[(ImageRepo, Vec<StoredImage>)],
    rows: &'a [ImageDeployment],
) -> Vec<&'a ImageDeployment> {
    let held: HashSet<(NodeId, &str)> = listed
        .iter()
        .flat_map(|(r, found)| found.iter().map(move |i| (r.app, i.digest.as_str())))
        .collect();
    let mut lost: Vec<&ImageDeployment> = rows
        .iter()
        .filter(|r| r.keep && r.release && !r.reclaimed)
        .filter(|r| {
            r.image_digest
                .as_deref()
                .is_some_and(|d| OciDigest::parse(d).is_ok() && !held.contains(&(r.app_node_id, d)))
        })
        .collect();
    lost.sort_by_key(|r| (!r.live, std::cmp::Reverse((r.created_at, r.id))));
    lost.truncate(HEAL_CHECKS_PER_SWEEP);
    lost
}

/// Which repositories of an app whose row is missing a sweep of one tenant may erase.
#[derive(Clone, Copy)]
enum GhostApps<'a> {
    /// All of them (the operator's command names the tenant).
    Now,
    /// Only these (the periodic sweep: seen missing for the grace time and below the brake, or
    /// backed by a durable purge tombstone when `RUUM_APP_TOMBSTONE_ERASE` is on).
    Ripe {
        ripe: &'a HashSet<ImageRepo>,
        tombstoned: &'a HashMap<ImageRepo, time::OffsetDateTime>,
    },
}

impl GhostApps<'_> {
    fn may_erase(&self, repo: &ImageRepo) -> bool {
        match self {
            Self::Now => true,
            Self::Ripe { ripe, .. } => ripe.contains(repo),
        }
    }

    fn would_erase_by_tombstone(&self, repo: &ImageRepo) -> bool {
        match self {
            Self::Now => false,
            Self::Ripe { tombstoned, .. } => tombstoned.contains_key(repo),
        }
    }

    fn tombstone_drained(&self, repo: &ImageRepo, drain: Duration) -> bool {
        let Self::Ripe { tombstoned, .. } = self else {
            return false;
        };
        let Some(&purged_at) = tombstoned.get(repo) else {
            return false;
        };
        time::Duration::try_from(drain).is_ok_and(|d| purged_at + d <= crate::now())
    }
}

/// What [`delete_images`] did.
pub(crate) struct Deleted {
    /// Manifests deleted (a digest the registry did not hold is not counted).
    pub(crate) deleted: u64,
    /// Every digest it was given (asked of the registry, or skipped after the brake).
    pub(crate) tried: HashSet<OciDigest>,
    /// The digests whose delete failed (or were skipped after the brake).
    pub(crate) failed: HashSet<OciDigest>,
    /// The digests that actually failed or timed out at the registry (excludes skipped ones;
    /// backlog T-311).
    pub(crate) actually_failed: HashSet<OciDigest>,
}

impl Deleted {
    /// The registry no longer holds `digest` of the repository (deleted, or not there).
    fn gone(&self, digest: &OciDigest) -> bool {
        self.tried.contains(digest) && !self.failed.contains(digest)
    }
}

/// Deletes `digests` of `repo`, each once, in a new random order ([`shuffled`]).
pub(crate) async fn delete_images(
    reg: &dyn ImageRegistry,
    repo: ImageRepo,
    digests: &[OciDigest],
    budget: Duration,
) -> Deleted {
    let ordered: Vec<OciDigest> = shuffled(digests).into_iter().cloned().collect();
    let mut in_a_row = 0usize;
    delete_images_ordered(reg, repo, &ordered, budget, &mut in_a_row).await
}

/// Deletes `ordered` digests of `repo` in the caller's exact order (used by [`delete_images`]
/// and by [`AppService::sweep_tenant`] with T-311 priority ordering and T-303 batching).
async fn delete_images_ordered(
    reg: &dyn ImageRegistry,
    repo: ImageRepo,
    ordered: &[OciDigest],
    budget: Duration,
    in_a_row: &mut usize,
) -> Deleted {
    let mut done = Deleted {
        deleted: 0,
        tried: HashSet::new(),
        failed: HashSet::new(),
        actually_failed: HashSet::new(),
    };
    let start = tokio::time::Instant::now();
    let mut skipped = 0usize;
    for digest in ordered {
        if !done.tried.insert(digest.clone()) {
            continue;
        }
        let left = budget.saturating_sub(start.elapsed());
        if *in_a_row >= DELETE_FAILURES_MAX || left.is_zero() {
            done.failed.insert(digest.clone());
            skipped += 1;
            continue;
        }
        let error = match tokio::time::timeout(left, reg.delete(repo, digest)).await {
            Ok(Ok(found)) => {
                *in_a_row = 0;
                if found {
                    done.deleted += 1;
                }
                None
            }
            Ok(Err(e)) => Some(e.to_string()),
            Err(_) => Some("it took longer than the budget of the run".to_owned()),
        };
        if let Some(error) = error {
            *in_a_row += 1;
            tracing::warn!(tenant = %repo.tenant, app = %repo.app, %digest, %error,
                "the delete of an app image failed: the sweep goes on, and tries it again \
                 next time");
            done.failed.insert(digest.clone());
            done.actually_failed.insert(digest.clone());
        }
    }
    if skipped > 0 {
        tracing::warn!(tenant = %repo.tenant, app = %repo.app, failed = done.failed.len(), skipped,
            "the registry failed too many deletes of an app's images in a row, or took too \
             long: the rest wait for the next sweep");
    }
    done
}

/// Whether `r` is kept under the current policy: when `reclaim_old_versions` is off (the
/// default, Rule 3), un-reclaimed old releases stay kept and are only counted.
fn effectively_kept(r: &ImageDeployment, reclaim_old_versions: bool) -> bool {
    r.keep || (!reclaim_old_versions && r.old_release && !r.reclaimed)
}

/// A row protects its image while it is kept, and (unless already marked reclaimed before a
/// crash) for the grace time after a sweep first saw it not kept.
fn protects_row(r: &ImageDeployment, reclaim_old_versions: bool) -> bool {
    effectively_kept(r, reclaim_old_versions) || (!r.ripe && !r.reclaimed)
}

/// The digests that the protecting rows of one app name: by the digest they recorded, or by
/// the tag of their build among `found` (the app's tagged images).
fn protected_digests_with(
    rows: &[ImageDeployment],
    found: &[StoredImage],
    reclaim_old_versions: bool,
) -> HashSet<OciDigest> {
    let protecting: HashSet<Uuid> = rows
        .iter()
        .filter(|r| protects_row(r, reclaim_old_versions))
        .map(|r| r.id)
        .collect();
    let mut out: HashSet<OciDigest> = rows
        .iter()
        .filter(|r| protects_row(r, reclaim_old_versions))
        .filter_map(|r| r.image_digest.as_deref())
        .filter_map(|d| OciDigest::parse(d).ok())
        .collect();
    out.extend(
        found
            .iter()
            .filter(|i| i.deployment().is_some_and(|d| protecting.contains(&d)))
            .map(|i| i.digest.clone()),
    );
    out
}

/// Counts old published releases, their unshared image digests, and their bytes that would be
/// reclaimed if `RUUM_APP_VERSION_RECLAIM` were enabled (Rule 3, count-only dry run).
fn count_would_reclaim(
    listed: &[(ImageRepo, Vec<StoredImage>)],
    rows: &[ImageDeployment],
) -> (u64, u64, u64) {
    let mut by_app: BTreeMap<NodeId, Vec<&ImageDeployment>> = BTreeMap::new();
    for r in rows {
        by_app.entry(r.app_node_id).or_default().push(r);
    }
    let mut releases = 0u64;
    let mut images = 0u64;
    let mut bytes = 0u64;
    for (app, app_rows) in by_app {
        let old: Vec<&&ImageDeployment> = app_rows
            .iter()
            .filter(|r| r.old_release && !r.reclaimed && !r.swept)
            .collect();
        if old.is_empty() {
            continue;
        }
        releases += old.len() as u64;
        let found = listed
            .iter()
            .find(|(repo, _)| repo.app == app)
            .map(|(_, f)| f.as_slice())
            .unwrap_or(&[]);
        // Digests protected by rows that stay kept even when old releases are reclaimed.
        let kept_ids: HashSet<Uuid> = app_rows
            .iter()
            .filter(|r| r.keep || (!r.old_release && !r.ripe && !r.reclaimed))
            .map(|r| r.id)
            .collect();
        let mut kept_digests: HashSet<OciDigest> = app_rows
            .iter()
            .filter(|r| kept_ids.contains(&r.id))
            .filter_map(|r| r.image_digest.as_deref())
            .filter_map(|d| OciDigest::parse(d).ok())
            .collect();
        kept_digests.extend(
            found
                .iter()
                .filter(|i| i.deployment().is_some_and(|d| kept_ids.contains(&d)))
                .map(|i| i.digest.clone()),
        );
        let mut would_delete: HashSet<OciDigest> = HashSet::new();
        for r in &old {
            if let Some(d) = r
                .image_digest
                .as_deref()
                .and_then(|d| OciDigest::parse(d).ok())
                && !kept_digests.contains(&d)
            {
                would_delete.insert(d);
            }
        }
        images += would_delete.len() as u64;
        if !would_delete.is_empty() && !found.is_empty() {
            let before = repo_bytes(found.iter());
            let after = repo_bytes(found.iter().filter(|i| !would_delete.contains(&i.digest)));
            bytes = bytes.saturating_add(before.saturating_sub(after));
        }
    }
    (releases, images, bytes)
}

/// Orders candidate digests for one app (backlog T-311): never-failed digests first (shuffled),
/// then digests whose rows failed on an earlier sweep (shuffled), each digest once.
fn order_candidates(
    candidates: &[OciDigest],
    app_rows: &[&ImageDeployment],
    reclaim_old_versions: bool,
) -> Vec<OciDigest> {
    let previously_failed: HashSet<OciDigest> = app_rows
        .iter()
        .filter(|r| !protects_row(r, reclaim_old_versions) && r.delete_failed)
        .filter_map(|r| r.image_digest.as_deref())
        .filter_map(|d| OciDigest::parse(d).ok())
        .collect();
    let mut seen = HashSet::new();
    let mut fresh = Vec::new();
    let mut failed = Vec::new();
    for d in candidates {
        if !seen.insert(d.clone()) {
            continue;
        }
        if previously_failed.contains(d) {
            failed.push(d.clone());
        } else {
            fresh.push(d.clone());
        }
    }
    let mut out: Vec<OciDigest> = shuffled(&fresh).into_iter().cloned().collect();
    out.extend(shuffled(&failed).into_iter().cloned());
    out
}

/// What one sweep of a tenant may delete, per app: the app's listed tagged images (if its
/// repository was listed), the candidate digests (tagged images no protecting row names, and
/// the recorded digests of rows whose grace time passed) and those rows.
type Plan = BTreeMap<NodeId, (Option<Vec<StoredImage>>, Vec<OciDigest>, Vec<Uuid>)>;

fn deletion_plan(listed: &[(ImageRepo, Vec<StoredImage>)], rows: &[ImageDeployment]) -> Plan {
    deletion_plan_with(listed, rows, false)
}

fn deletion_plan_with(
    listed: &[(ImageRepo, Vec<StoredImage>)],
    rows: &[ImageDeployment],
    reclaim_old_versions: bool,
) -> Plan {
    let mut plan: Plan = BTreeMap::new();
    for (repo, found) in listed {
        let app_rows: Vec<ImageDeployment> = rows
            .iter()
            .filter(|r| r.app_node_id == repo.app)
            .cloned()
            .collect();
        let protected = protected_digests_with(&app_rows, found, reclaim_old_versions);
        let candidates: Vec<OciDigest> = found
            .iter()
            .map(|i| i.digest.clone())
            .filter(|d| !protected.contains(d))
            .collect();
        let entry = plan.entry(repo.app).or_default();
        entry.0 = Some(found.clone());
        entry.1.extend(candidates);
    }
    for row in rows
        .iter()
        .filter(|r| !protects_row(r, reclaim_old_versions) && !r.swept)
    {
        let app_rows: Vec<ImageDeployment> = rows
            .iter()
            .filter(|r| r.app_node_id == row.app_node_id)
            .cloned()
            .collect();
        let found = listed
            .iter()
            .find(|(r, _)| r.app == row.app_node_id)
            .map(|(_, f)| f.as_slice())
            .unwrap_or(&[]);
        let protected = protected_digests_with(&app_rows, found, reclaim_old_versions);
        let entry = plan.entry(row.app_node_id).or_default();
        if let Some(d) = row
            .image_digest
            .as_deref()
            .and_then(|d| OciDigest::parse(d).ok())
            && !protected.contains(&d)
        {
            entry.1.push(d);
        }
        entry.2.push(row.id);
    }
    plan.retain(|_, (_, candidates, rows)| !candidates.is_empty() || !rows.is_empty());
    plan
}

/// The check of the sweep against a registry (card SWEEP-FIX): the sweep's plan and its deletes
/// ([`deletion_plan`], [`delete_images`]) on a test repository of a fresh tenant. Two images are
/// pushed; a row that is kept names one (needed) and a row whose grace time passed names the
/// other (not needed). A third row, whose grace time passed too, recorded a digest in a
/// repository that does not exist (the staging failure: zot answers that delete with `400
/// NAME_UNKNOWN`). The sweep deletes the unneeded image only, keeps the needed one, and no
/// delete fails. The needed image is deleted at the end. The real registry test of the staging
/// config runs it (`deploy/staging/tests/registry-e2e.sh`), and so do the memory and stand-in
/// registries.
pub async fn run_image_sweep_check(f: &dyn crate::runtime::images::ImagesFixture) {
    let reg = f.registry();
    let tenant = TenantId(Uuid::now_v7());
    let repo = ImageRepo {
        tenant,
        app: NodeId(Uuid::now_v7()),
    };
    let missing = ImageRepo {
        tenant,
        app: NodeId(Uuid::now_v7()),
    };
    let (kept, ended, lost) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let needed = f.push(repo, kept, b"sweep check: needed").await;
    let unneeded = f.push(repo, ended, b"sweep check: not needed").await;
    let row = |id: Uuid, app: NodeId, digest: &OciDigest, keep: bool| ImageDeployment {
        id,
        app_node_id: app,
        image_digest: Some(digest.to_string()),
        keep,
        swept: false,
        unkept: !keep,
        ripe: !keep,
        in_flight: false,
        release: keep,
        live: keep,
        old_release: false,
        reclaimed: false,
        delete_failed: false,
        created_at: crate::now(),
    };
    let rows = vec![
        row(kept, repo.app, &needed, true),
        row(ended, repo.app, &unneeded, false),
        row(lost, missing.app, &unneeded, false),
    ];
    let listed = vec![(
        repo,
        reg.tagged(repo).await.expect("list the test repository"),
    )];
    let plan = deletion_plan(&listed, &rows);
    let (_, candidates, ripe) = plan.get(&repo.app).expect("a plan for the test repository");
    assert!(
        !candidates.contains(&needed),
        "the sweep plans to delete a needed image"
    );
    assert!(
        candidates.contains(&unneeded),
        "the unneeded image is planned"
    );
    assert_eq!(ripe, &vec![ended]);
    let done = delete_images(reg, repo, candidates, DELETE_BUDGET).await;
    assert!(done.failed.is_empty(), "a delete of the sweep failed");
    assert_eq!(done.deleted, 1, "one image deleted");
    let (_, candidates, ripe) = plan
        .get(&missing.app)
        .expect("a plan for the missing repository");
    assert_eq!(ripe, &vec![lost]);
    let done = delete_images(reg, missing, candidates, DELETE_BUDGET).await;
    assert!(
        done.failed.is_empty(),
        "a delete in a repository that does not exist failed"
    );
    assert_eq!(done.deleted, 0);
    assert!(
        !reg.contains(repo, &unneeded).await.unwrap(),
        "the unneeded image is gone"
    );
    assert!(
        reg.contains(repo, &needed).await.unwrap(),
        "the needed image stays"
    );
    let left: Vec<OciDigest> = reg
        .tagged(repo)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.digest)
        .collect();
    assert_eq!(left, vec![needed.clone()]);
    // The test repository goes.
    assert!(reg.delete(repo, &needed).await.unwrap());
}

/// The purge of an app (`super::provider::PurgeHook`): deletes every image of its repository
/// before its rows go. An error keeps the app rows, and the platform delivers the hook again.
pub struct ImagePurge {
    service: Weak<AppService>,
}

#[async_trait]
impl super::provider::PurgeHook for ImagePurge {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let Some(service) = self.service.upgrade() else {
            return Ok(());
        };
        let n = service.erase_app_images(tenant, app).await?;
        tracing::debug!(%tenant, %app, images = n, "deleted the images of a purged app");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bound of the sweep's inventory of lost images holds before anything is read (Kimi
    /// review 2 of APP-HEAL): of a long history with every image missing, the live release and
    /// then the newest ones, and never a preview, an ended row or an image that is listed.
    #[test]
    fn the_inventory_of_lost_releases_is_bounded() {
        let app = NodeId(Uuid::now_v7());
        let repo = ImageRepo {
            tenant: TenantId(Uuid::now_v7()),
            app,
        };
        let start = crate::now();
        let row = |n: u32| ImageDeployment {
            id: Uuid::now_v7(),
            app_node_id: app,
            image_digest: Some(OciDigest::of(&n.to_be_bytes()).to_string()),
            keep: true,
            swept: false,
            unkept: false,
            ripe: false,
            in_flight: false,
            release: true,
            live: false,
            old_release: false,
            reclaimed: false,
            delete_failed: false,
            created_at: start + Duration::from_secs(u64::from(n)),
        };
        let mut rows: Vec<ImageDeployment> = (0..100).map(row).collect();
        // The oldest one is live: it goes first.
        rows[0].live = true;
        // The newest ones are a preview, an ended row, one without an image, and one whose image
        // is listed.
        rows[99].release = false;
        rows[98].keep = false;
        rows[97].image_digest = None;
        let listed = vec![(
            repo,
            vec![StoredImage {
                digest: OciDigest::of(&96u32.to_be_bytes()),
                tag: None,
                manifest_size: 1,
                blobs: Vec::new(),
            }],
        )];
        let got: Vec<Uuid> = lost_releases(&listed, &rows).iter().map(|r| r.id).collect();
        let want: Vec<Uuid> = std::iter::once(0)
            .chain((0..96).rev())
            .take(HEAL_CHECKS_PER_SWEEP)
            .map(|n| rows[n].id)
            .collect();
        assert_eq!(got, want);
        // The same digest in the repository of another app is not this app's image.
        let elsewhere = vec![(
            ImageRepo {
                app: NodeId(Uuid::now_v7()),
                ..repo
            },
            listed[0].1.clone(),
        )];
        assert_eq!(lost_releases(&elsewhere, &rows)[1].id, rows[96].id);
    }
}
