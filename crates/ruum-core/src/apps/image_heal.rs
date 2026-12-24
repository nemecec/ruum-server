//! Lost app images come back without their owner (card APP-HEAL; backlog T-288 and T-286;
//! `docs/STEP3.md` "Lost app images come back (APP-HEAL, run 40)").
//!
//! The image of a node22 release lives only in the cluster registry. When it is lost (a lost
//! registry volume, a registry bug as in run 35, an operator's mistake), every start of the app
//! fails with `image_not_found`, and before this card only a new deployment by the owner built
//! it again. Now the platform rebuilds it from the release's stored archive, as the app (no
//! person, no sign-in), and the owner needs to do nothing.
//!
//! # What is rebuilt
//!
//! Only a **release of the release history**: a live deployment with an app version (the live
//! one, or one a rollback offers) of a server runtime, with a recorded image digest. A preview
//! is never rebuilt (its owner deploys it again). The rebuild uses the deployment's own stored
//! archive (`app_deployments.archive_chunks`): the same bytes as the original build, checked
//! against the stored size and BLAKE3 hash, so no newer file of the source folder reaches the
//! image. The build input is the same as a preview build's: the archive, the build limits and
//! the timeout, and **no secret and no binding** ([`crate::runtime::BuildInput`] cannot carry
//! them). The identity of the build is the release itself (its tenant, app, deployment, the
//! live environment), so the image goes to the app's own repository under the release's tag.
//!
//! # When
//!
//! - **A start finds it gone.** The sandbox directory's start fails with `image_not_found`; the
//!   directory asks [`AppService::image_lost_hook`], which checks the registry itself (the
//!   driver's answer alone never starts a build), begins a rebuild and answers "starting" while
//!   it runs: the gateway shows its starting page, not an error, so no automatic rollback
//!   counts it. An instance that scaled to zero cannot wake without its image: it stops, and
//!   the start in its place takes the same way.
//! - **The sweep finds it gone.** The sweep of app images ([`super::image_gc`]) lists every
//!   kept row: a release whose digest the registry does not hold begins a rebuild, the current
//!   live deployment first.
//! - **A rollback (or publish) needs it.** A release of a deployment whose image is gone begins
//!   a rebuild and answers `409 conflict` (reason `image_rebuilding`, `Retry-After`).
//! - **An operator asks** (`ruum-server image-heal <tenant> <app>`), and waits for the end.
//!
//! # Bounds
//!
//! The row of `app_image_heals` ([`crate::apps::store::ImageHeal`]) is the claim and the audit
//! record of each rebuild ([`AppStore::begin_image_heal`]): at most one rebuild of a deployment
//! runs at a time on all server replicas (a claim of [`HEAL_LEASE`], renewed while it runs; a
//! crashed server's rebuild is taken over after it, and a rebuild that lost its claim stops); a tenant begins at most [`HEALS_PER_WINDOW`] rebuilds per
//! [`HEAL_WINDOW`], of which the sweep and releases use at most [`BACKGROUND_SHARE`] (a request
//! of a visitor always finds room for the live app); a failed rebuild of a deployment waits
//! [`HEAL_RETRY_AFTER`] before the next. A rebuild also holds a build slot of the workspace
//! (card LIM-1) and one of this server's push places, and checks the room of the tenant's
//! images (card REG-CAP) like every build: a visitor can never make the platform build more
//! than the owner could. A start that no rebuild follows (a used bound, a failure a short time
//! ago, a source that is gone) is not tried again for [`LOST_IMAGE_CACHE`] by this process, so
//! requests for such an app cost the registry and the store nothing meanwhile. A repeated
//! rollback to a lost image gets the same treatment ([`Heals::recent`]).
//!
//! Each release that moves to a rebuilt image is in the tenant's audit log
//! (`app.image_rebuilt`, actor: the app), written with the move.
//!
//! # A rebuild that did not end, and a purge
//!
//! The push user cannot move a tag, so a release's tag is pushed once. A rebuild that pushed and
//! then stopped before the release named the new digest (a crash, a store error) left its image
//! under that tag: the next rebuild adopts it and builds nothing. The purge of an app waits for
//! a running rebuild of it, none begins for an app in the trash, and a rebuild whose release is
//! gone at its end deletes what it pushed: no image outlives its app.
//!
//! # When the source is gone too
//!
//! A chunk of the archive that is gone, or an archive that does not match its stored hash, ends
//! the rebuild `source_gone`: no later rebuild of that deployment begins, the app answers "not
//! running" (the gateway's page), and the owner is told by an issue in the app's monitoring
//! folder ([`ImageLossNotice`], filed with the app as actor). A rebuild that fails for a reason
//! a person must act on (the build fails or times out, the image quota is full, the archive is
//! larger than the plan allows now) tells the owner the same way; other failures (a busy
//! builder, the registry) are tried again later.

use super::AppService;
use super::sandboxes::{HEALING_CACHE, ImageLostAnswer, LOST_IMAGE_CACHE};
use super::store::{
    DeploymentRow, Environment, HealBegin, HealBound, HealState, HealTrigger, ImageHeal,
};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::runtime::images::ImageRepo;
use crate::runtime::{OciDigest, WorkloadIdentity};
use async_trait::async_trait;
use futures::TryStreamExt;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;
use uuid::Uuid;

/// The window of the count of a tenant's rebuilds (provisional).
pub const HEAL_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// The most rebuilds a tenant begins per [`HEAL_WINDOW`] (provisional: a lost registry brings
/// back the live images of ten apps a day without a person; more is a sign of a loop).
pub const HEALS_PER_WINDOW: u32 = 10;

/// The part of [`HEALS_PER_WINDOW`] that the sweep and releases may use: the rest stays for the
/// starts of live apps that visitors ask for.
pub const BACKGROUND_SHARE: u32 = 5;

/// How long after a failed rebuild of a deployment the next one may begin.
pub const HEAL_RETRY_AFTER: Duration = Duration::from_secs(30 * 60);

/// How long a request to the registry that a dropped rebuild had sent can still commit: more
/// than the builder's bound of one registry request (5 minutes, `ruum_runtime::builder`).
pub const PUSH_SETTLE: Duration = Duration::from_secs(6 * 60);

/// How long a rebuild holds its claim without a renewal ([`hold`] renews it while the rebuild
/// runs, however long a push takes); after it another server may take over a crashed server's
/// rebuild, and the purge of the app no longer waits for it. Its last third is
/// [`PUSH_SETTLE`].
pub const HEAL_LEASE: Duration = Duration::from_secs(3 * PUSH_SETTLE.as_secs());

/// Calls `renew` every fifth of `lease` and returns when the claim is lost: `renew` says so (it
/// ran out, was taken over, or the app or the tenant is gone with its rows), or no renewal
/// succeeded for two thirds of `lease`, however the calls fail or stall. The answer is the end of
/// the last claim that was held, never later than the store's own: until then the caller drains
/// (what it had sent to the registry may still commit).
async fn hold<F, Fut>(lease: Duration, renew: F) -> tokio::time::Instant
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    use tokio::time::Instant;
    let mut renewed = Instant::now();
    loop {
        let give_up = renewed + lease * 2 / 3;
        tokio::time::sleep_until(give_up.min(Instant::now() + lease / 5)).await;
        let asked = Instant::now();
        if asked >= give_up {
            return renewed + lease;
        }
        match tokio::time::timeout_at(give_up, renew()).await {
            Ok(Ok(true)) => renewed = asked,
            Ok(Ok(false)) | Err(_) => return renewed + lease,
            Ok(Err(_)) => {}
        }
    }
}

/// How long a rebuild waits at its end for a release of the app that runs (card IMAGE-LIFE). After
/// that it fails, and the next rebuild adopts the image that it pushed.
pub const ADOPT_SWITCH_WAIT: Duration = Duration::from_secs(10 * 60);

/// The bounds of every rebuild ([`AppStore::begin_image_heal`]).
pub fn heal_bound() -> HealBound {
    HealBound {
        window: HEAL_WINDOW,
        max: HEALS_PER_WINDOW,
        retry_after: HEAL_RETRY_AFTER,
        lease: HEAL_LEASE,
    }
}

/// The part of the bound a trigger may use (see the module docs).
fn limit_of(trigger: HealTrigger) -> u32 {
    match trigger {
        HealTrigger::Start | HealTrigger::Command => HEALS_PER_WINDOW,
        HealTrigger::Sweep | HealTrigger::Release => BACKGROUND_SHARE,
    }
}

/// Tells the owner of an app that the image of a release is lost and was not rebuilt (card
/// APP-HEAL): the server files an issue ([`IssueNotice`]). The node of the issue, if one was
/// filed (`None`: the app has no monitoring folder).
#[async_trait]
pub trait ImageLossNotice: Send + Sync {
    async fn tell(&self, heal: &ImageHeal) -> Result<Option<NodeId>>;
}

/// What a request for a rebuild found ([`AppService::request_image_heal`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealAnswer {
    /// A rebuild runs (this call began it, or another one did): ask again soon.
    Rebuilding,
    /// The release names another image than the caller read (a rebuild just ended): read it
    /// again.
    Moved,
    /// The registry holds the image: nothing to rebuild.
    Present,
    /// Nothing can be rebuilt: no node22 builder or image registry on this server, not a
    /// release of a server runtime, or a release that no longer names the digest.
    NotPossible,
    /// The release's source is gone too (an earlier rebuild found it so).
    SourceGone,
    /// A rebuild failed a short time ago, or the tenant used its rebuilds of the window.
    Later,
    /// The registry could not be asked: nothing begins (fail closed).
    Unavailable,
}

/// The end of one rebuild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealOutcome {
    /// The release names the rebuilt image.
    Done {
        digest: String,
    },
    Failed {
        reason: &'static str,
    },
    SourceGone {
        reason: &'static str,
    },
}

impl HealAnswer {
    /// How long a process keeps this answer about a lost image without asking the registry and
    /// the store again; `None`: not kept.
    fn keep(&self) -> Option<Duration> {
        match self {
            Self::Rebuilding | Self::Unavailable => Some(HEALING_CACHE),
            Self::NotPossible | Self::SourceGone | Self::Later => Some(LOST_IMAGE_CACHE),
            Self::Present | Self::Moved => None,
        }
    }
}

/// The image that [`AppService::drop_live_image_for_check`] deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedImage {
    pub deployment: Uuid,
    pub digest: String,
}

/// Until when an answer is kept, the digest it was about, and the answer.
type KeptAnswer = (tokio::time::Instant, String, HealAnswer);

/// The lock of one deployment's turn ([`Heals::turn`]).
type Turn = Arc<tokio::sync::Mutex<()>>;

/// The rebuild state of one [`AppService`].
#[derive(Default)]
pub(crate) struct Heals {
    /// The audit log of the services ([`AppService::set_heal_audit`]).
    audit: RwLock<Option<Arc<dyn crate::audit::AuditLog>>>,
    notice: RwLock<Option<Arc<dyn ImageLossNotice>>>,
    /// The service itself, for the rebuilds that run in the background
    /// ([`AppService::bind_heals`]).
    me: OnceLock<Weak<AppService>>,
    /// The rebuilds this process runs (no second task for one deployment in one process; the
    /// store's claim holds across processes).
    running: Mutex<HashSet<(TenantId, Uuid)>>,
    /// The last answers to releases ([`HealTrigger::Release`]) while an image is lost, with the
    /// digest they were about and their end ([`Heals::recent`]).
    answers: Mutex<HashMap<(TenantId, Uuid), KeptAnswer>>,
    /// The releases that ask about an image take turns per deployment ([`Heals::turn`]).
    turns: Mutex<HashMap<(TenantId, Uuid), Turn>>,
    /// A one-shot command's process begins no rebuild in the background: it would end with the
    /// process and hold its claim until the lease runs out ([`AppService::pause_background_heals`]).
    paused: std::sync::atomic::AtomicBool,
}

impl Heals {
    /// What a release of `row` was told a moment ago, while `row` names the same image: a
    /// caller that repeats a rollback asks the registry and the store no more often than the
    /// requests of visitors do (Kimi re-check of the fixes of APP-HEAL).
    fn recent(&self, row: &DeploymentRow) -> Option<HealAnswer> {
        let answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        let (until, digest, answer) = answers.get(&(row.tenant_id, row.id))?;
        (*until > tokio::time::Instant::now() && row.image_digest.as_ref() == Some(digest))
            .then(|| answer.clone())
    }

    fn note(&self, row: &DeploymentRow, answer: &HealAnswer) {
        let (Some(keep), Some(digest)) = (answer.keep(), &row.image_digest) else {
            return;
        };
        let now = tokio::time::Instant::now();
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers.retain(|_, (until, _, _)| *until > now);
        answers.insert(
            (row.tenant_id, row.id),
            (now + keep, digest.clone(), answer.clone()),
        );
    }

    /// The turn of `key`: one release at a time asks about a deployment's image, and those that
    /// waited read its answer ([`Heals::recent`]) instead of asking too (Kimi re-check 2 of the
    /// fixes). Other deployments never wait. Turns that nobody holds or waits for go.
    fn turn(&self, key: (TenantId, Uuid)) -> Turn {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        turns.retain(|k, turn| *k == key || Arc::strong_count(turn) > 1);
        turns.entry(key).or_default().clone()
    }

    /// This process no longer rebuilds the image of `key`: the next caller asks again.
    fn ended(&self, key: &(TenantId, Uuid)) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

/// Why the source of a release cannot be read.
#[derive(Debug)]
enum SourceError {
    /// Gone or changed: no rebuild can bring the image back.
    Gone(&'static str),
    /// Too large for the plan now: a person must act.
    TooLarge,
    /// Another error (the blob store): try again later.
    Failed,
}

/// The release a rebuild needs: a live deployment of the release history (it has an app
/// version) of a server runtime with a recorded image, and that image's digest.
fn rebuildable(row: &DeploymentRow) -> Option<OciDigest> {
    if row.environment != Environment::Live
        || row.version_id.is_none()
        || row.artifacts_reclaimed_at.is_some()
    {
        return None;
    }
    if !row
        .manifest
        .as_ref()
        .is_some_and(super::deployments::node22::is_server)
    {
        return None;
    }
    OciDigest::parse(row.image_digest.as_deref()?).ok()
}

/// Reasons of a failed rebuild that a person must act on: the owner is told.
fn tells_owner(reason: &str) -> bool {
    matches!(
        reason,
        "build_failed" | "build_timed_out" | "quota_exceeded" | "archive_too_large"
    )
}

impl AppService {
    /// Lets the rebuilds of lost images run in the background (card APP-HEAL). `install` does
    /// it; a service built by hand in a test runs rebuilds only after this.
    pub fn bind_heals(self: &Arc<Self>) {
        let _ = self.heals.me.set(Arc::downgrade(self));
    }

    /// No rebuild begins in the background in this process (a one-shot command such as
    /// `ruum-server registry-sweep`, which ends before a build would).
    pub fn pause_background_heals(&self) {
        self.heals
            .paused
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The audit log that names each rebuilt image ([`super::store::image_rebuilt_entry`];
    /// `install` gives the one of the services). Without it no release moves to a rebuilt image.
    pub fn set_heal_audit(&self, audit: Arc<dyn crate::audit::AuditLog>) {
        *self.heals.audit.write().unwrap_or_else(|e| e.into_inner()) = Some(audit);
    }

    /// Where the owner is told about a lost image that is not rebuilt (the server's issues).
    pub fn set_image_loss_notice(&self, notice: Arc<dyn ImageLossNotice>) {
        *self.heals.notice.write().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }

    fn loss_notice(&self) -> Option<Arc<dyn ImageLossNotice>> {
        self.heals
            .notice
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The hook of the sandbox directory for a start that failed with `image_not_found`:
    /// [`Self::request_image_heal`] with the trigger `start`. While a rebuild runs, or when one
    /// just ended, the app is starting; else it does not run, and the directory asks again only
    /// after a time that fits the reason.
    pub fn image_lost_hook(self: &Arc<Self>) -> super::sandboxes::ImageLost {
        let me = Arc::downgrade(self);
        Arc::new(move |row: DeploymentRow| {
            let me = me.clone();
            Box::pin(async move {
                let Some(me) = me.upgrade() else {
                    return ImageLostAnswer::NotRunning(HEALING_CACHE);
                };
                match me.request_image_heal(&row, HealTrigger::Start).await {
                    HealAnswer::Rebuilding | HealAnswer::Moved => ImageLostAnswer::Rebuilding,
                    // The registry may hold it or answer again in a moment.
                    HealAnswer::Present | HealAnswer::Unavailable => {
                        ImageLostAnswer::NotRunning(HEALING_CACHE)
                    }
                    HealAnswer::NotPossible | HealAnswer::SourceGone | HealAnswer::Later => {
                        ImageLostAnswer::NotRunning(LOST_IMAGE_CACHE)
                    }
                }
            })
        })
    }

    /// Whether the registry holds the image of `row` (`None`: no image registry, or it did not
    /// answer).
    async fn image_held(&self, row: &DeploymentRow, digest: &OciDigest) -> Option<bool> {
        let images = self.images()?;
        let repo = ImageRepo {
            tenant: row.tenant_id,
            app: row.app_node_id,
        };
        match images.registry.contains(repo, digest).await {
            Ok(held) => Some(held),
            Err(e) => {
                tracing::warn!(target: "ruum::apps", tenant = %row.tenant_id,
                    deployment = %row.id, error = %e,
                    "the registry did not answer whether an app image is lost");
                None
            }
        }
    }

    /// Begins the rebuild of the lost image of the release `row` in the background, when it is
    /// lost and the bounds allow (see the module docs). Never waits for the build.
    pub async fn request_image_heal(
        &self,
        row: &DeploymentRow,
        trigger: HealTrigger,
    ) -> HealAnswer {
        if self.heals.paused.load(std::sync::atomic::Ordering::SeqCst) {
            return HealAnswer::NotPossible;
        }
        match self.begin_heal(row, trigger).await {
            Ok(heal) => {
                let Some(me) = self.heals.me.get().and_then(Weak::upgrade) else {
                    tracing::warn!(target: "ruum::apps",
                        "a lost app image cannot be rebuilt: the service runs no background work");
                    // Not run: the claim ends now, so another server may try.
                    self.end_heal(&heal, HealState::Failed, None, Some("not_bound"))
                        .await;
                    return HealAnswer::NotPossible;
                };
                let row = row.clone();
                tokio::spawn(async move {
                    let _ = me.run_heal(row, heal, HEAL_LEASE).await;
                });
                HealAnswer::Rebuilding
            }
            Err(answer) => answer,
        }
    }

    /// Refuses a release of `dep` while the platform rebuilds its lost image (`409 conflict`,
    /// reason `image_rebuilding`): a release of the release history whose image is lost begins
    /// its rebuild here. A release whose image is there, or that cannot be rebuilt, passes (the
    /// start and the check before the switch refuse a missing image).
    pub(crate) async fn refuse_a_lost_image(&self, dep: &DeploymentRow) -> Result<()> {
        if dep.image_digest.is_none() || dep.version_id.is_none() {
            return Ok(());
        }
        let turn = self.heals.turn((dep.tenant_id, dep.id));
        let answer = {
            let _turn = turn.lock().await;
            match self.heals.recent(dep) {
                Some(answer) => answer,
                None => {
                    let answer = self.request_image_heal(dep, HealTrigger::Release).await;
                    self.heals.note(dep, &answer);
                    answer
                }
            }
        };
        match answer {
            HealAnswer::Rebuilding | HealAnswer::Moved => Err(Self::image_rebuilding()),
            _ => Ok(()),
        }
    }

    /// The rebuild of the lost image of the release `row` now, waiting for its end (the
    /// operator's command). `Err` with the answer when none begins.
    pub async fn heal_image_now(
        &self,
        row: &DeploymentRow,
        trigger: HealTrigger,
    ) -> std::result::Result<HealOutcome, HealAnswer> {
        let heal = self.begin_heal(row, trigger).await?;
        Ok(self.run_heal(row.clone(), heal, HEAL_LEASE).await)
    }

    /// The live deployment of `app` (the operator's command and the staging check).
    async fn live_release(&self, tenant: TenantId, app: NodeId) -> Result<DeploymentRow> {
        let row = self
            .deps
            .store
            .get_app(tenant, app)
            .await?
            .ok_or_else(|| Error::not_found("app"))?;
        let live = row
            .live_deployment_id
            .ok_or_else(|| Error::not_found("live deployment"))?;
        self.deps
            .store
            .get_deployment(tenant, app, live)
            .await?
            .ok_or_else(|| Error::not_found("live deployment"))
    }

    /// The operator's rebuild of the live image of `app` (`ruum-server image-heal <tenant>
    /// <app>`): begins one when the image is lost and waits for its end.
    pub async fn heal_live_image_now(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<std::result::Result<HealOutcome, HealAnswer>> {
        let row = self.live_release(tenant, app).await?;
        Ok(self.heal_image_now(&row, HealTrigger::Command).await)
    }

    /// For the staging check of card APP-HEAL only (`ruum-server image-heal <tenant> <app>
    /// --drop-for-check <host>`): deletes the live image of `app` from the registry, as a lost
    /// registry volume would, and stops the live deployment's instances, so the next request
    /// starts it and finds the image gone. The image that was deleted. Needs the sweep user
    /// of the registry (the delete right).
    ///
    /// Nothing is deleted unless `host` is the live host of `app` (the check asks that host, so
    /// mixed arguments would break one app and watch another), and unless this server could
    /// rebuild the image: the builder is on and the stored source is whole. A release of the app
    /// that runs now refuses it too (`409`, try again). An error after the
    /// delete says so; the caller then asks for the rebuild ([`Self::heal_live_image_now`]).
    pub async fn drop_live_image_for_check(
        &self,
        tenant: TenantId,
        app: NodeId,
        host: &str,
    ) -> Result<DroppedImage> {
        let app_row = self
            .deps
            .store
            .get_app(tenant, app)
            .await?
            .ok_or_else(|| Error::not_found("app"))?;
        let live_host = self.live_host(&app_row).await?;
        if live_host != host {
            return Err(Error::Internal(format!(
                "nothing was deleted: the live host of the app is {live_host}, not the host given"
            )));
        }
        let images = self
            .images()
            .ok_or_else(|| Error::Internal("no image registry (the sweep user)".into()))?;
        // Held until this function returns, as by the sweep: a release checks its image under this
        // lock and then switches, so no image goes in between (Kimi's final re-check of run 40).
        let _switch = self
            .lock_live_switch_within(tenant, app, super::image_gc::SWEEP_SWITCH_WAIT)
            .await?;
        let row = self.live_release(tenant, app).await?;
        let digest = rebuildable(&row)
            .ok_or_else(|| Error::Internal("the live deployment has no node22 image".into()))?;
        if self.node22().is_none() {
            return Err(Error::Internal(
                "nothing was deleted: this server has no node22 builder".into(),
            ));
        }
        if let Err(e) = self.stored_archive(&row).await {
            return Err(Error::Internal(format!(
                "nothing was deleted: the image could not be rebuilt, its stored source fails \
                 ({e:?})"
            )));
        }
        let repo = ImageRepo { tenant, app };
        images
            .registry
            .delete(repo, &digest)
            .await
            .map_err(|e| Error::Internal(format!("the registry: {e}")))?;
        // The record comes right after the delete, also when a stop fails below.
        tracing::warn!(target: "ruum::audit", event = "app.image_dropped_for_check",
            %tenant, %app, deployment = %row.id, %digest,
            "an operator deleted the live image of an app for the staging check of APP-HEAL");
        let identity = WorkloadIdentity {
            tenant,
            app,
            deployment: row.id,
            environment: crate::runtime::Environment::Live,
        };
        let runtime = &self.deps.runtime;
        let after = |e: crate::runtime::RuntimeError| {
            Error::Internal(format!(
                "the image {digest} is deleted, but not every instance stopped (the runtime: {}); \
                 rebuild it with `ruum-server image-heal {tenant} {app}`",
                e.code()
            ))
        };
        let mut failed = None;
        for id in runtime.instances_of(&identity).await.map_err(after)? {
            if let Err(e) = runtime.stop(tenant, id).await {
                failed = Some(e);
            }
        }
        match failed {
            Some(e) => Err(after(e)),
            None => Ok(DroppedImage {
                deployment: row.id,
                digest: digest.to_string(),
            }),
        }
    }

    /// The checks and the claim of a rebuild.
    async fn begin_heal(
        &self,
        row: &DeploymentRow,
        trigger: HealTrigger,
    ) -> std::result::Result<ImageHeal, HealAnswer> {
        let Some(digest) = rebuildable(row) else {
            return Err(HealAnswer::NotPossible);
        };
        if self.node22().is_none() || self.images().is_none() {
            return Err(HealAnswer::NotPossible);
        }
        // This process rebuilds it: nothing to ask the registry or the store.
        if self
            .heals
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(row.tenant_id, row.id))
        {
            return Err(HealAnswer::Rebuilding);
        }
        // The registry decides, never the driver's error alone: a start can fail with
        // `image_not_found` for other reasons (a driver without a registry).
        match self.image_held(row, &digest).await {
            Some(true) => return Err(HealAnswer::Present),
            Some(false) => {}
            None => return Err(HealAnswer::Unavailable),
        }
        let begun = self
            .deps
            .store
            .begin_image_heal(
                row.tenant_id,
                row.app_node_id,
                row.id,
                trigger,
                digest.as_str(),
                heal_bound(),
                limit_of(trigger),
            )
            .await;
        match begun {
            Ok(HealBegin::Started(heal)) => {
                tracing::info!(target: "ruum::audit", event = "app.image_heal_started",
                    tenant = %row.tenant_id, app = %row.app_node_id, deployment = %row.id,
                    heal = %heal.id, trigger = trigger.as_str(), old_digest = %digest,
                    "the platform rebuilds the lost image of a release (actor: the app)");
                Ok(heal)
            }
            Ok(HealBegin::Running) => Err(HealAnswer::Rebuilding),
            Ok(HealBegin::Changed) => {
                // A rebuild that ended after the caller read the row: the release names its image.
                let now = self
                    .deps
                    .store
                    .get_deployment(row.tenant_id, row.app_node_id, row.id)
                    .await;
                Err(match now {
                    Ok(Some(d))
                        if d.image_digest.is_some() && d.image_digest != row.image_digest =>
                    {
                        HealAnswer::Moved
                    }
                    Ok(_) => HealAnswer::NotPossible,
                    Err(_) => HealAnswer::Unavailable,
                })
            }
            Ok(HealBegin::SourceGone(heal)) => {
                // A notice that failed before is tried again (an issue is filed once).
                if heal.issue_node_id.is_none() {
                    self.tell_owner(&heal).await;
                }
                Err(HealAnswer::SourceGone)
            }
            Ok(HealBegin::Waiting) => Err(HealAnswer::Later),
            Ok(HealBegin::Bounded { count }) => {
                tracing::warn!(target: "ruum::apps", tenant = %row.tenant_id,
                    deployment = %row.id, count, trigger = trigger.as_str(),
                    "a lost app image waits: the space used its rebuilds of the window");
                Err(HealAnswer::Later)
            }
            Err(e) => {
                tracing::warn!(target: "ruum::apps", tenant = %row.tenant_id,
                    deployment = %row.id, error = %e, "a rebuild of a lost app image could not begin");
                Err(HealAnswer::Unavailable)
            }
        }
    }

    /// Runs a claimed rebuild to its end, records the end and tells the owner when a person
    /// must act.
    pub(super) async fn run_heal(
        &self,
        row: DeploymentRow,
        heal: ImageHeal,
        lease: Duration,
    ) -> HealOutcome {
        let key = (row.tenant_id, row.id);
        self.heals
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key);
        struct Running<'a>(&'a Heals, (TenantId, Uuid));
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.ended(&self.1);
            }
        }
        let running = Running(&self.heals, key);
        // Without its claim the rebuild stops (its build and its push are dropped), before the
        // claim can run out and a purge or a takeover goes on without it.
        let outcome = tokio::select! {
            o = self.rebuild(&row, &heal) => o,
            held_until = self.hold_claim(&heal, lease) => {
                // What it had sent may still commit: the claim stays (a purge waits) until it
                // runs out by itself, and only then this looks for an image left behind.
                tokio::time::sleep_until(held_until).await;
                HealOutcome::Failed { reason: "claim_lost" }
            }
        };
        if !matches!(outcome, HealOutcome::Done { .. }) {
            self.drop_image_of_gone_release(&row).await;
        }
        let (state, digest, reason) = match &outcome {
            HealOutcome::Done { digest } => (HealState::Done, Some(digest.as_str()), None),
            HealOutcome::Failed { reason } => (HealState::Failed, None, Some(*reason)),
            HealOutcome::SourceGone { reason } => (HealState::SourceGone, None, Some(*reason)),
        };
        tracing::info!(target: "ruum::audit", event = "app.image_heal_ended",
            tenant = %row.tenant_id, app = %row.app_node_id, deployment = %row.id,
            heal = %heal.id, state = state.as_str(), old_digest = %heal.old_digest,
            new_digest = digest.unwrap_or(""),
            reason = reason.unwrap_or(""), "a rebuild of a lost app image ended");
        let ended = self.end_heal(&heal, state, digest, reason).await;
        // After the recorded end: an answer that a release got while the end was written ("it
        // runs") goes too, so the next one hears how it ended.
        drop(running);
        if ended {
            let tell = match &outcome {
                HealOutcome::SourceGone { .. } => true,
                HealOutcome::Failed { reason } => tells_owner(reason),
                HealOutcome::Done { .. } => false,
            };
            if tell {
                let ended = ImageHeal {
                    state,
                    reason: reason.map(str::to_owned),
                    ..heal
                };
                self.tell_owner(&ended).await;
            }
        }
        outcome
    }

    /// Renews the claim of `heal` while the rebuild runs ([`hold`]).
    pub(super) async fn hold_claim(
        &self,
        heal: &ImageHeal,
        lease: Duration,
    ) -> tokio::time::Instant {
        hold(lease, || async {
            let renewed = self
                .deps
                .store
                .renew_image_heal(heal.tenant_id, heal.id, heal.claim_token, lease)
                .await;
            if let Err(e) = &renewed {
                tracing::warn!(target: "ruum::apps", tenant = %heal.tenant_id,
                    heal = %heal.id, error = %e,
                    "the claim of a rebuild of a lost app image could not be renewed");
            }
            renewed
        })
        .await
    }

    /// Deletes what a rebuild that did not end well may have pushed for a release that is gone
    /// (its app was purged or its tenant deleted meanwhile).
    async fn drop_image_of_gone_release(&self, row: &DeploymentRow) {
        let found = self
            .deps
            .store
            .get_deployment(row.tenant_id, row.app_node_id, row.id)
            .await;
        if !matches!(found, Ok(None)) {
            return;
        }
        if let (Ok(Some(digest)), Some(images)) =
            (self.release_tagged_image(row).await, self.images())
        {
            let repo = ImageRepo {
                tenant: row.tenant_id,
                app: row.app_node_id,
            };
            if let Err(e) = images.registry.delete(repo, &digest).await {
                tracing::error!(target: "ruum::apps", tenant = %row.tenant_id,
                    app = %row.app_node_id, deployment = %row.id, error = %e,
                    "the rebuilt image of a release that is gone could not be deleted");
            }
        }
    }

    /// Ends the rebuild under its claim; false when the claim was lost (another server took
    /// it over) or the store failed (the claim then runs out).
    async fn end_heal(
        &self,
        heal: &ImageHeal,
        state: HealState,
        digest: Option<&str>,
        reason: Option<&str>,
    ) -> bool {
        match self
            .deps
            .store
            .end_image_heal(
                heal.tenant_id,
                heal.id,
                heal.claim_token,
                state,
                digest,
                reason,
            )
            .await
        {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!(target: "ruum::apps", tenant = %heal.tenant_id, heal = %heal.id,
                    "a rebuild of a lost app image ended after its claim was taken over");
                false
            }
            Err(e) => {
                tracing::warn!(target: "ruum::apps", tenant = %heal.tenant_id, heal = %heal.id,
                    error = %e, "the end of a rebuild of a lost app image could not be recorded");
                false
            }
        }
    }

    /// Files the owner's issue of `heal` and links it (a failure is logged; a later trigger of
    /// a `source_gone` deployment tries again).
    async fn tell_owner(&self, heal: &ImageHeal) {
        let Some(notice) = self.loss_notice() else {
            return;
        };
        match notice.tell(heal).await {
            Ok(Some(issue)) => {
                if let Err(e) = self
                    .deps
                    .store
                    .set_image_heal_issue(heal.tenant_id, heal.id, issue)
                    .await
                {
                    tracing::warn!(target: "ruum::apps", tenant = %heal.tenant_id,
                        heal = %heal.id, error = %e, "the issue of a lost app image could not be linked");
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(target: "ruum::apps", tenant = %heal.tenant_id, heal = %heal.id,
                    error = %e, "the owner of a lost app image could not be told");
            }
        }
    }

    /// The stored archive of `row`: the same bytes as its first build, checked against the
    /// stored size and hash.
    async fn stored_archive(
        &self,
        row: &DeploymentRow,
    ) -> std::result::Result<bytes::Bytes, SourceError> {
        let Ok(size) = usize::try_from(row.archive.size) else {
            return Err(SourceError::Gone("archive_mismatch"));
        };
        let plan = self
            .plan_limits(row.tenant_id)
            .await
            .map_err(|_| SourceError::Failed)?;
        if row.archive.size > plan.max_archive_bytes {
            return Err(SourceError::TooLarge);
        }
        let manifest = crate::blobs::Manifest::decode(
            crate::blobs::ManifestFormat::ChunksV1,
            &row.archive.chunks,
        )
        .map_err(|_| SourceError::Gone("archive_mismatch"))?;
        let mut stream = std::pin::pin!(crate::blobs::logic::stream_chunks(
            self.deps.blobs.clone(),
            row.tenant_id,
            manifest.chunks,
            None,
        ));
        let mut bytes = Vec::with_capacity(size);
        loop {
            match stream.try_next().await {
                Ok(Some(c)) => {
                    if bytes.len() + c.len() > size {
                        return Err(SourceError::Gone("archive_mismatch"));
                    }
                    bytes.extend_from_slice(&c);
                }
                Ok(None) => break,
                Err(e) if crate::nodes::rules::is_not_found(&e) => {
                    return Err(SourceError::Gone("source_gone"));
                }
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", tenant = %row.tenant_id,
                        deployment = %row.id, error = %e, "the archive of a release could not be read");
                    return Err(SourceError::Failed);
                }
            }
        }
        if bytes.len() != size || *blake3::hash(&bytes).as_bytes() != row.archive.content_hash {
            return Err(SourceError::Gone("archive_mismatch"));
        }
        Ok(bytes::Bytes::from(bytes))
    }

    /// The image that the release's own tag names, if any: only a rebuild of this release
    /// pushes under that tag (a preview's build tags the preview). The registry is asked now:
    /// another server may have deleted the image that this one read under the tag before. `Err`
    /// when the registry did not answer.
    async fn release_tagged_image(
        &self,
        row: &DeploymentRow,
    ) -> std::result::Result<Option<OciDigest>, ()> {
        let Some(images) = self.images() else {
            return Err(());
        };
        let repo = ImageRepo {
            tenant: row.tenant_id,
            app: row.app_node_id,
        };
        match images.registry.tagged_by(repo, row.id).await {
            Ok(found) => Ok(found.map(|i| i.digest)),
            Err(e) => {
                tracing::warn!(target: "ruum::apps", tenant = %row.tenant_id,
                    deployment = %row.id, error = %e, "the registry did not answer for a release's tag");
                Err(())
            }
        }
    }

    /// The release moves to the image `digest` (built or found under its tag), once the
    /// registry holds it. A release that is gone meanwhile (its app was purged while the
    /// rebuild ran) gets its image deleted again, so no image outlives its app.
    pub(super) async fn adopt(
        &self,
        row: &DeploymentRow,
        heal: &ImageHeal,
        digest: OciDigest,
    ) -> HealOutcome {
        let tenant = row.tenant_id;
        // A release that runs may have found the lost image still there and commits its digest later.
        // Under the live switch it commits first, so its row moves too and the version stays one
        // (`KEPT_RELEASES`).
        let _switch = match self
            .lock_live_switch_within(tenant, row.app_node_id, ADOPT_SWITCH_WAIT)
            .await
        {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", %tenant, deployment = %row.id, error = %e,
                    "a release of the app runs too long: the next rebuild adopts the image");
                return HealOutcome::Failed {
                    reason: "release_running",
                };
            }
        };
        // The same digest checks as a publish: the registry holds what the build reported.
        match self.image_held(row, &digest).await {
            Some(true) => {}
            _ => {
                return HealOutcome::Failed {
                    reason: "image_not_pushed",
                };
            }
        }
        let audit = self
            .heals
            .audit
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(audit) = audit else {
            tracing::error!(target: "ruum::apps",
                "a release cannot move to a rebuilt image: the service has no audit log");
            return HealOutcome::Failed {
                reason: "store_unavailable",
            };
        };
        match self
            .deps
            .store
            .replace_image_digest(heal, digest.as_str(), &*audit)
            .await
        {
            Ok(true) => HealOutcome::Done {
                digest: digest.to_string(),
            },
            Ok(false) => {
                if let Ok(None) = self
                    .deps
                    .store
                    .get_deployment(tenant, row.app_node_id, row.id)
                    .await
                    && let Some(images) = self.images()
                {
                    let repo = ImageRepo {
                        tenant,
                        app: row.app_node_id,
                    };
                    if let Err(e) = images.registry.delete(repo, &digest).await {
                        tracing::warn!(target: "ruum::apps", %tenant, deployment = %row.id,
                            error = %e, "the rebuilt image of a release that is gone could not be deleted; the sweep deletes it");
                    }
                    return HealOutcome::Failed {
                        reason: "release_gone",
                    };
                }
                HealOutcome::Failed {
                    reason: "release_changed",
                }
            }
            Err(e) => {
                tracing::warn!(target: "ruum::apps", %tenant, deployment = %row.id, error = %e,
                    "a release could not move to its rebuilt image; the next rebuild adopts it");
                HealOutcome::Failed {
                    reason: "store_unavailable",
                }
            }
        }
    }

    /// The work of one rebuild (see the module docs).
    async fn rebuild(&self, row: &DeploymentRow, heal: &ImageHeal) -> HealOutcome {
        let tenant = row.tenant_id;
        // A rebuild whose end was not recorded after its push left an image under the release's
        // own tag: it is adopted, not built again (the push user cannot move a tag, so a second
        // build of the release could never push; Kimi review of APP-HEAL).
        match self.release_tagged_image(row).await {
            Ok(Some(digest)) => return self.adopt(row, heal, digest).await,
            Ok(None) => {}
            Err(()) => {
                return HealOutcome::Failed {
                    reason: "registry_unavailable",
                };
            }
        }
        // A build slot of the workspace, as every build.
        let limits = &self.deps.config.limits;
        let deadline = tokio::time::Instant::now() + limits.build_wait;
        let slot = loop {
            match crate::apps::limits::BuildSlot::claim(
                self.deps.store.clone(),
                limits,
                tenant,
                row.id,
            )
            .await
            {
                Ok(Ok(slot)) => break slot,
                Ok(Err(_)) | Err(_) if tokio::time::Instant::now() >= deadline => {
                    return HealOutcome::Failed {
                        reason: "build_slots_busy",
                    };
                }
                _ => tokio::time::sleep(limits.build_poll).await,
            }
        };
        // The room of the image and this server's push place (card REG-CAP).
        let Ok(place) = self
            .image_push_place(crate::apps::image_gc::IMAGE_GATE_WAIT)
            .await
        else {
            return HealOutcome::Failed {
                reason: "build_unavailable",
            };
        };
        if let Err(e) = self.check_image_room(tenant, true).await {
            return HealOutcome::Failed {
                reason: match e {
                    Error::Api(a) if a.code == ErrorCode::QuotaExceeded => "quota_exceeded",
                    _ => "registry_unavailable",
                },
            };
        }
        // The release's own archive, read once a slot holds the build.
        let archive = match self.stored_archive(row).await {
            Ok(a) => a,
            Err(SourceError::Gone(reason)) => return HealOutcome::SourceGone { reason },
            Err(SourceError::TooLarge) => {
                return HealOutcome::Failed {
                    reason: "archive_too_large",
                };
            }
            Err(SourceError::Failed) => {
                return HealOutcome::Failed {
                    reason: "source_unreadable",
                };
            }
        };
        let identity = WorkloadIdentity {
            tenant,
            app: row.app_node_id,
            deployment: row.id,
            environment: crate::runtime::Environment::Live,
        };
        let lost = slot.lost();
        let built = tokio::select! {
            b = self.node22_build(identity, archive) => Some(b),
            () = lost => None,
        };
        let Some(built) = built else {
            // The build was dropped, maybe in its push: the claim is held (and renewed) until
            // that has settled.
            tokio::time::sleep(PUSH_SETTLE).await;
            return HealOutcome::Failed {
                reason: "build_slot_lost",
            };
        };
        drop(place);
        drop(slot);
        let digest = match built {
            Ok(d) => d,
            Err(e) => {
                return HealOutcome::Failed { reason: e.reason };
            }
        };
        self.adopt(row, heal, digest).await
    }

    /// `409 conflict` with reason `image_rebuilding` (a release whose image the platform
    /// rebuilds now): try again in a few minutes.
    pub(crate) fn image_rebuilding() -> Error {
        Error::Api(
            ApiError::new(
                ErrorCode::Conflict,
                "the image of this version was lost; the platform is rebuilding it from the \
                 version's stored source",
            )
            .with_hint("try again in a few minutes")
            .with_retry_after(120)
            .with_details(serde_json::json!({ "reason": "image_rebuilding" })),
        )
    }
}

// ------------------------------------------------------------------------- the owner's issue

/// The fingerprint of the issue of a lost image of `deployment`: prefix `a` (distinct from the
/// prefixes `0`, `e` and `f` of O-3a and `d` of the automatic rollback), 32 lower-case hex
/// characters (`^[0-9a-f]{32}$`).
pub fn heal_fingerprint(deployment: Uuid) -> String {
    let digest = blake3::hash(format!("ruum.image_heal.v1\0{deployment}").as_bytes()).to_hex();
    format!("a{}", &digest.as_str()[..31])
}

/// The server's [`ImageLossNotice`]: an issue in the app's monitoring folder, with the app as
/// actor (as the automatic rollback's), once per deployment (its fingerprint).
///
/// It holds a copy of the server's [`crate::Services`] (its parts are shared), which holds the
/// app service that holds this notice: the server's one set of services lives as long as the
/// process, so the cycle costs nothing. Set it once the services are complete.
pub struct IssueNotice {
    services: crate::Services,
}

impl IssueNotice {
    pub fn new(services: crate::Services) -> Self {
        Self { services }
    }
}

#[async_trait]
impl ImageLossNotice for IssueNotice {
    async fn tell(&self, heal: &ImageHeal) -> Result<Option<NodeId>> {
        file_loss_issue(&self.services, heal).await
    }
}

/// Files the issue of a lost image (see [`IssueNotice`]).
pub async fn file_loss_issue(
    services: &crate::Services,
    heal: &ImageHeal,
) -> Result<Option<NodeId>> {
    use crate::issues::{IssueSource, PlatformIssue};
    use serde_json::{Map, Value};
    let (tenant, app) = (heal.tenant_id, heal.app_node_id);
    let fp = heal_fingerprint(heal.deployment_id);
    let store = services.issues.store();
    if let Some(existing) = store.error_group(tenant, app, &fp).await? {
        return Ok(Some(existing.node_id));
    }
    let Some(folder) = store.monitoring_folder(tenant, app).await? else {
        return Ok(None);
    };
    let reason = heal.reason.as_deref().unwrap_or("unknown");
    let (title, body) = if heal.state == HealState::SourceGone {
        (
            "The app's image is lost and its source is gone".to_string(),
            format!(
                "The image of the published version (deployment `{}`) is no longer in the \
                 platform's registry, and its stored source cannot be read any more ({reason}). \
                 The platform cannot rebuild it, so the app does not start.\n\n\
                 Deploy the app again from its folder and publish the new version.",
                heal.deployment_id
            ),
        )
    } else {
        (
            "The app's image is lost and the rebuild failed".to_string(),
            format!(
                "The image of the published version (deployment `{}`) is no longer in the \
                 platform's registry. The platform tried to rebuild it from the version's stored \
                 source, and the rebuild failed ({reason}). The app does not start until an \
                 image is there.\n\n\
                 Check the reason: a build that fails or runs too long needs a fix in a new \
                 version; a full image quota needs previews or apps deleted. Then deploy again \
                 and publish, or wait: the platform tries again later.",
                heal.deployment_id
            ),
        )
    };
    let mut fields = Map::new();
    fields.insert("error_type".into(), Value::from("AppImageLost"));
    fields.insert("message_template".into(), Value::from(title.clone()));
    fields.insert("environment".into(), Value::from("live"));
    fields.insert(
        "app_version".into(),
        Value::from(heal.deployment_id.to_string()),
    );
    fields.insert("severity".into(), Value::from("critical"));
    let written = services
        .issues
        .file_platform_issue(
            services,
            tenant,
            app,
            PlatformIssue {
                parent_id: folder,
                source: IssueSource::Monitoring,
                template_id: "gallery:issue-error".into(),
                title,
                fields,
                body,
                fingerprint: Some(fp),
                parent_issue_id: None,
                deployment_id: Some(heal.deployment_id),
                error_reference: None,
            },
        )
        .await?;
    Ok(Some(written.value.node.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// The claim is given up at two thirds of the lease whatever the renewals do, so the last
    /// third is always left for a push that was sent (Kimi re-check 2 of APP-HEAL).
    #[tokio::test]
    async fn a_claim_is_given_up_in_time() {
        assert!(HEAL_LEASE / 3 >= PUSH_SETTLE);
        let lease = Duration::from_millis(1500);
        // The time it took, and the time from its begin to the end of the last held claim, are
        // the wanted ones: never early, and late by less than the next tick (a busy machine).
        let near = |got: Duration, want: Duration| {
            assert!(got >= want, "{got:?} is before {want:?}");
            assert!(got < want + lease / 6, "{got:?} is long after {want:?}");
        };
        // Every renewal fails at once.
        let begun = tokio::time::Instant::now();
        let end = hold(lease, || async { Err(Error::Internal("down".into())) }).await;
        near(begun.elapsed(), lease * 2 / 3);
        near(end - begun, lease);
        // Every renewal stalls.
        let begun = tokio::time::Instant::now();
        let end = hold(lease, std::future::pending::<Result<bool>>).await;
        near(begun.elapsed(), lease * 2 / 3);
        near(end - begun, lease);
        // Two renewals, then errors: two thirds of a lease after the second one.
        let begun = tokio::time::Instant::now();
        let calls = AtomicU32::new(0);
        let end = hold(lease, || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 2 {
                    Ok(true)
                } else {
                    Err(Error::Internal("down".into()))
                }
            }
        })
        .await;
        near(begun.elapsed(), lease * 2 / 5 + lease * 2 / 3);
        near(end - begun, lease * 2 / 5 + lease);
        // The store says the claim is lost: at once.
        let begun = tokio::time::Instant::now();
        let end = hold(lease, || async { Ok(false) }).await;
        near(begun.elapsed(), lease / 5);
        near(end - begun, lease);
    }
}
