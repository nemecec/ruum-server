//! The in-memory [`AppStore`]. One lock over all rows; each method reads and writes only the
//! rows of its tenant (the tenant slug indexes span tenants, as in Postgres).

use super::*;
use crate::journal::{EventType, NewEntry, memory::MemoryJournal};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Inner {
    tenants: HashMap<TenantId, TenantAppSettings>,
    /// Every tenant slug ever given, and its last tenant (spans tenants).
    tenant_slugs: HashMap<String, TenantId>,
    apps: HashMap<(TenantId, NodeId), AppRow>,
    /// Every app slug ever given in a tenant, and its app node.
    app_slugs: HashMap<(TenantId, String), NodeId>,
    /// The ADDR-1 columns of a used app slug: the recorded app name and the "moved" target.
    slug_meta: HashMap<(TenantId, String), SlugMeta>,
    deployments: HashMap<(TenantId, Uuid), DeploymentRow>,
    /// The release versions of each app node, oldest first, with their deployment.
    versions: HashMap<(TenantId, NodeId), Vec<(Version, Uuid)>>,
    approvals: HashMap<(TenantId, Uuid), ApprovalRow>,
    /// Until when each request keeps its version (`app_approvals.kept_until`).
    approvals_kept: HashMap<(TenantId, Uuid), OffsetDateTime>,
    /// What [`MemoryAppStore::set_storage_usage`] stored (tests).
    storage: HashMap<TenantId, StorageUsage>,
    /// The deployments whose images the sweep deleted (`app_deployments.image_swept_at`).
    images_swept: std::collections::HashSet<(TenantId, Uuid)>,
    /// When a sweep first saw a deployment not kept (`app_deployments.image_unkept_at`).
    images_unkept: HashMap<(TenantId, Uuid), OffsetDateTime>,
    /// When a sweep failed to delete a deployment's image (`app_deployments.image_delete_failed_at`).
    images_delete_failed: HashMap<(TenantId, Uuid), OffsetDateTime>,
    /// Platform-wide sweep leases (`app_sweep_leases`, card IMAGE-LIFE).
    sweep_leases: HashMap<SweepKind, MemSweepLease>,
    /// Durable purge tombstones (`app_image_purge_tombstones`, backlog T-301).
    purge_tombstones: HashMap<(TenantId, NodeId), OffsetDateTime>,
    /// The cursors of the purges of static sites (`app_purge_progress`).
    purge_cursors: HashMap<(TenantId, NodeId), Uuid>,
    /// The binding rows (card B-1), in ID order per tenant.
    bindings: std::collections::BTreeMap<(TenantId, Uuid), BindingRow>,
    /// The shared instance slots of sandbox deployments (card I6-15).
    sandbox_slots: HashMap<(TenantId, Uuid, Environment), MemSlot>,
    /// The restarts of those slots (card SANDBOX-2; the `restart` and `crashed` columns of
    /// `sandbox_slots`), apart, so no change of a slot loses them.
    sandbox_restarts: HashMap<(TenantId, Uuid, Environment), MemRestart>,
    /// The build slots of card LIM-1: the token and the end of the lease per deployment.
    build_slots: HashMap<(TenantId, Uuid), (Uuid, std::time::Instant)>,
    /// Since when an app waits behind the kept always-on apps, per live deployment
    /// (`app_deployments.always_on_waits_since`).
    always_on_waits: HashMap<(TenantId, Uuid), OffsetDateTime>,
    /// A workspace's own limits (`tenants.max_sandboxes`, `tenants.max_builds`).
    limits: HashMap<TenantId, (Option<u32>, Option<u32>)>,
    /// Cumulative per-slot counts reported by `ruum-gateway` (card W-3c), keyed by tenant,
    /// app, deployment, gateway and slot start.
    gateway_metrics: HashMap<(TenantId, NodeId, Uuid, Uuid, OffsetDateTime), GatewayMetricSlot>,
    /// Post-publish automatic rollback watches (card W-3c).
    rollback_watches: HashMap<(TenantId, Uuid), RollbackWatch>,
    /// The starts before a release (card RT-SEC, `app_release_starts`): app and expiry per
    /// deployment.
    release_starts: HashMap<(TenantId, Uuid), (NodeId, OffsetDateTime)>,
    /// Until when a preview's stages have a runner (`app_deployments.run_lease_until`).
    run_leases: HashMap<(TenantId, Uuid), OffsetDateTime>,
    /// The releases that change the live side of an app (`app_release_runs`).
    release_runs: HashMap<(TenantId, Uuid), ReleaseRun>,
    /// When a record of `release_runs` was taken over (`app_release_runs.taken_at`).
    runs_taken_at: HashMap<(TenantId, Uuid), OffsetDateTime>,
    /// What [`AppStore::release_start_compat_until`] answers (tests set it; default none).
    release_start_compat_until: Option<OffsetDateTime>,
    /// The rebuilds of lost app images (card APP-HEAL), by tenant and row ID, with the end of
    /// a `running` row's claim.
    image_heals: HashMap<(TenantId, Uuid), (ImageHeal, OffsetDateTime)>,
    /// The app, the lost and the new image of each rebuild (`app_image_heals.moved_to`).
    images_moved: Vec<((TenantId, NodeId), String, String)>,
}

/// Calls that fail before they change anything, as a database that is out of reach.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Faults {
    /// How many of the next calls of [`AppStore::release`] fail.
    pub(crate) releases: std::sync::atomic::AtomicU32,
    /// How many of the next calls of [`AppStore::grant_bindings`] fail.
    pub(crate) grants: std::sync::atomic::AtomicU32,
    /// How many of the next calls of [`AppStore::request_release_repair`] fail.
    pub(crate) repairs: std::sync::atomic::AtomicU32,
    /// Every renewal of a preview's lease fails while this is set.
    pub(crate) renewals: std::sync::atomic::AtomicBool,
    /// Another server holds every live switch while this is set.
    pub(crate) switch_taken: std::sync::atomic::AtomicBool,
    /// Reads of apps and of retired slots fail while this is set (card LR-4).
    pub(crate) sandbox_reads: std::sync::atomic::AtomicBool,
    /// Every app is in the trash while this is set (for a store without a tree).
    pub(crate) trashed: std::sync::atomic::AtomicBool,
    /// These apps are in the trash (for a store without a tree).
    pub(crate) in_trash: Mutex<Vec<NodeId>>,
    /// How many reads of an app, a deployment and a standing came (the cost of a request).
    pub(crate) reads: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl Faults {
    fn hit(left: &std::sync::atomic::AtomicU32) -> Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        match left.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)) {
            Ok(_) => Err(Error::Internal("the store failed (test)".into())),
            Err(_) => Ok(()),
        }
    }
}

#[cfg(test)]
impl MemoryAppStore {
    /// The lease of the preview `id` ran out.
    pub(crate) fn expire_preview_lease(&self, tenant: TenantId, id: Uuid) {
        let past = crate::now() - time::Duration::seconds(1);
        self.st().run_leases.insert((tenant, id), past);
    }

    /// Moves the start of the release `deployment` back by `by`.
    pub(crate) fn age_release_run(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        by: std::time::Duration,
    ) {
        let mut st = self.st();
        let run = st.release_runs.get_mut(&(tenant, deployment));
        run.expect("a record").started_at -= by;
    }

    /// Makes `id` a preview of the release before leases (card PUBLISH-2).
    pub(crate) fn drop_preview_lease(&self, tenant: TenantId, id: Uuid) {
        self.st().run_leases.remove(&(tenant, id));
    }

    /// Moves the creation of `id` back by `by`.
    pub(crate) fn age_deployment(&self, tenant: TenantId, id: Uuid, by: std::time::Duration) {
        let mut st = self.st();
        let d = st.deployments.get_mut(&(tenant, id)).expect("a deployment");
        d.created_at -= by;
    }
}

/// The stores that [`AppStore::set_tree`] gives.
type Tree = (
    Arc<dyn crate::nodes::NodeStore>,
    Arc<dyn crate::providers::store::TypedNodeStore>,
);

impl Inner {
    /// The slots after `after` that name an instance or an abandoned start, and whether the
    /// deployment of each is the live one or an open preview.
    fn retired_candidates(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
    ) -> Vec<(RetiredSandboxSlot, bool)> {
        self.sandbox_slots
            .iter()
            .filter_map(|((tenant, deployment, env), slot)| {
                let lease_live = slot.lease_live(std::time::Instant::now());
                let instance_id = slot.instance.or(slot.pending.filter(|_| !lease_live))?;
                if !after.is_none_or(|cur| (*tenant, *deployment) > cur) {
                    return None;
                }
                let dep = self.deployments.get(&(*tenant, *deployment))?;
                let app = self.apps.get(&(*tenant, dep.app_node_id))?;
                let active = *env == dep.environment
                    && match dep.environment {
                        Environment::Live => {
                            dep.state == DeploymentState::Live
                                && app.live_deployment_id == Some(dep.id)
                        }
                        Environment::Preview => {
                            matches!(
                                dep.state,
                                DeploymentState::Pending
                                    | DeploymentState::Running
                                    | DeploymentState::Ready
                            ) && dep.expires_at.is_none_or(|t| t > now)
                        }
                    };
                let slot = RetiredSandboxSlot {
                    tenant_id: *tenant,
                    app_node_id: dep.app_node_id,
                    deployment_id: *deployment,
                    environment: *env,
                    instance_id,
                    pending: slot.instance.is_none(),
                    secrets_rev: slot.secrets_rev,
                };
                Some((slot, active))
            })
            .collect()
    }

    fn insert_release_run(&mut self, ctx: &Context, run: NewReleaseRun, owner: Uuid) -> Result<()> {
        if !self.apps.contains_key(&(ctx.tenant, run.app_node_id)) {
            return Err(Error::not_found("app"));
        }
        self.release_runs.insert(
            (ctx.tenant, run.deployment_id),
            ReleaseRun {
                tenant_id: ctx.tenant,
                app_node_id: run.app_node_id,
                deployment_id: run.deployment_id,
                actor: ctx.actor,
                regrant_live: run.regrant_live,
                migrations: run.migrations,
                targets: run.targets,
                owner,
                trash_seq: run.trash_seq,
                started_at: crate::now(),
            },
        );
        Ok(())
    }

    /// Whether `fence` (if any) holds ([`RunFence`]). Without the trash of the app, which only the
    /// Postgres store sees: this store does not hold the deliveries of the nodes area. The service
    /// looks at the trash before each release and repair.
    fn holds(&self, tenant: TenantId, fence: Option<RunFence>) -> Result<()> {
        let Some(f) = fence else {
            return Ok(());
        };
        match self.release_runs.get(&(tenant, f.deployment)) {
            Some(r) if r.fence() == f => Ok(()),
            _ => Err(super::release_run_lost()),
        }
    }

    /// The rule of [`AppStore::stale_previews`].
    fn preview_is_stale(
        &self,
        d: &DeploymentRow,
        now: OffsetDateTime,
        unleased: Option<std::time::Duration>,
    ) -> bool {
        d.environment == Environment::Preview
            && d.state.is_moving()
            && match self.run_leases.get(&(d.tenant_id, d.id)) {
                Some(until) => *until < now || d.expires_at.is_some_and(|t| t <= now),
                None => unleased.is_some_and(|age| d.created_at < now - age),
            }
    }

    /// The count of a sandbox admission (card LIM-1): the tenant's limit, its other slots that
    /// run, and whether the slot `key` runs already. Each of the `kept` always-on apps counts as one
    /// (as in the Postgres store).
    fn sandbox_count(
        &self,
        key: (TenantId, Uuid, Environment),
        default_limit: u32,
        now: std::time::Instant,
        kept: &[NodeId],
    ) -> (u32, usize, bool) {
        let (tenant, deployment, environment) = key;
        // The kept app whose live slot this is.
        let place = |d: Uuid, e: Environment| {
            let app = self.deployments.get(&(tenant, d))?.app_node_id;
            (e == Environment::Live && kept.contains(&app)).then_some(app)
        };
        let own_place = place(deployment, environment);
        let places = kept.iter().filter(|k| own_place != Some(**k)).count();
        let limit = self
            .limits
            .get(&tenant)
            .and_then(|l| l.0)
            .unwrap_or(default_limit);
        // The old versions of a kept app that run, and this slot when it is one.
        let old = |app: NodeId| {
            let live = self
                .apps
                .get(&(tenant, app))
                .and_then(|a| a.live_deployment_id);
            self.sandbox_slots
                .iter()
                .filter(|((t, d, e), slot)| {
                    *t == tenant
                        && (*d, *e) != (deployment, environment)
                        && slot.running(now)
                        && place(*d, *e) == Some(app)
                        && Some(*d) != live
                })
                .count()
                + usize::from(own_place == Some(app) && Some(deployment) != live)
        };
        let old: usize = kept
            .iter()
            .map(|app| crate::apps::limits::old_versions_that_count(old(*app)))
            .sum();
        let others = self
            .sandbox_slots
            .iter()
            .filter(|((t, d, e), slot)| {
                *t == tenant
                    && (*d, *e) != (deployment, environment)
                    && slot.running(now)
                    && place(*d, *e).is_none()
            })
            .count()
            + old
            + places;
        let own = self.sandbox_slots.get(&key).is_some_and(|s| s.running(now));
        (limit, others, own)
    }
}

/// `app_name` and `moved_to_app_node_id` of a `retired_app_slugs` row (card ADDR-1).
#[derive(Clone, Default)]
struct SlugMeta {
    app_name: Option<String>,
    moved_to: Option<NodeId>,
}

impl Inner {
    /// Whether an app row of `tenant` holds `slug`.
    fn slug_held(&self, tenant: TenantId, slug: &str) -> bool {
        self.apps
            .values()
            .any(|a| a.tenant_id == tenant && a.slug == slug)
    }

    /// The former address `slug` of `tenant` (see [`AppStore::retired_slug`]).
    fn retired(&self, tenant: TenantId, slug: &str) -> Option<RetiredSlug> {
        if !self.app_slugs.contains_key(&(tenant, slug.to_string())) || self.slug_held(tenant, slug)
        {
            return None;
        }
        let meta = self
            .slug_meta
            .get(&(tenant, slug.to_string()))
            .cloned()
            .unwrap_or_default();
        Some(RetiredSlug {
            slug: slug.to_string(),
            app_name: meta.app_name,
            // A link to an app that is gone counts as none (as in Postgres).
            moved_to: meta
                .moved_to
                .filter(|m| self.apps.contains_key(&(tenant, *m))),
        })
    }

    /// The app slug of the "moved" page of the former address `app_slug` (the gateway's
    /// lookup, [`MemoryAppStore::moved_lookup`]).
    fn moved_target(&self, tenant: TenantId, app_slug: &str) -> Option<String> {
        let target = self.retired(tenant, app_slug)?.moved_to?;
        self.apps
            .get(&(tenant, target))
            .map(|a| a.slug.clone())
            .filter(|s| s != app_slug)
    }
}

/// One platform-wide sweep lease (`app_sweep_leases`).
#[derive(Clone, Copy)]
struct MemSweepLease {
    holder: Uuid,
    claimed_until: std::time::Instant,
    next_run_at: std::time::Instant,
}

/// What makes two releases of an app the same version for the platform: for a static app the archive,
/// else the image, where all images that rebuilds of the app connect are one (the smallest names it).
fn content_of(st: &Inner, d: &DeploymentRow) -> String {
    let Some(image) = &d.image_digest else {
        return crate::blobs::Hash(d.archive.content_hash).to_hex();
    };
    let mut same = std::collections::BTreeSet::from([image.clone()]);
    loop {
        let before = same.len();
        for (app, old, new) in &st.images_moved {
            if *app == (d.tenant_id, d.app_node_id) && (same.contains(old) || same.contains(new)) {
                same.extend([old.clone(), new.clone()]);
            }
        }
        if same.len() == before {
            return same.pop_first().unwrap_or_default();
        }
    }
}

/// Refuses an approval request that names a release a sweep gave up.
fn refuse_reclaimed(st: &Inner, tenant: TenantId, deployment: Uuid) -> Result<()> {
    match st.deployments.get(&(tenant, deployment)) {
        Some(d) if d.artifacts_reclaimed_at.is_some() => {
            Err(super::super::image_gc::version_reclaimed(deployment))
        }
        _ => Ok(()),
    }
}

/// The app and the content of every release that an open approval request names (a preview keeps its
/// own image and files).
fn asked_contents(st: &Inner, tenant: TenantId) -> std::collections::HashSet<(NodeId, String)> {
    let now = crate::now();
    st.approvals
        .values()
        .filter(|a| a.tenant_id == tenant)
        .filter(|a| {
            let kept = st.approvals_kept.get(&(tenant, a.id));
            a.expires_at > now || kept.is_some_and(|t| *t > now)
        })
        .filter(|a| matches!(a.status.as_str(), "pending" | "approved"))
        .filter_map(|a| st.deployments.get(&(tenant, a.deployment_id)))
        .filter(|d| d.environment == Environment::Live && d.version_id.is_some())
        .map(|d| (d.app_node_id, content_of(st, d)))
        .collect()
}

/// The releases of `tenant` (of `app`, when it is set) that stay ([`KEPT_RELEASES`]): those whose
/// content is among the newest ones (the live content is the newest of all), and those that an
/// open approval request names.
fn retained_releases(
    st: &Inner,
    tenant: TenantId,
    app: Option<NodeId>,
) -> std::collections::HashSet<Uuid> {
    let mut by_app: HashMap<NodeId, Vec<&DeploymentRow>> = HashMap::new();
    for d in st.deployments.values() {
        if d.tenant_id == tenant
            && app.is_none_or(|a| d.app_node_id == a)
            && d.environment == Environment::Live
            && d.version_id.is_some()
        {
            by_app.entry(d.app_node_id).or_default().push(d);
        }
    }
    let asked = asked_contents(st, tenant);
    let mut kept = std::collections::HashSet::new();
    for list in by_app.values_mut() {
        list.sort_by_key(|d| std::cmp::Reverse((d.created_at, d.id)));
        let mut newest: Vec<String> = Vec::new();
        for d in list.iter() {
            let c = content_of(st, d);
            if !newest.contains(&c) && newest.len() <= KEPT_RELEASES {
                newest.push(c.clone());
            }
            if newest.contains(&c) || asked.contains(&(d.app_node_id, c)) {
                kept.insert(d.id);
            }
        }
    }
    kept
}

/// One sandbox slot (the columns of `sandbox_slots`).
#[derive(Clone, Default)]
struct MemSlot {
    instance: Option<Uuid>,
    pending: Option<Uuid>,
    token: Option<Uuid>,
    lease_until: Option<std::time::Instant>,
    secrets_rev: Option<i64>,
    retired: Vec<Uuid>,
    /// Until when the instance counts as running (card LIM-1).
    active_until: Option<std::time::Instant>,
    /// The version of `active_until` (it grows with every change).
    activity: i64,
}

/// The restarts of a sandbox slot (card SANDBOX-2).
#[derive(Clone, Copy)]
struct MemRestart {
    /// The crashes in a row.
    count: u32,
    at: std::time::Instant,
    /// The instance that the last restart replaced.
    instance: Uuid,
    /// The last instance replaced after a crash of the app, and when.
    crashed: Option<(Uuid, OffsetDateTime)>,
}

impl MemSlot {
    /// Whether `claim` wins this slot ([`AppStore::claim_sandbox_slot`]).
    fn claimable(&self, claim: &SlotClaim, now: std::time::Instant) -> bool {
        let instance_free = self.instance.is_none() || self.instance == claim.replaces;
        let start_free =
            self.pending.is_none() || (!self.lease_live(now) && self.pending == claim.abandoned);
        instance_free && start_free
    }

    /// Gives the slot to `claim`: the replaced instance and start are retired.
    fn claim(&mut self, claim: &SlotClaim, now: std::time::Instant) {
        let mut retired = std::mem::take(&mut self.retired);
        retired.extend(self.pending.iter().chain(self.instance.iter()));
        let cut = retired.len().saturating_sub(SLOT_RETIRED_KEPT);
        retired.drain(..cut);
        *self = MemSlot {
            instance: None,
            pending: Some(claim.pending),
            token: Some(claim.token),
            lease_until: Some(now + claim.lease),
            secrets_rev: None,
            retired,
            active_until: self.active_until,
            activity: self.activity,
        };
    }

    /// Whether the slot counts against the workspace limit (card LIM-1).
    fn running(&self, now: std::time::Instant) -> bool {
        self.active_until.is_some_and(|t| t > now) || self.lease_live(now)
    }

    fn lease_live(&self, now: std::time::Instant) -> bool {
        self.pending.is_some() && self.lease_until.is_some_and(|t| t > now)
    }

    fn view(&self, now: std::time::Instant) -> SandboxSlot {
        SandboxSlot {
            instance: self.instance,
            pending: self.pending,
            lease_live: self.lease_live(now),
            secrets_rev: self.secrets_rev,
            retired: self.retired.clone(),
            activity: self
                .active_until
                .is_some_and(|t| t > now)
                .then_some(self.activity),
        }
    }
}

/// The in-memory store. With a journal, `update_settings` appends its entry there.
pub struct MemoryAppStore {
    raw_retention: Mutex<Option<RawRetentionHook>>,
    journal: Option<Arc<MemoryJournal>>,
    inner: Arc<Mutex<Inner>>,
    /// What one deployment row costs a read of the static sites' rows (tests: a store with a
    /// long history; zero by default).
    row_read_delay: Mutex<std::time::Duration>,
    /// The nodes and the typed nodes ([`AppStore::set_tree`]).
    tree: std::sync::OnceLock<Tree>,
    /// How many of the next calls of [`AppStore::revoke_bindings`] with this reason fail
    /// before they change anything (tests: a database error in a revocation; none by default).
    failing_revokes: Mutex<Option<(RevokeReason, u32)>>,
    /// How many of the next calls of [`AppStore::end_sandbox_start`] that name an instance fail
    /// before they change anything (tests; none by default).
    failing_start_ends: Mutex<u32>,
    /// The chunks of the calls of [`AppStore::mark_chunks`] (tests: this store has no chunk records).
    marked_chunks: Mutex<Vec<crate::blobs::Hash>>,
    /// Faults of the tests of card PUBLISH-2.
    #[cfg(test)]
    pub(crate) faults: Faults,
    /// Serializes the audited address changes (card ADDR-1): the change, its audit record and
    /// a possible undo run as one unit, as a Postgres transaction does.
    address_ops: tokio::sync::Mutex<()>,
    /// Closes the project publications of a tenant whose public-apps approval is withdrawn
    /// ([`AppStore::set_publication_cleanup`], T-199).
    publications: Mutex<Option<Arc<dyn crate::publication::PublicationCleanup>>>,
    /// The places of always-on apps are on, and which plans allow them ([`AppStore::set_always_on`]).
    always_on: Mutex<Option<crate::apps::keeper::PlanAllows>>,
    /// Held over the count of the always-on apps and the write of a release that adds one, as the lock
    /// of the workspace in Postgres.
    always_on_releases: tokio::sync::Mutex<()>,
}

impl MemoryAppStore {
    /// Sets what [`AppStore::release_start_compat_until`] answers (tests; card RT-SEC).
    #[doc(hidden)]
    pub fn set_release_start_compat_until(&self, until: Option<OffsetDateTime>) {
        self.st().release_start_compat_until = until;
    }

    pub fn new(journal: Option<Arc<MemoryJournal>>) -> Self {
        let inner = Arc::new(Mutex::new(Inner::default()));
        if let Some(feed) = journal.as_ref().and_then(|j| j.invalidations()) {
            let inner = inner.clone();
            feed.set_slugs(Box::new(move |tenant| {
                let st = inner.lock().expect("app store lock");
                st.tenants.get(&tenant).map(|t| t.slug.clone())
            }));
        }
        Self {
            journal,
            inner,
            raw_retention: Mutex::new(None),
            row_read_delay: Mutex::new(std::time::Duration::ZERO),
            tree: std::sync::OnceLock::new(),
            failing_revokes: Mutex::new(None),
            failing_start_ends: Mutex::new(0),
            marked_chunks: Mutex::new(Vec::new()),
            #[cfg(test)]
            faults: Faults::default(),
            address_ops: tokio::sync::Mutex::new(()),
            publications: Mutex::new(None),
            always_on: Mutex::new(None),
            always_on_releases: tokio::sync::Mutex::new(()),
        }
    }

    /// The live apps of `tenant` that ask to be always on, in the order of the places.
    async fn places(
        &self,
        tenant: TenantId,
        allowed: bool,
    ) -> Result<crate::apps::limits::AlwaysOnPlaces> {
        let mut apps: Vec<(Option<OffsetDateTime>, NodeId)> = {
            let st = self.st();
            st.apps
                .values()
                .filter(|a| a.tenant_id == tenant)
                .filter_map(|a| st.deployments.get(&(tenant, a.live_deployment_id?)))
                .filter(|d| {
                    d.environment == Environment::Live
                        && d.state == DeploymentState::Live
                        && crate::apps::keeper::asks_always_on(d.manifest.as_ref())
                })
                .map(|d| {
                    let waits = st.always_on_waits.get(&(tenant, d.id)).copied();
                    (waits, d.app_node_id)
                })
                .collect()
        };
        apps.sort();
        let mut places = crate::apps::limits::AlwaysOnPlaces {
            allowed,
            apps: Vec::new(),
        };
        for (_, app) in apps {
            let standing = self.standing(tenant, app).await?;
            places
                .apps
                .push((app, crate::apps::run_gate::may_run(&standing)));
        }
        Ok(places)
    }

    /// The apps that are kept always on: the plan and the trees are read before the lock of the store.
    async fn kept(&self, tenant: TenantId) -> Result<Vec<NodeId>> {
        Ok(self
            .always_on_places(tenant)
            .await?
            .map(|p| p.kept())
            .unwrap_or_default())
    }

    /// Makes the next `n` calls of [`AppStore::revoke_bindings`] with `reason` fail with an
    /// internal error before they change anything, as a Postgres transaction that rolls back
    /// (tests of a failed revocation, Kimi run 13 B-1 finding 1).
    pub fn fail_revokes(&self, reason: RevokeReason, n: u32) {
        *self.failing_revokes.lock().expect("failing revokes") = Some((reason, n));
    }

    /// Lets `by` go by for the bindings (tests; `events::memory::MemoryEventStore::age` does it for the
    /// events).
    #[doc(hidden)]
    pub fn age_bindings(&self, by: std::time::Duration) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for b in st.bindings.values_mut() {
            b.created_at -= by;
        }
    }

    /// Takes `scope` from every binding row and changes nothing else (tests).
    #[cfg(test)]
    pub(crate) fn narrow_bindings(&self, scope: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for b in st.bindings.values_mut() {
            b.scopes.retain(|s| s != scope);
        }
    }

    /// Makes the next `n` calls of [`AppStore::end_sandbox_start`] that name an instance fail with
    /// an internal error before they change anything (tests of a start that cannot be recorded,
    /// card SANDBOX-2).
    pub fn fail_sandbox_start_ends(&self, n: u32) {
        *self.failing_start_ends.lock().expect("failing start ends") = n;
    }

    /// The chunks that [`AppStore::mark_chunks`] got, in order (tests; card FILES-SAFE).
    pub fn marked_chunks(&self) -> Vec<crate::blobs::Hash> {
        self.marked_chunks.lock().expect("marked chunks").clone()
    }

    /// Makes [`AppStore::static_deployments`] and [`AppStore::app_deployment_ids_after`] take
    /// `delay` for each row they read (tests of the purge at scale, backlog W2S-4).
    pub fn set_row_read_delay(&self, delay: std::time::Duration) {
        *self.row_read_delay.lock().expect("row read delay") = delay;
    }

    /// Waits what reading `rows` deployment rows costs (see `set_row_read_delay`).
    async fn read_rows(&self, rows: usize) {
        let delay = *self.row_read_delay.lock().expect("row read delay");
        if !delay.is_zero() {
            tokio::time::sleep(delay.saturating_mul(u32::try_from(rows).unwrap_or(u32::MAX))).await;
        }
    }

    /// Sets a workspace's own limits on running sandboxes and builds (card LIM-1; the columns
    /// `tenants.max_sandboxes` and `tenants.max_builds` in Postgres). `None`: the server's.
    pub fn set_workspace_limits(
        &self,
        tenant: TenantId,
        sandboxes: Option<u32>,
        builds: Option<u32>,
    ) {
        self.st().limits.insert(tenant, (sandboxes, builds));
    }

    /// Sets what [`AppStore::storage_usage`] answers for `tenant` (the in-memory store sees no
    /// files; tests of the static quota set it).
    pub fn set_storage_usage(&self, tenant: TenantId, usage: StorageUsage) {
        self.st().storage.insert(tenant, usage);
    }

    /// The app slug of the "moved" page of the former address `app_slug` of the tenant with
    /// the slug `tenant_slug` (what `ruum_app_moved_lookup` of migration 0029 answers; the
    /// in-memory store sees no trash).
    pub fn moved_lookup(&self, tenant_slug: &str, app_slug: &str) -> Option<String> {
        let st = self.st();
        let tenant = st
            .tenants
            .values()
            .find(|t| t.slug == tenant_slug)
            .map(|t| t.tenant_id)?;
        st.moved_target(tenant, app_slug)
    }

    fn st(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("app store lock")
    }

    /// Appends the entries to the journal (when the store has one); the change of the first.
    fn journal(
        &self,
        ctx: &Context,
        node: NodeId,
        entries: Vec<(EventType, Value)>,
        at: OffsetDateTime,
    ) -> Result<ChangeInfo> {
        let mut first = None;
        for (event, data) in entries {
            let change = match &self.journal {
                Some(j) => {
                    let e = j.append(
                        ctx,
                        NewEntry {
                            node_id: Some(node),
                            revision: None,
                            event,
                            data,
                        },
                    )?;
                    ChangeInfo {
                        seq: Some(e.seq),
                        actor: ctx.actor,
                        at: e.at,
                    }
                }
                None => ChangeInfo {
                    seq: None,
                    actor: ctx.actor,
                    at,
                },
            };
            first.get_or_insert(change);
        }
        Ok(first.unwrap_or(ChangeInfo {
            seq: None,
            actor: ctx.actor,
            at,
        }))
    }
}

/// Inserts a deployment row under the lock (the checks of [`AppStore::insert_deployment`]).
fn insert_row(
    st: &mut Inner,
    ctx: &Context,
    d: &NewDeployment,
    version: Option<VersionId>,
    now: OffsetDateTime,
) -> Result<DeploymentRow> {
    let tenant = ctx.tenant;
    if !st.apps.contains_key(&(tenant, d.app_node_id)) {
        return Err(Error::not_found("app"));
    }
    if st
        .deployments
        .values()
        .any(|x| x.tenant_id == tenant && (x.id == d.id || x.short_id == d.short_id))
    {
        return Err(Error::api(
            crate::error::ErrorCode::Conflict,
            "the deployment exists",
        ));
    }
    let release = d.is_release();
    if d.environment == Environment::Preview && d.state.is_moving() {
        st.run_leases
            .insert((tenant, d.id), crate::now() + super::PREVIEW_LEASE);
    }
    Ok(DeploymentRow {
        tenant_id: tenant,
        id: d.id,
        app_node_id: d.app_node_id,
        environment: d.environment,
        state: d.state,
        short_id: d.short_id.clone(),
        version_id: version,
        label: d.label.clone(),
        draft: d.draft.clone(),
        source: d.source.clone(),
        archive: d.archive.clone(),
        manifest: d.manifest.clone(),
        stages: d.stages.clone(),
        migrations: d.migrations.clone(),
        check_result: None,
        published_from: d.published_from,
        approval_id: None,
        created_by: ctx.actor,
        created_at: now,
        published_at: release.then_some(now),
        expires_at: d.expires_at,
        image_digest: d.image_digest.clone(),
        artifacts_reclaimed_at: None,
    })
}

/// Makes `row` the live deployment of its app (the old one `superseded`) and fixes the slug.
fn switch_live(
    st: &mut Inner,
    tenant: TenantId,
    row: &DeploymentRow,
    replaced_state: DeploymentState,
    now: OffsetDateTime,
) {
    let Some(app) = st.apps.get_mut(&(tenant, row.app_node_id)) else {
        return;
    };
    let old = app.live_deployment_id.replace(row.id);
    app.slug_fixed_at.get_or_insert(now);
    app.updated_at = now;
    if let Some(old) = old
        && let Some(prev) = st.deployments.get_mut(&(tenant, old))
    {
        prev.state = replaced_state;
    }
}

/// Inserts a pending approval row (card W-2s; W-3b).
fn insert_approval_in(st: &mut Inner, ctx: &Context, a: NewApproval) -> Result<ApprovalRow> {
    let tenant = ctx.tenant;
    if !st.deployments.contains_key(&(tenant, a.deployment_id)) {
        return Err(Error::not_found("deployment"));
    }
    let row = ApprovalRow {
        tenant_id: tenant,
        id: a.id,
        app_node_id: a.app_node_id,
        deployment_id: a.deployment_id,
        status: "pending".into(),
        changes: a.changes,
        bound_archive_hash: a.bound_archive_hash,
        bound_manifest_hash: a.bound_manifest_hash,
        bound_bindings: a.bound_bindings,
        requested_by: ctx.actor,
        decided_by: None,
        decided_at: None,
        comment: None,
        expires_at: a.expires_at,
        used_at: None,
        telemetry_fields: Value::Array(Vec::new()),
        classes: Value::Array(Vec::new()),
        trash_seq: 0,
        created_at: crate::now(),
    };
    st.approvals.insert((tenant, row.id), row.clone());
    Ok(row)
}

fn ensure(st: &mut Inner, tenant: TenantId, candidates: &[String]) -> Result<TenantAppSettings> {
    if let Some(t) = st.tenants.get(&tenant) {
        return Ok(t.clone());
    }
    let slug = candidates
        .iter()
        .find(|c| !st.tenant_slugs.contains_key(c.as_str()))
        .ok_or_else(no_free_slug)?
        .clone();
    st.tenant_slugs.insert(slug.clone(), tenant);
    let row = TenantAppSettings {
        tenant_id: tenant,
        slug,
        public_apps_approved: false,
        custom_domains_approved: false,
    };
    st.tenants.insert(tenant, row.clone());
    Ok(row)
}

#[async_trait]
impl AppStore for MemoryAppStore {
    fn set_raw_retention_hook(&self, hook: RawRetentionHook) {
        *self.raw_retention.lock().expect("raw retention") = Some(hook);
    }

    async fn mark_chunks(&self, _: TenantId, chunks: &[crate::blobs::Hash]) -> Result<()> {
        let mut marked = self.marked_chunks.lock().expect("marked chunks");
        marked.extend_from_slice(chunks);
        Ok(())
    }

    async fn tenant_settings(&self, tenant: TenantId) -> Result<Option<TenantAppSettings>> {
        Ok(self.st().tenants.get(&tenant).cloned())
    }

    async fn settings_of_tenants(
        &self,
        tenants: &[TenantId],
    ) -> Result<HashMap<TenantId, TenantAppSettings>> {
        let st = self.st();
        let found = tenants.iter().filter_map(|t| st.tenants.get(t));
        Ok(found.map(|s| (s.tenant_id, s.clone())).collect())
    }

    async fn ensure_tenant_settings(
        &self,
        tenant: TenantId,
        candidates: &[String],
    ) -> Result<TenantAppSettings> {
        ensure(&mut self.st(), tenant, candidates)
    }

    async fn set_approval(
        &self,
        tenant: TenantId,
        candidates: &[String],
        change: ApprovalChange,
    ) -> Result<TenantAppSettings> {
        let revoked = change.public_apps == Some(false);
        let after = {
            let mut st = self.st();
            ensure(&mut st, tenant, candidates)?;
            let row = st.tenants.get_mut(&tenant).expect("ensured above");
            if let Some(p) = change.public_apps {
                row.public_apps_approved = p;
            }
            if let Some(d) = change.custom_domains {
                row.custom_domains_approved = d;
            }
            row.clone()
        };
        // After the flag is off: a save checks the flag under the publication store's write
        // lock, which the closing takes too (T-199).
        let hook = self.publications.lock().expect("publication hook").clone();
        if revoked && let Some(hook) = hook {
            hook.on_public_apps_revoked(&crate::publication::platform_ctx(tenant))
                .await?;
        }
        if change.public_apps.is_some()
            && let Some(j) = &self.journal
        {
            j.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::tenant_apps_changed(tenant),
            );
        }
        Ok(after)
    }

    fn set_publication_cleanup(
        &self,
        cleanup: Option<Arc<dyn crate::publication::PublicationCleanup>>,
        _authz: Arc<dyn crate::authz::Authz>,
    ) {
        *self.publications.lock().expect("publication hook") = cleanup;
    }

    async fn slug_state(&self, tenant: TenantId, slug: &str, node: NodeId) -> Result<SlugState> {
        let st = self.st();
        if let Some(a) = st
            .apps
            .values()
            .find(|a| a.tenant_id == tenant && a.slug == slug && a.node_id != node)
        {
            return Ok(SlugState::InUse(a.node_id));
        }
        Ok(match st.app_slugs.get(&(tenant, slug.to_string())) {
            Some(n) if *n != node => SlugState::Retired,
            _ => SlugState::Free,
        })
    }

    async fn app_host_known(
        &self,
        tenant_slug: &str,
        app_slug: &str,
        short_id: Option<&str>,
    ) -> Result<bool> {
        let st = self.st();
        let Some(tenant) = st
            .tenants
            .values()
            .find(|t| t.slug == tenant_slug)
            .map(|t| t.tenant_id)
        else {
            return Ok(false);
        };
        let Some(app) = st
            .apps
            .values()
            .find(|a| a.tenant_id == tenant && a.slug == app_slug)
        else {
            // A former address with a "moved" page serves that page (card ADDR-1).
            return Ok(short_id.is_none() && st.moved_target(tenant, app_slug).is_some());
        };
        let Some(short) = short_id else {
            return Ok(app.live_deployment_id.is_some());
        };
        let now = crate::now();
        Ok(st.deployments.values().any(|d| {
            d.tenant_id == tenant
                && d.app_node_id == app.node_id
                && d.short_id == short
                && d.environment == Environment::Preview
                && matches!(
                    d.state,
                    DeploymentState::Pending | DeploymentState::Running | DeploymentState::Ready
                )
                && d.expires_at.is_none_or(|e| e > now)
        }))
    }

    async fn insert_app(&self, ctx: &Context, app: NewApp) -> Result<Option<AppRow>> {
        let mut st = self.st();
        let tenant = ctx.tenant;
        if st.apps.contains_key(&(tenant, app.node_id)) {
            return Err(Error::api(
                crate::error::ErrorCode::Conflict,
                "the app row exists",
            ));
        }
        let key = (tenant, app.slug.clone());
        let taken_now = st
            .apps
            .values()
            .any(|a| a.tenant_id == tenant && a.slug == app.slug);
        let used_by_other = st.app_slugs.get(&key).is_some_and(|n| *n != app.node_id);
        if taken_now || used_by_other {
            return Ok(None);
        }
        let now = crate::now();
        let row = AppRow {
            tenant_id: tenant,
            node_id: app.node_id,
            slug: app.slug,
            settings: app.settings,
            live_deployment_id: None,
            slug_fixed_at: None,
            created_at: now,
            updated_at: now,
        };
        st.app_slugs.insert(key, app.node_id);
        st.apps.insert((tenant, app.node_id), row.clone());
        Ok(Some(row))
    }

    async fn insert_app_reusing(
        &self,
        ctx: &Context,
        app: NewApp,
        audit: &dyn crate::audit::AuditLog,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Option<AppRow>> {
        let _unit = self.address_ops.lock().await;
        let tenant = ctx.tenant;
        let key = (tenant, app.slug.clone());
        let node = app.node_id;
        let (row, before_owner, before_meta) = {
            let mut st = self.st();
            if st.apps.contains_key(&(tenant, app.node_id)) {
                return Err(Error::api(
                    crate::error::ErrorCode::Conflict,
                    "the app row exists",
                ));
            }
            if st.slug_held(tenant, &app.slug) || !st.app_slugs.contains_key(&key) {
                return Ok(None);
            }
            let now = crate::now();
            let row = AppRow {
                tenant_id: tenant,
                node_id: app.node_id,
                slug: app.slug,
                settings: app.settings,
                live_deployment_id: None,
                slug_fixed_at: None,
                created_at: now,
                updated_at: now,
            };
            let before_owner = st.app_slugs.insert(key.clone(), node);
            let before_meta = st.slug_meta.remove(&key);
            st.apps.insert((tenant, node), row.clone());
            (row, before_owner, before_meta)
        };
        // As the rollback of the Postgres transaction, also when this future is dropped during
        // the record: the slug goes back to its old row, while the state is still what this
        // call wrote (Kimi re-checks of ADDR-1).
        let undo = Undo::new(self, move |st: &mut Inner| {
            if st.app_slugs.get(&key) == Some(&node) && !st.slug_meta.contains_key(&key) {
                st.apps.remove(&(tenant, node));
                if let Some(o) = before_owner {
                    st.app_slugs.insert(key.clone(), o);
                }
                if let Some(m) = before_meta {
                    st.slug_meta.insert(key, m);
                }
            }
        });
        audit.record(ctx, entry).await?;
        undo.disarm();
        if let Some(j) = &self.journal {
            j.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::moved_changed(tenant),
            );
        }
        Ok(Some(row))
    }

    async fn note_app_name(
        &self,
        tenant: TenantId,
        slug: &str,
        node: NodeId,
        name: &str,
    ) -> Result<()> {
        let mut st = self.st();
        let key = (tenant, slug.to_string());
        if st.app_slugs.get(&key) == Some(&node) {
            st.slug_meta.entry(key).or_default().app_name = Some(name.to_string());
        }
        Ok(())
    }

    async fn retired_slug(&self, tenant: TenantId, slug: &str) -> Result<Option<RetiredSlug>> {
        Ok(self.st().retired(tenant, slug))
    }

    async fn list_retired_slugs(
        &self,
        tenant: TenantId,
        page: PageRequest,
    ) -> Result<Page<RetiredSlug>> {
        let st = self.st();
        let after = page.cursor.as_ref().map(|c| c.0.clone());
        let mut slugs: Vec<&String> = st
            .app_slugs
            .keys()
            .filter(|(t, s)| *t == tenant && after.as_ref().is_none_or(|a| s > a))
            .map(|(_, s)| s)
            .collect();
        slugs.sort();
        let limit = page.limit() as usize;
        let mut items = Vec::new();
        let mut more = false;
        for s in slugs {
            if let Some(r) = st.retired(tenant, s) {
                if items.len() == limit {
                    more = true;
                    break;
                }
                items.push(r);
            }
        }
        let next_cursor = if more {
            items.last().map(|r: &RetiredSlug| Cursor(r.slug.clone()))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn set_moved_from(
        &self,
        ctx: &Context,
        target: NodeId,
        change: &MovedChange,
        audit: &dyn crate::audit::AuditLog,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Vec<String>> {
        let _unit = self.address_ops.lock().await;
        let tenant = ctx.tenant;
        let (add, remove) = change.checked()?;
        // The rows this call changes: (key, before, after), and the list after it.
        let (changed, list) = {
            let mut st = self.st();
            if !st.apps.contains_key(&(tenant, target)) {
                return Err(Error::not_found("app"));
            }
            let mut new = 0;
            for s in &add {
                let Some(r) = st.retired(tenant, s) else {
                    return Err(not_a_former_address(change.add_index(s)));
                };
                match r.moved_to {
                    Some(m) if m != target => return Err(moved_elsewhere(s)),
                    Some(_) => {}
                    None => new += 1,
                }
            }
            let kept = st
                .slug_meta
                .iter()
                .filter(|((t, s), m)| {
                    *t == tenant && m.moved_to == Some(target) && !remove.contains(s)
                })
                .count();
            if kept + new > MAX_MOVED_FROM {
                return Err(too_many_moved());
            }
            let mut changed = Vec::new();
            for s in &remove {
                if let Some(m) = st.slug_meta.get_mut(&(tenant, s.clone()))
                    && m.moved_to == Some(target)
                {
                    changed.push(((tenant, s.clone()), m.moved_to, None));
                    m.moved_to = None;
                }
            }
            for s in &add {
                // `retired` above saw no live link elsewhere: a stale one is replaced.
                let m = st.slug_meta.entry((tenant, s.clone())).or_default();
                if m.moved_to != Some(target) {
                    changed.push(((tenant, s.clone()), m.moved_to, Some(target)));
                    m.moved_to = Some(target);
                }
            }
            let mut list: Vec<String> = st
                .slug_meta
                .iter()
                .filter(|((t, s), m)| {
                    *t == tenant && m.moved_to == Some(target) && st.retired(tenant, s).is_some()
                })
                .map(|((_, s), _)| s.clone())
                .collect();
            list.sort();
            (changed, list)
        };
        // Undo only the rows this call changed, while they still hold what it wrote, on a
        // failed record or when this future is dropped during it. Other address changes wait
        // for the unit; a purge in between keeps its own write.
        let undo = Undo::new(self, move |st: &mut Inner| {
            for (k, before, after) in changed {
                if let Some(m) = st.slug_meta.get_mut(&k)
                    && m.moved_to == after
                {
                    m.moved_to = before;
                }
            }
        });
        audit.record(ctx, entry).await?;
        undo.disarm();
        if let Some(j) = &self.journal {
            j.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::moved_changed(tenant),
            );
        }
        Ok(list)
    }

    async fn get_app(&self, tenant: TenantId, node: NodeId) -> Result<Option<AppRow>> {
        #[cfg(test)]
        self.faults
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        if self
            .faults
            .sandbox_reads
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal("the store failed (test)".into()));
        }
        Ok(self.st().apps.get(&(tenant, node)).cloned())
    }

    async fn count_apps(&self, tenant: TenantId) -> Result<u32> {
        Ok(self.st().apps.keys().filter(|(t, _)| *t == tenant).count() as u32)
    }

    async fn list_app_ids(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>> {
        let mut ids: Vec<NodeId> = self
            .st()
            .apps
            .keys()
            .filter(|(t, n)| *t == tenant && after.is_none_or(|a| *n > a))
            .map(|(_, n)| *n)
            .collect();
        ids.sort();
        ids.truncate(limit as usize);
        Ok(ids)
    }

    async fn live_job_apps(
        &self,
        after: Option<(TenantId, NodeId)>,
        limit: u32,
    ) -> Result<Vec<LiveJobs>> {
        let st = self.st();
        let mut out: Vec<LiveJobs> = st
            .deployments
            .values()
            .filter(|d| d.environment == Environment::Live && d.state == DeploymentState::Live)
            .filter(|d| after.is_none_or(|a| (d.tenant_id, d.app_node_id) > a))
            .filter(|d| {
                st.apps
                    .get(&(d.tenant_id, d.app_node_id))
                    .is_some_and(|a| a.live_deployment_id == Some(d.id))
            })
            .filter(|d| {
                let jobs = d.manifest.as_ref().and_then(|m| m.get("jobs"));
                jobs.is_some_and(|j| *j != serde_json::json!({}))
            })
            .map(|d| LiveJobs {
                tenant_id: d.tenant_id,
                app_id: d.app_node_id,
                deployment_id: d.id,
            })
            .collect();
        out.sort_by_key(|j| (j.tenant_id, j.app_id));
        out.truncate(limit as usize);
        Ok(out)
    }

    async fn always_on_apps(
        &self,
        after: Option<(TenantId, NodeId)>,
        limit: u32,
    ) -> Result<Vec<AlwaysOn>> {
        #[cfg(test)]
        if self
            .faults
            .sandbox_reads
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal("the store failed (test)".into()));
        }
        let st = self.st();
        let mut out: Vec<AlwaysOn> = st
            .apps
            .values()
            .filter(|a| after.is_none_or(|c| (a.tenant_id, a.node_id) > c))
            .filter_map(|a| st.deployments.get(&(a.tenant_id, a.live_deployment_id?)))
            .filter(|d| {
                d.environment == Environment::Live
                    && d.state == DeploymentState::Live
                    && crate::apps::keeper::asks_always_on(d.manifest.as_ref())
            })
            .map(|d| AlwaysOn {
                tenant_id: d.tenant_id,
                app_id: d.app_node_id,
                deployment_id: d.id,
            })
            .collect();
        out.sort_by_key(|a| (a.tenant_id, a.app_id));
        out.truncate(limit as usize);
        Ok(out)
    }

    fn set_always_on(&self, plans: Option<crate::apps::keeper::PlanAllows>) {
        *self.always_on.lock().expect("always-on switch") = plans;
    }

    async fn always_on_places(
        &self,
        tenant: TenantId,
    ) -> Result<Option<crate::apps::limits::AlwaysOnPlaces>> {
        let plans = self.always_on.lock().expect("always-on switch").clone();
        let Some(plans) = plans else {
            return Ok(None);
        };
        let allowed = plans(tenant).await?;
        Ok(Some(self.places(tenant, allowed).await?))
    }

    async fn always_on_standing(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        default_limit: u32,
    ) -> Result<Option<crate::apps::limits::AlwaysOnStanding>> {
        let Some(places) = self.always_on_places(tenant).await? else {
            return Ok(None);
        };
        let now = std::time::Instant::now();
        let key = (tenant, deployment, Environment::Live);
        let st = self.st();
        // As if it were kept: the others are what runs next to its place.
        let (limit, others, up) = st.sandbox_count(key, default_limit, now, &[app]);
        Ok(Some(crate::apps::limits::AlwaysOnStanding {
            allowed: places.allowed,
            kept: places.kept().contains(&app),
            up,
            full: others >= limit as usize,
            last_restart: st
                .sandbox_restarts
                .get(&key)
                .map(|r| (r.count, now.duration_since(r.at))),
        }))
    }

    async fn update_settings(
        &self,
        ctx: &Context,
        node: NodeId,
        expected: &AppSettings,
        settings: &AppSettings,
        data: Value,
    ) -> Result<Option<(AppRow, ChangeInfo)>> {
        // The compare, the write and the journal entry happen under one lock, so two updates
        // cannot write in one order and journal in the other; a failed append puts the old row
        // back (as the rollback of the Postgres transaction).
        let mut st = self.st();
        let row = st
            .apps
            .get_mut(&(ctx.tenant, node))
            .ok_or_else(|| Error::not_found("app"))?;
        if row.settings != *expected {
            return Ok(None);
        }
        let before = row.clone();
        row.settings = settings.clone();
        row.updated_at = crate::now();
        let row = row.clone();
        let change = match &self.journal {
            Some(j) => {
                let appended = j.append(
                    ctx,
                    NewEntry {
                        node_id: Some(node),
                        revision: None,
                        event: EventType::AppSettingsChanged,
                        data,
                    },
                );
                let e = match appended {
                    Ok(e) => e,
                    Err(err) => {
                        st.apps.insert((ctx.tenant, node), before);
                        return Err(err);
                    }
                };
                ChangeInfo {
                    seq: Some(e.seq),
                    actor: ctx.actor,
                    at: e.at,
                }
            }
            None => ChangeInfo {
                seq: None,
                actor: ctx.actor,
                at: row.updated_at,
            },
        };
        if expected.raw_copy_days != settings.raw_copy_days
            && let Some(hook) = &*self.raw_retention.lock().expect("raw retention")
        {
            hook(ctx.tenant, node, Some(settings.raw_copy_days));
        }
        Ok(Some((row, change)))
    }

    async fn remove_app(&self, tenant: TenantId, node: NodeId) -> Result<()> {
        let mut st = self.st();
        let had_images = st.deployments.values().any(|d| {
            d.tenant_id == tenant
                && d.app_node_id == node
                && (d.image_digest.is_some()
                    || d.manifest
                        .as_ref()
                        .is_some_and(|m| m["runtime"] == "node22"))
        });
        st.approvals
            .retain(|(t, _), a| !(*t == tenant && a.app_node_id == node));
        st.deployments
            .retain(|(t, _), d| !(*t == tenant && d.app_node_id == node));
        // The slots go with their deployments (`on delete cascade` in Postgres).
        let Inner {
            sandbox_slots,
            sandbox_restarts,
            build_slots,
            deployments,
            ..
        } = &mut *st;
        sandbox_slots.retain(|(t, d, _), _| *t != tenant || deployments.contains_key(&(*t, *d)));
        sandbox_restarts.retain(|(t, d, _), _| *t != tenant || deployments.contains_key(&(*t, *d)));
        build_slots.retain(|(t, d), _| *t != tenant || deployments.contains_key(&(*t, *d)));
        st.gateway_metrics
            .retain(|(t, a, _, _, _), _| !(*t == tenant && *a == node));
        st.rollback_watches
            .retain(|(t, _), w| !(*t == tenant && w.app_node_id == node));
        st.release_starts
            .retain(|(t, _), (a, _)| !(*t == tenant && *a == node));
        st.release_runs
            .retain(|(t, _), r| !(*t == tenant && r.app_node_id == node));
        st.image_heals
            .retain(|(t, _), (h, _)| !(*t == tenant && h.app_node_id == node));
        let existed = st.apps.remove(&(tenant, node)).is_some();
        if existed && had_images {
            st.purge_tombstones.insert((tenant, node), crate::now());
        }
        if let Some(hook) = &*self.raw_retention.lock().expect("raw retention") {
            hook(tenant, node, None);
        }
        st.purge_cursors.remove(&(tenant, node));
        for ((t, _), m) in st.slug_meta.iter_mut() {
            if *t == tenant && m.moved_to == Some(node) {
                m.moved_to = None;
            }
        }
        drop(st);
        if let Some(j) = &self.journal {
            j.record_invalidation(crate::gateway_invalidations::NewInvalidation::app_changed(
                tenant, node,
            ));
            j.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::moved_changed(tenant),
            );
        }
        Ok(())
    }

    async fn insert_deployment(&self, ctx: &Context, d: NewDeployment) -> Result<DeploymentRow> {
        let mut st = self.st();
        let now = crate::now();
        let tenant = ctx.tenant;
        let release = d.is_release().then(|| release_version(ctx, &d, None, now));
        let row = insert_row(&mut st, ctx, &d, release.as_ref().map(|(v, _)| v.id), now)?;
        if let Some((v, _)) = release {
            switch_live(&mut st, tenant, &row, DeploymentState::Superseded, now);
            st.versions
                .entry((tenant, d.app_node_id))
                .or_default()
                .push((v, row.id));
        }
        st.deployments.insert((tenant, row.id), row.clone());
        drop(st);
        if (d.is_release() || row.state == DeploymentState::Ready)
            && let Some(j) = &self.journal
        {
            j.record_invalidation(crate::gateway_invalidations::NewInvalidation::app_changed(
                tenant,
                d.app_node_id,
            ));
        }
        Ok(row)
    }

    async fn get_deployment(
        &self,
        tenant: TenantId,
        node: NodeId,
        id: Uuid,
    ) -> Result<Option<DeploymentRow>> {
        #[cfg(test)]
        self.faults
            .reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self
            .st()
            .deployments
            .get(&(tenant, id))
            .filter(|d| d.app_node_id == node)
            .cloned())
    }

    async fn previous_release(&self, dep: &DeploymentRow) -> Result<Option<Uuid>> {
        let Some(journal) = &self.journal else {
            return Ok(None);
        };
        let entries = journal.entries(dep.tenant_id);
        Ok(entries
            .iter()
            .rev()
            .find(|e| {
                e.node_id == Some(dep.app_node_id)
                    && e.event == EventType::AppDeployed
                    && e.data["deployment_id"] == serde_json::json!(dep.id)
            })
            .and_then(|e| e.data["previous_deployment_id"].as_str())
            .and_then(|id| id.parse().ok()))
    }

    async fn list_deployments(
        &self,
        tenant: TenantId,
        node: NodeId,
        environment: Option<Environment>,
        page: PageRequest,
    ) -> Result<Page<DeploymentRow>> {
        let after = page
            .cursor
            .as_ref()
            .map(decode_deployment_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut items: Vec<DeploymentRow> = self
            .st()
            .deployments
            .values()
            .filter(|d| d.tenant_id == tenant && d.app_node_id == node)
            .filter(|d| environment.is_none_or(|e| d.environment == e))
            .filter(|d| after.is_none_or(|(at, id)| (d.created_at, d.id) < (at, id)))
            .cloned()
            .collect();
        items.sort_by_key(|d| std::cmp::Reverse((d.created_at, d.id)));
        items.truncate(limit + 1);
        Ok(page_of(items, limit))
    }

    async fn list_open_previews(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
        ready_only: bool,
        page: PageRequest,
    ) -> Result<Page<DeploymentRow>> {
        let after = page
            .cursor
            .as_ref()
            .map(decode_deployment_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut items: Vec<DeploymentRow> = self
            .st()
            .deployments
            .values()
            .filter(|d| d.tenant_id == tenant && d.app_node_id == node)
            .filter(|d| d.environment == Environment::Preview)
            .filter(|d| match d.state {
                DeploymentState::Ready => true,
                DeploymentState::Pending | DeploymentState::Running => !ready_only,
                _ => false,
            })
            .filter(|d| d.expires_at.is_none_or(|t| t > now))
            .filter(|d| after.is_none_or(|(at, id)| (d.created_at, d.id) < (at, id)))
            .cloned()
            .collect();
        items.sort_by_key(|d| std::cmp::Reverse((d.created_at, d.id)));
        items.truncate(limit + 1);
        Ok(page_of(items, limit))
    }

    async fn open_preview_secrets(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
        page: PageRequest,
    ) -> Result<Page<Option<Value>>> {
        let rows = self
            .list_open_previews(tenant, node, now, false, page)
            .await?;
        Ok(Page {
            items: rows
                .items
                .into_iter()
                .map(|d| {
                    d.manifest
                        .and_then(|m| m.get("secrets").cloned())
                        .filter(|v| !v.is_null())
                })
                .collect(),
            next_cursor: rows.next_cursor,
        })
    }

    async fn set_deployment_state(
        &self,
        tenant: TenantId,
        id: Uuid,
        state: DeploymentState,
    ) -> Result<bool> {
        let app = match self.st().deployments.get_mut(&(tenant, id)) {
            Some(d) => {
                d.state = state;
                Some(d.app_node_id)
            }
            None => None,
        };
        if let Some(app) = app
            && let Some(j) = &self.journal
        {
            j.record_invalidation(crate::gateway_invalidations::NewInvalidation::app_changed(
                tenant, app,
            ));
        }
        Ok(app.is_some())
    }

    async fn update_stages(&self, tenant: TenantId, id: Uuid, stages: &Value) -> Result<bool> {
        Ok(match self.st().deployments.get_mut(&(tenant, id)) {
            Some(d) if d.state.is_moving() => {
                d.state = DeploymentState::Running;
                d.stages = stages.clone();
                true
            }
            _ => false,
        })
    }

    async fn set_image_digest(&self, tenant: TenantId, id: Uuid, digest: &str) -> Result<bool> {
        super::check_image_digest(digest)?;
        Ok(match self.st().deployments.get_mut(&(tenant, id)) {
            Some(d) if d.state.is_moving() && d.image_digest.is_none() => {
                d.image_digest = Some(digest.to_owned());
                true
            }
            _ => false,
        })
    }

    async fn sandbox_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
    ) -> Result<Option<SandboxSlot>> {
        let now = std::time::Instant::now();
        Ok(self
            .st()
            .sandbox_slots
            .get(&(tenant, deployment, environment))
            .map(|s| s.view(now)))
    }

    async fn claim_sandbox_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        claim: SlotClaim,
    ) -> Result<Option<SandboxSlot>> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        if !st.deployments.contains_key(&(tenant, deployment)) {
            return Err(Error::not_found("deployment"));
        }
        let slot = st
            .sandbox_slots
            .entry((tenant, deployment, environment))
            .or_default();
        if !slot.claimable(&claim, now) {
            return Ok(Some(slot.view(now)));
        }
        slot.claim(&claim, now);
        Ok(None)
    }

    async fn claim_sandbox_slot_within(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        claim: SlotClaim,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<SlotClaimed> {
        let kept = self.kept(tenant).await?;
        let now = std::time::Instant::now();
        let mut st = self.st();
        if !st.deployments.contains_key(&(tenant, deployment)) {
            return Err(Error::not_found("deployment"));
        }
        let key = (tenant, deployment, environment);
        if let Some(slot) = st.sandbox_slots.get(&key)
            && !slot.claimable(&claim, now)
        {
            return Ok(SlotClaimed::Lost(slot.view(now)));
        }
        let (limit, others, own) = st.sandbox_count(key, default_limit, now, &kept);
        if !own && others >= limit as usize {
            return Ok(SlotClaimed::Full { limit });
        }
        let slot = st.sandbox_slots.entry(key).or_default();
        slot.claim(&claim, now);
        let until = now + active_for;
        slot.active_until = Some(slot.active_until.map_or(until, |t| t.max(until)));
        slot.activity += 1;
        Ok(SlotClaimed::Claimed)
    }

    async fn end_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
        instance: Option<Uuid>,
        secrets_rev: Option<i64>,
    ) -> Result<bool> {
        if instance.is_some() {
            let mut failing = self.failing_start_ends.lock().expect("failing start ends");
            if *failing > 0 {
                *failing -= 1;
                return Err(Error::Internal(
                    "the end of a start was not stored (test)".into(),
                ));
            }
        }
        let mut st = self.st();
        Ok(
            match st.sandbox_slots.get_mut(&(tenant, deployment, environment)) {
                Some(slot) if slot.token == Some(token) => {
                    // Nothing was made: the slot no longer counts (card LIM-1).
                    let active_until = instance.and(slot.active_until);
                    *slot = MemSlot {
                        instance,
                        secrets_rev: instance.and(secrets_rev),
                        retired: std::mem::take(&mut slot.retired),
                        active_until,
                        activity: slot.activity + 1,
                        ..MemSlot::default()
                    };
                    true
                }
                _ => false,
            },
        )
    }

    async fn renew_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        Ok(
            match st.sandbox_slots.get_mut(&(tenant, deployment, environment)) {
                Some(slot) if slot.token == Some(token) && slot.lease_live(now) => {
                    slot.lease_until = Some(now + lease);
                    true
                }
                _ => false,
            },
        )
    }

    async fn abandon_sandbox_start(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        token: Uuid,
    ) -> Result<()> {
        let mut st = self.st();
        if let Some(slot) = st.sandbox_slots.get_mut(&(tenant, deployment, environment))
            && slot.token == Some(token)
        {
            slot.lease_until = None;
        }
        Ok(())
    }

    async fn put_sandbox_instance(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        secrets_rev: Option<i64>,
    ) -> Result<()> {
        let mut st = self.st();
        if !st.deployments.contains_key(&(tenant, deployment)) {
            return Err(Error::not_found("deployment"));
        }
        let slot = st
            .sandbox_slots
            .entry((tenant, deployment, environment))
            .or_default();
        *slot = MemSlot {
            instance: Some(instance),
            secrets_rev,
            retired: std::mem::take(&mut slot.retired),
            active_until: slot.active_until,
            activity: slot.activity,
            ..MemSlot::default()
        };
        Ok(())
    }

    async fn clear_sandbox_instance(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
    ) -> Result<bool> {
        let mut st = self.st();
        Ok(
            match st.sandbox_slots.get_mut(&(tenant, deployment, environment)) {
                Some(slot) if slot.instance == Some(instance) => {
                    *slot = MemSlot {
                        retired: std::mem::take(&mut slot.retired),
                        activity: slot.activity + 1,
                        ..MemSlot::default()
                    };
                    true
                }
                _ => false,
            },
        )
    }

    async fn retired_sandbox_slots(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<RetiredSandboxSlot>> {
        #[cfg(test)]
        if self
            .faults
            .sandbox_reads
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal("the store failed (test)".into()));
        }
        // The slots in order, each with whether its deployment serves; then the trash of those that
        // do, without the lock.
        let mut all: Vec<(RetiredSandboxSlot, bool)> = self.st().retired_candidates(after, now);
        all.sort_by_key(|(s, _)| s.key());
        let mut out = Vec::new();
        for (slot, active) in all {
            if out.len() >= limit as usize {
                break;
            }
            if !active
                || self
                    .standing(slot.tenant_id, slot.app_node_id)
                    .await?
                    .trashed
            {
                out.push(slot);
            }
        }
        Ok(out)
    }

    async fn standing(&self, tenant: TenantId, app: NodeId) -> Result<AppStanding> {
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            self.faults.reads.fetch_add(1, SeqCst);
            if self.faults.sandbox_reads.load(SeqCst) {
                return Err(Error::Internal("the store failed (test)".into()));
            }
            let one = self.faults.in_trash.lock().unwrap().contains(&app);
            if one || self.faults.trashed.load(SeqCst) {
                return Ok(AppStanding {
                    trashed: true,
                    state: None,
                });
            }
        }
        let Some((nodes, typed)) = self.tree.get() else {
            return Ok(AppStanding {
                trashed: false,
                state: None,
            });
        };
        let ctx = crate::apps::bindings::app_ctx(tenant, app);
        let trashed = match nodes.is_trashed(&ctx, app).await {
            Ok(t) => t,
            Err(e) if crate::nodes::rules::is_not_found(&e) => true,
            Err(e) => return Err(e),
        };
        let state = typed.get(tenant, app).await?.map(|t| (t.state, t.reason));
        Ok(AppStanding { trashed, state })
    }

    async fn app_sandboxes(&self, tenant: TenantId, app: NodeId) -> Result<Vec<AppSandbox>> {
        let st = self.st();
        let now = std::time::Instant::now();
        let live = st
            .apps
            .get(&(tenant, app))
            .and_then(|a| a.live_deployment_id);
        let mut out = Vec::new();
        for d in st.deployments.values() {
            if d.tenant_id != tenant || d.app_node_id != app {
                continue;
            }
            let slot = [Environment::Live, Environment::Preview]
                .into_iter()
                .find_map(|e| st.sandbox_slots.get(&(tenant, d.id, e)).map(|s| (e, s)));
            let (instance, pending) = slot.map_or((None, None), |(_, s)| (s.instance, s.pending));
            let open = crate::apps::sandboxes::is_sandbox(d.manifest.as_ref())
                && (live == Some(d.id)
                    || (d.environment == Environment::Preview
                        && matches!(
                            d.state,
                            DeploymentState::Pending
                                | DeploymentState::Running
                                | DeploymentState::Ready
                        )));
            if instance.is_some() || pending.is_some() || open {
                out.push(AppSandbox {
                    deployment_id: d.id,
                    environment: slot.map_or(d.environment, |(e, _)| e),
                    instance,
                    pending,
                    lease_live: pending.is_some() && slot.is_some_and(|(_, s)| s.lease_live(now)),
                    release_start: false,
                });
            }
        }
        let clock = crate::now();
        for ((t, dep), (a, until)) in &st.release_starts {
            if *t == tenant && *a == app && !st.deployments.contains_key(&(*t, *dep)) {
                out.push(AppSandbox {
                    deployment_id: *dep,
                    environment: Environment::Live,
                    instance: None,
                    pending: None,
                    lease_live: *until + crate::apps::sandboxes::SLOT_LEASE > clock,
                    release_start: true,
                });
            }
        }
        out.sort_by_key(|s| s.deployment_id);
        Ok(out)
    }

    fn set_tree(
        &self,
        nodes: Arc<dyn crate::nodes::NodeStore>,
        typed: Arc<dyn crate::providers::store::TypedNodeStore>,
    ) {
        let _ = self.tree.set((nodes, typed));
    }

    async fn admit_sandbox_restart(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        ended: Uuid,
        crash: bool,
        policy: RestartPolicy,
    ) -> Result<bool> {
        let now = std::time::Instant::now();
        let key = (tenant, deployment, environment);
        let mut st = self.st();
        if st.sandbox_slots.get(&key).and_then(|s| s.instance) != Some(ended) {
            return Ok(true);
        }
        let last = st.sandbox_restarts.get(&key).copied();
        if last.is_some_and(|l| l.instance == ended) {
            return Ok(true);
        }
        let since = last.map(|l| (l.count, now.duration_since(l.at)));
        let Some(count) = policy.step(since, crash) else {
            return Ok(false);
        };
        let crashed = if crash {
            Some((ended, OffsetDateTime::now_utc()))
        } else {
            last.and_then(|l| l.crashed)
        };
        st.sandbox_restarts.insert(
            key,
            MemRestart {
                count,
                at: now,
                instance: ended,
                crashed,
            },
        );
        Ok(true)
    }

    async fn last_sandbox_crash(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
    ) -> Result<Option<(Uuid, OffsetDateTime)>> {
        Ok(self
            .st()
            .sandbox_restarts
            .get(&(tenant, deployment, environment))
            .and_then(|r| r.crashed))
    }

    async fn admit_sandbox(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<Admission> {
        let kept = self.kept(tenant).await?;
        let now = std::time::Instant::now();
        let mut st = self.st();
        if !st.deployments.contains_key(&(tenant, deployment)) {
            return Err(Error::not_found("deployment"));
        }
        let (limit, others, own) =
            st.sandbox_count((tenant, deployment, environment), default_limit, now, &kept);
        // A slot that counts already takes no new place (also over a lowered limit).
        if !own && others >= limit as usize {
            return Ok(Admission::Full { limit });
        }
        let slot = st
            .sandbox_slots
            .entry((tenant, deployment, environment))
            .or_default();
        let until = now + active_for;
        slot.active_until = Some(slot.active_until.map_or(until, |t| t.max(until)));
        slot.activity += 1;
        Ok(Admission::Admitted)
    }

    async fn mark_sandbox_active(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        default_limit: u32,
        active_for: std::time::Duration,
    ) -> Result<Option<Admission>> {
        let kept = self.kept(tenant).await?;
        let now = std::time::Instant::now();
        let key = (tenant, deployment, environment);
        let mut st = self.st();
        let (limit, others, own) = st.sandbox_count(key, default_limit, now, &kept);
        let Some(slot) = st
            .sandbox_slots
            .get_mut(&key)
            .filter(|s| s.instance == Some(instance))
        else {
            return Ok(None);
        };
        if !own && others >= limit as usize {
            return Ok(Some(Admission::Full { limit }));
        }
        let until = now + active_for;
        slot.active_until = Some(slot.active_until.map_or(until, |t| t.max(until)));
        slot.activity += 1;
        Ok(Some(Admission::Admitted))
    }

    async fn mark_sandbox_idle(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        environment: Environment,
        instance: Uuid,
        seen: i64,
    ) -> Result<()> {
        if let Some(slot) = self
            .st()
            .sandbox_slots
            .get_mut(&(tenant, deployment, environment))
            && slot.instance == Some(instance)
            && slot.active_until.is_some()
            && slot.activity == seen
        {
            slot.active_until = None;
            slot.activity += 1;
        }
        Ok(())
    }

    async fn claim_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
        lease: std::time::Duration,
        default_limit: u32,
    ) -> Result<Admission> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        if !st.deployments.contains_key(&(tenant, deployment)) {
            return Err(Error::not_found("deployment"));
        }
        let limit = st
            .limits
            .get(&tenant)
            .and_then(|l| l.1)
            .unwrap_or(default_limit);
        // The deployment's own slot of another token, while its lease runs, is not free.
        if let Some((held, until)) = st.build_slots.get(&(tenant, deployment))
            && *held != token
            && *until > now
        {
            return Ok(Admission::Full { limit });
        }
        let others = st
            .build_slots
            .iter()
            .filter(|((t, d), (_, until))| *t == tenant && *d != deployment && *until > now)
            .count();
        if others >= limit as usize {
            return Ok(Admission::Full { limit });
        }
        st.build_slots
            .insert((tenant, deployment), (token, now + lease));
        Ok(Admission::Admitted)
    }

    async fn renew_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        Ok(match st.build_slots.get_mut(&(tenant, deployment)) {
            Some((held, until)) if *held == token && *until > now => {
                *until = now + lease;
                true
            }
            _ => false,
        })
    }

    async fn release_build_slot(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        token: Uuid,
    ) -> Result<()> {
        let mut st = self.st();
        if st
            .build_slots
            .get(&(tenant, deployment))
            .is_some_and(|(held, _)| *held == token)
        {
            st.build_slots.remove(&(tenant, deployment));
        }
        Ok(())
    }

    async fn finish_preview(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        check: Option<&Value>,
    ) -> Result<DeploymentState> {
        let mut st = self.st();
        let tenant = ctx.tenant;
        let Some(me) = st.deployments.get(&(tenant, id)).cloned() else {
            return Err(Error::not_found("deployment"));
        };
        if me.environment != Environment::Preview || !me.state.is_moving() {
            return Err(Error::not_found("deployment"));
        }
        let mut state = DeploymentState::Ready;
        if let Some(draft) = &me.draft {
            let same: Vec<Uuid> = st
                .deployments
                .values()
                .filter(|x| {
                    x.tenant_id == tenant
                        && x.app_node_id == me.app_node_id
                        && x.environment == Environment::Preview
                        && x.state == DeploymentState::Ready
                        && x.draft.as_deref() == Some(draft.as_str())
                        && x.id != id
                })
                .map(|x| x.id)
                .collect();
            for other in same {
                let o = st
                    .deployments
                    .get_mut(&(tenant, other))
                    .expect("listed above");
                if (o.created_at, o.id) < (me.created_at, me.id) {
                    o.state = DeploymentState::Superseded;
                } else {
                    state = DeploymentState::Superseded;
                }
            }
        }
        let row = st.deployments.get_mut(&(tenant, id)).expect("read above");
        row.state = state;
        row.stages = stages.clone();
        row.check_result = check.cloned();
        let node = row.app_node_id;
        if state == DeploymentState::Ready {
            self.journal(
                ctx,
                node,
                vec![(EventType::AppDeployed, preview_deployed_data(id))],
                crate::now(),
            )?;
        }
        Ok(state)
    }

    async fn fail_deployment(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        check: Option<&Value>,
        stage: &str,
        reason: &str,
    ) -> Result<()> {
        let mut st = self.st();
        let row = st
            .deployments
            .get_mut(&(ctx.tenant, id))
            .filter(|d| d.state.is_moving())
            .ok_or_else(|| Error::not_found("deployment"))?;
        row.state = DeploymentState::Failed;
        row.stages = stages.clone();
        row.check_result = check.cloned();
        let (node, env) = (row.app_node_id, row.environment);
        self.journal(
            ctx,
            node,
            vec![(
                EventType::AppDeploymentFailed,
                deployment_failed_data(id, env, stage, reason),
            )],
            crate::now(),
        )?;
        Ok(())
    }

    async fn release_with_locks(
        &self,
        ctx: &Context,
        d: NewDeployment,
        r: Release,
        fence: Option<RunFence>,
        mut locks: crate::databases::migrations::RollbackLocks,
    ) -> Result<Released> {
        for guard in &mut locks.guards {
            if !guard.held().await {
                return Err(crate::databases::migrations::lock_busy());
            }
        }
        #[cfg(test)]
        Faults::hit(&self.faults.releases)?;
        if !d.is_release() {
            return Err(Error::Internal(
                "release() of a deployment that is not live".into(),
            ));
        }
        let tenant = ctx.tenant;
        // The limit of always-on apps (card LR-5b), counted before the store's lock.
        let mut counted = None;
        let mut admitted = Ok(());
        let mut waits = false;
        if crate::apps::keeper::asks_always_on(d.manifest.as_ref()) {
            counted = Some(self.always_on_releases.lock().await);
            let on = self.always_on_places(tenant).await?;
            if let Some(places) = &on {
                admitted = places.admit_release(d.app_node_id, r.kind);
            }
            // Also with the setting off, as in Postgres. This store knows no plan then.
            let places = match on {
                Some(places) => places,
                None => self.places(tenant, true).await?,
            };
            waits = places.waits_behind(d.app_node_id);
        }
        let _counted = counted;
        let mut st = self.st();
        st.holds(tenant, fence)?;
        let app_row = st
            .apps
            .get(&(tenant, d.app_node_id))
            .ok_or_else(|| Error::not_found("app"))?;
        let live = app_row.live_deployment_id;
        if live != r.expected_live {
            return Err(live_changed());
        }
        // The setting is read again under the store's lock (card W-3c, Kimi finding 1).
        if r.rollback.is_some_and(|rb| rb.reason.is_automatic())
            && !app_row.settings.auto_rollback.enabled
        {
            return Err(auto_rollback_disabled());
        }
        // An automatic rollback goes through only while the watch of the live deployment still
        // watches and the deciding tick still holds its claim (Kimi round 5).
        if let Some(rb) = r.rollback.filter(|rb| rb.reason.is_automatic()) {
            let held = live
                .and_then(|l| st.rollback_watches.get(&(tenant, l)))
                .is_some_and(|w| {
                    w.state == RollbackWatchState::Watching && w.claim_token == rb.claim
                });
            if !held {
                return Err(auto_rollback_claim_lost());
            }
        }
        admitted?;
        let previous = live.map(|p| {
            let v = st.deployments.get(&(tenant, p)).and_then(|x| x.version_id);
            (p, v)
        });
        let now = crate::now();
        let (version, _) = release_version(ctx, &d, r.restored_from, now);
        let mut row = insert_row(&mut st, ctx, &d, Some(version.id), now)?;
        // The approval an agent's publish used (card W-3b).
        row.approval_id = r.approval_id;
        let entries = release_entries(&d, &version, previous, &r);
        // The journal first: a failed append leaves nothing behind (as the Postgres rollback).
        let change = self.journal(ctx, d.app_node_id, entries, now)?;
        let auto_rb = r.rollback.filter(|rb| rb.reason.is_automatic());
        let replaced_state = if auto_rb.is_some() {
            DeploymentState::RolledBack
        } else {
            DeploymentState::Superseded
        };
        switch_live(&mut st, tenant, &row, replaced_state, now);
        // Update post-publish rollback watches atomically with the live switch (card W-3c).
        for ((t, _), w) in st.rollback_watches.iter_mut() {
            if *t == tenant
                && w.app_node_id == d.app_node_id
                && w.state == RollbackWatchState::Watching
            {
                if let Some(rb) = auto_rb
                    && Some(w.deployment_id) == live
                {
                    w.state = RollbackWatchState::RolledBack;
                    w.resolved_at = Some(now);
                    w.reason = Some(rb.reason.as_str().to_owned());
                    w.rolled_back_to_id = Some(row.id);
                } else {
                    w.state = RollbackWatchState::Superseded;
                    w.resolved_at = Some(now);
                }
            }
        }
        if r.kind == ReleaseKind::Publish
            && let Some(prev_id) = live
        {
            st.rollback_watches.insert(
                (tenant, row.id),
                RollbackWatch {
                    tenant_id: tenant,
                    app_node_id: d.app_node_id,
                    deployment_id: row.id,
                    previous_deployment_id: prev_id,
                    published_at: now,
                    watch_until: now + ROLLBACK_WATCH_WINDOW,
                    migrations_applied: i32::try_from(r.migrations_applied).unwrap_or(i32::MAX),
                    state: RollbackWatchState::Watching,
                    crash_count: 0,
                    unhealthy_count: 0,
                    last_crashed_instance: None,
                    resolved_at: None,
                    reason: None,
                    issue_node_id: None,
                    rolled_back_to_id: None,
                    attempts: 0,
                    next_attempt_at: None,
                    checked_at: None,
                    claimed_until: None,
                    claim_token: None,
                    issue_plan: None,
                    issue_attempts: 0,
                    issue_retry_at: None,
                    suggested_at: None,
                    signal: None,
                    suggestion_issue_id: None,
                    check_starts: 0,
                    check_failures: 0,
                    check_result: None,
                    check_at: None,
                },
            );
        }
        if waits {
            let since = live.and_then(|l| st.always_on_waits.get(&(tenant, l)).copied());
            st.always_on_waits
                .insert((tenant, row.id), since.unwrap_or(now));
        }
        st.versions
            .entry((tenant, d.app_node_id))
            .or_default()
            .push((version.clone(), row.id));
        st.deployments.insert((tenant, row.id), row.clone());
        Ok(Released {
            deployment: row,
            version,
            change,
        })
    }

    async fn lock_live_switch(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _wait: std::time::Duration,
    ) -> Result<LiveSwitchLock> {
        #[cfg(test)]
        if self
            .faults
            .switch_taken
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(crate::apps::deployments::live_switch_busy());
        }
        // One process: the service's own lock serializes the switches.
        Ok(LiveSwitchLock::unheld())
    }

    async fn insert_approval(&self, ctx: &Context, a: NewApproval) -> Result<ApprovalRow> {
        insert_approval_in(&mut self.st(), ctx, a)
    }

    async fn request_app_approval(
        &self,
        ctx: &Context,
        a: NewApproval,
        max_pending: usize,
        at: OffsetDateTime,
    ) -> Result<(ApprovalRow, bool)> {
        let tenant = ctx.tenant;
        // One lock over the check and the insert: two requests at once make one row.
        let mut st = self.st();
        refuse_reclaimed(&st, tenant, a.deployment_id)?;
        {
            let pending = |r: &&ApprovalRow| {
                r.tenant_id == tenant
                    && r.app_node_id == a.app_node_id
                    && r.status == "pending"
                    && r.expires_at > at
            };
            if let Some(same) = st
                .approvals
                .values()
                .filter(pending)
                .filter(|r| {
                    r.deployment_id == a.deployment_id
                        && r.requested_by == ctx.actor
                        && r.bound_archive_hash == a.bound_archive_hash
                        && r.bound_manifest_hash == a.bound_manifest_hash
                        && r.bound_bindings == a.bound_bindings
                        && super::super::approvals::same_changes(&r.changes, &a.changes)
                })
                .max_by_key(|r| r.id)
            {
                return Ok((same.clone(), false));
            }
            if st.approvals.values().filter(pending).count() >= max_pending {
                return Err(super::super::approvals::too_many_pending());
            }
        }
        let row = insert_approval_in(&mut st, ctx, a)?;
        let kept = crate::now() + (row.expires_at - at);
        st.approvals_kept.insert((tenant, row.id), kept);
        Ok((row, true))
    }

    async fn get_approval(
        &self,
        tenant: TenantId,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<ApprovalRow>> {
        Ok(self
            .st()
            .approvals
            .get(&(tenant, id))
            .filter(|a| a.app_node_id == app)
            .cloned())
    }

    async fn list_approvals(
        &self,
        tenant: TenantId,
        app: NodeId,
        q: ApprovalQuery,
        page: PageRequest,
        at: OffsetDateTime,
    ) -> Result<Page<ApprovalRow>> {
        let after = super::super::approvals::parse_cursor(&page)?;
        let limit = page.limit() as usize;
        let mut items: Vec<ApprovalRow> = self
            .st()
            .approvals
            .values()
            .filter(|a| a.tenant_id == tenant && a.app_node_id == app)
            .filter(|a| {
                q.requested_by
                    .is_none_or(|g| a.requested_by.is_agent() && a.requested_by.actor.id == g)
            })
            .filter(|a| {
                q.status
                    .is_none_or(|s| super::super::approvals::status_at(a, at) == s)
            })
            .filter(|a| after.is_none_or(|c| a.id < c))
            .cloned()
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.id));
        Ok(super::super::approvals::page_of(items, limit))
    }

    async fn decide_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        d: ApprovalDecision,
        at: OffsetDateTime,
    ) -> Result<crate::journal::Written<ApprovalRow>> {
        let user = ctx
            .actor
            .effective_user()
            .ok_or_else(Error::user_required)?;
        let mut st = self.st();
        let a = st
            .approvals
            .get(&(ctx.tenant, id))
            .filter(|a| a.app_node_id == app)
            .cloned()
            .ok_or_else(super::super::approvals::approval_not_found)?;
        if super::super::approvals::status_at(&a, at) != "pending" {
            return Err(super::super::approvals::not_pending());
        }
        if d.approve {
            refuse_reclaimed(&st, ctx.tenant, a.deployment_id)?;
        }
        let decided = super::super::approvals::decided(a, user, &d, at);
        // The journal first: a failed append leaves the row as it was (as the Postgres
        // rollback).
        let change = self.journal(
            ctx,
            app,
            vec![(EventType::AppApprovalDecided, d.event.clone())],
            at,
        )?;
        st.approvals.insert((ctx.tenant, id), decided.clone());
        let kept = crate::now() + (decided.expires_at - at);
        st.approvals_kept.insert((ctx.tenant, id), kept);
        Ok(crate::journal::Written {
            value: decided,
            change,
        })
    }

    async fn take_approval(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
        deployment: Uuid,
        at: OffsetDateTime,
    ) -> Result<Option<ApprovalRow>> {
        let mut st = self.st();
        let Some(a) = st.approvals.get_mut(&(ctx.tenant, id)) else {
            return Ok(None);
        };
        let usable = a.app_node_id == app
            && a.deployment_id == deployment
            && a.status == "approved"
            && a.used_at.is_none()
            && a.expires_at > at
            && a.requested_by == ctx.actor;
        if !usable {
            return Ok(None);
        }
        a.status = "used".into();
        a.used_at = Some(at);
        Ok(Some(a.clone()))
    }

    async fn list_versions(
        &self,
        tenant: TenantId,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        let after = page
            .cursor
            .as_ref()
            .map(crate::blobs::logic::decode_version_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut all: Vec<Version> = self
            .st()
            .versions
            .get(&(tenant, node))
            .map(|vs| {
                vs.iter()
                    .map(|(v, _)| v)
                    .filter(|v| filter.matches(v))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        all.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        let mut items: Vec<Version> = all
            .into_iter()
            .filter(|v| after.is_none_or(|(at, id)| (v.created_at, v.id) < (at, id)))
            .take(limit + 1)
            .collect();
        Ok(version_page(&mut items, limit))
    }

    async fn release_of(
        &self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Option<(Version, Uuid)>> {
        Ok(self.st().versions.get(&(tenant, node)).and_then(|vs| {
            vs.iter()
                .find(|(v, _)| v.id == version)
                .map(|(v, d)| (v.clone(), *d))
        }))
    }

    async fn expire_previews(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<ExpiredPreview>> {
        let mut st = self.st();
        let mut out = Vec::new();
        for d in st.deployments.values_mut() {
            if out.len() >= limit as usize {
                break;
            }
            if d.environment == Environment::Preview
                && d.state == DeploymentState::Ready
                && d.expires_at.is_some_and(|t| t <= now)
            {
                d.state = DeploymentState::Expired;
                out.push(ExpiredPreview {
                    tenant_id: d.tenant_id,
                    app_node_id: d.app_node_id,
                    id: d.id,
                });
            }
        }
        drop(st);
        if let Some(j) = &self.journal {
            let mut apps = std::collections::BTreeSet::new();
            for e in &out {
                apps.insert((e.tenant_id, e.app_node_id));
            }
            for (tenant, app) in apps {
                j.record_invalidation(crate::gateway_invalidations::NewInvalidation::app_changed(
                    tenant, app,
                ));
            }
        }
        Ok(out)
    }

    async fn renew_preview_run(
        &self,
        tenant: TenantId,
        id: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        #[cfg(test)]
        if self
            .faults
            .renewals
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal("the store failed (test)".into()));
        }
        let mut st = self.st();
        let runs = st
            .deployments
            .get(&(tenant, id))
            .is_some_and(|d| d.environment == Environment::Preview && d.state.is_moving());
        if runs {
            st.run_leases.insert((tenant, id), crate::now() + lease);
        }
        Ok(runs)
    }

    async fn stale_previews(
        &self,
        unleased: Option<std::time::Duration>,
        limit: u32,
    ) -> Result<Vec<StalePreview>> {
        let st = self.st();
        let now = crate::now();
        Ok(st
            .deployments
            .values()
            .filter(|d| st.preview_is_stale(d, now, unleased))
            .take(limit as usize)
            .map(|d| StalePreview {
                tenant_id: d.tenant_id,
                app_node_id: d.app_node_id,
                id: d.id,
                stages: d.stages.clone(),
            })
            .collect())
    }

    async fn interrupt_preview(
        &self,
        ctx: &Context,
        id: Uuid,
        stages: &Value,
        stage: &str,
        unleased: Option<std::time::Duration>,
    ) -> Result<bool> {
        let mut st = self.st();
        let now = crate::now();
        let key = (ctx.tenant, id);
        let stale = st
            .deployments
            .get(&key)
            .is_some_and(|d| st.preview_is_stale(d, now, unleased));
        if !stale {
            return Ok(false);
        }
        st.run_leases.remove(&key);
        let row = st.deployments.get_mut(&key).expect("read above");
        row.state = DeploymentState::Failed;
        row.stages = stages.clone();
        let (node, env) = (row.app_node_id, row.environment);
        self.journal(
            ctx,
            node,
            vec![(
                EventType::AppDeploymentFailed,
                deployment_failed_data(id, env, stage, super::INTERRUPTED),
            )],
            now,
        )?;
        Ok(true)
    }

    async fn count_unleased_previews(&self, unleased: std::time::Duration) -> Result<u64> {
        let st = self.st();
        let before = crate::now() - unleased;
        Ok(st
            .deployments
            .values()
            .filter(|d| {
                d.environment == Environment::Preview
                    && d.state.is_moving()
                    && !st.run_leases.contains_key(&(d.tenant_id, d.id))
                    && d.created_at < before
            })
            .count() as u64)
    }

    async fn begin_release_run(&self, ctx: &Context, run: NewReleaseRun) -> Result<()> {
        let mut st = self.st();
        for r in st.release_runs.values_mut() {
            if (r.tenant_id, r.app_node_id) == (ctx.tenant, run.app_node_id) {
                r.owner = Uuid::now_v7();
            }
        }
        let owner = run.deployment_id;
        st.insert_release_run(ctx, run, owner)
    }

    async fn request_release_repair(&self, ctx: &Context, run: NewReleaseRun) -> Result<()> {
        #[cfg(test)]
        Faults::hit(&self.faults.repairs)?;
        let mut st = self.st();
        if let Some(r) = st.release_runs.get_mut(&(ctx.tenant, run.deployment_id)) {
            r.owner = Uuid::now_v7();
            return Ok(());
        }
        st.insert_release_run(ctx, run, Uuid::now_v7())
    }

    async fn disown_release_runs(
        &self,
        tenant: TenantId,
        app: NodeId,
        trash_seq: i64,
    ) -> Result<()> {
        for r in self.st().release_runs.values_mut() {
            if (r.tenant_id, r.app_node_id) == (tenant, app) && r.trash_seq < trash_seq {
                r.owner = Uuid::now_v7();
            }
        }
        Ok(())
    }

    async fn hold_release_run(
        &self,
        tenant: TenantId,
        run: RunFence,
    ) -> Result<Option<LiveSwitchLock>> {
        let held = self.st().holds(tenant, Some(run)).is_ok();
        Ok(held.then(LiveSwitchLock::unheld))
    }

    async fn end_release_run(
        &self,
        tenant: TenantId,
        app: NodeId,
        run: Option<RunFence>,
    ) -> Result<bool> {
        let mut st = self.st();
        let before = st.release_runs.len();
        st.release_runs.retain(|(t, _), r| {
            !(*t == tenant && r.app_node_id == app && run.is_none_or(|x| x == r.fence()))
        });
        Ok(st.release_runs.len() < before)
    }

    async fn take_release_run(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<ReleaseRun>> {
        let mut st = self.st();
        let Some(r) = st.release_runs.get_mut(&(tenant, deployment)) else {
            return Ok(None);
        };
        r.owner = Uuid::now_v7();
        let r = r.clone();
        st.runs_taken_at.insert((tenant, deployment), crate::now());
        Ok(Some(r))
    }

    async fn release_run(&self, tenant: TenantId, deployment: Uuid) -> Result<Option<ReleaseRun>> {
        Ok(self.st().release_runs.get(&(tenant, deployment)).cloned())
    }

    async fn release_runs(&self, limit: u32) -> Result<Vec<ReleaseRun>> {
        let st = self.st();
        let mut out: Vec<ReleaseRun> = st.release_runs.values().cloned().collect();
        out.sort_by_key(|r| {
            let taken = st.runs_taken_at.get(&(r.tenant_id, r.deployment_id));
            (*taken.unwrap_or(&r.started_at), r.deployment_id)
        });
        out.truncate(limit as usize);
        Ok(out)
    }

    async fn static_deployments(&self, tenant: TenantId) -> Result<Vec<StaticDeployment>> {
        let rows: Vec<StaticDeployment> = {
            let st = self.st();
            let retained = retained_releases(&st, tenant, None);
            st.deployments
                .values()
                .filter(|d| d.tenant_id == tenant)
                .map(|d| {
                    let server = d.image_digest.is_some()
                        || d.manifest
                            .as_ref()
                            .is_some_and(|m| m["runtime"] == "node22");
                    StaticDeployment::of(
                        (d.id, d.app_node_id, d.environment, d.state, d.created_at),
                        d.version_id.is_some(),
                        server,
                        retained.contains(&d.id),
                        d.artifacts_reclaimed_at.is_some(),
                    )
                })
                .collect()
        };
        self.read_rows(rows.len()).await;
        Ok(rows)
    }

    async fn image_deployments(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        clock: ImageClock,
    ) -> Result<Vec<ImageDeployment>> {
        let now = std::time::Instant::now();
        let wall = crate::now();
        let rows: Vec<ImageDeployment> = {
            let st = self.st();
            let retained = retained_releases(&st, tenant, app);
            st.deployments
                .values()
                .filter(|d| d.tenant_id == tenant && app.is_none_or(|a| d.app_node_id == a))
                .filter(|d| {
                    d.image_digest.is_some()
                        || d.manifest
                            .as_ref()
                            .is_some_and(crate::apps::deployments::node22::is_server)
                })
                .map(|d| {
                    let running_slot = st
                        .sandbox_slots
                        .iter()
                        .any(|((t, id, _), slot)| *t == tenant && *id == d.id && slot.running(now));
                    let healing_now = st.image_heals.values().any(|(h, until)| {
                        h.tenant_id == tenant
                            && h.deployment_id == d.id
                            && h.state == HealState::Running
                            && *until > wall
                    });
                    let release = d.environment == Environment::Live && d.version_id.is_some();
                    let starts =
                        matches!(d.state, DeploymentState::Pending | DeploymentState::Running);
                    let reclaimed = d.artifacts_reclaimed_at.is_some();
                    let old_release = release
                        && !starts
                        && d.state != DeploymentState::Live
                        && (reclaimed || !retained.contains(&d.id))
                        && !running_slot
                        && !healing_now;
                    let keep = !old_release
                        && (release || starts || d.state == DeploymentState::Ready || running_slot);
                    let unkept = st.images_unkept.get(&(tenant, d.id)).copied();
                    ImageDeployment {
                        id: d.id,
                        app_node_id: d.app_node_id,
                        image_digest: d.image_digest.clone(),
                        keep,
                        swept: st.images_swept.contains(&(tenant, d.id)),
                        unkept: unkept.is_some(),
                        ripe: unkept.is_some_and(|t| t < wall - clock.grace),
                        in_flight: matches!(
                            d.state,
                            DeploymentState::Pending | DeploymentState::Running
                        ) && d.created_at > wall - clock.drain,
                        release,
                        live: d.state == DeploymentState::Live,
                        old_release,
                        reclaimed,
                        delete_failed: st.images_delete_failed.contains_key(&(tenant, d.id)),
                        created_at: d.created_at,
                    }
                })
                .filter(|d| d.keep || !d.swept)
                .collect()
        };
        self.read_rows(rows.len()).await;
        Ok(rows)
    }

    async fn mark_images_swept(&self, tenant: TenantId, ids: &[Uuid]) -> Result<()> {
        let mut st = self.st();
        for id in ids {
            if st.deployments.contains_key(&(tenant, *id)) {
                st.images_swept.insert((tenant, *id));
            }
        }
        Ok(())
    }

    async fn mark_images_unkept(&self, tenant: TenantId, ids: &[Uuid], unkept: bool) -> Result<()> {
        let now = crate::now();
        let mut st = self.st();
        for id in ids {
            if !st.deployments.contains_key(&(tenant, *id)) {
                continue;
            }
            if unkept {
                st.images_unkept.entry((tenant, *id)).or_insert(now);
            } else {
                st.images_unkept.remove(&(tenant, *id));
            }
        }
        Ok(())
    }

    async fn mark_versions_reclaimed(&self, tenant: TenantId, ids: &[Uuid]) -> Result<Vec<Uuid>> {
        let now = crate::now();
        let mut st = self.st();
        let mut kept = asked_contents(&st, tenant);
        let mut named = std::collections::HashSet::new();
        let mut releases = Vec::new();
        for (key, d) in &st.deployments {
            if key.0 != tenant || d.environment != Environment::Live || d.version_id.is_none() {
                continue;
            }
            let version = (d.app_node_id, content_of(&st, d));
            if d.state == DeploymentState::Live {
                kept.insert(version.clone());
            }
            if ids.contains(&key.1) {
                named.insert(version.clone());
            }
            releases.push((*key, version));
        }
        let mut marked = Vec::new();
        for (key, version) in releases {
            if named.contains(&version)
                && !kept.contains(&version)
                && let Some(d) = st.deployments.get_mut(&key)
                && d.artifacts_reclaimed_at.is_none()
            {
                d.artifacts_reclaimed_at = Some(now);
                marked.push(key.1);
            }
        }
        Ok(marked)
    }

    async fn mark_images_delete_failed(&self, tenant: TenantId, ids: &[Uuid]) -> Result<()> {
        let now = crate::now();
        let mut st = self.st();
        for id in ids {
            if st.deployments.contains_key(&(tenant, *id)) {
                st.images_delete_failed.insert((tenant, *id), now);
            }
        }
        Ok(())
    }

    async fn claim_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        if let Some(cur) = st.sweep_leases.get(&kind)
            && (cur.claimed_until > now || cur.next_run_at > now)
        {
            return Ok(false);
        }
        st.sweep_leases.insert(
            kind,
            MemSweepLease {
                holder,
                claimed_until: now + lease,
                next_run_at: now + lease,
            },
        );
        Ok(true)
    }

    async fn renew_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        let Some(cur) = st.sweep_leases.get_mut(&kind) else {
            return Ok(false);
        };
        if cur.holder != holder || cur.claimed_until <= now {
            return Ok(false);
        }
        let until = now + lease;
        cur.claimed_until = until;
        if cur.next_run_at < until {
            cur.next_run_at = until;
        }
        Ok(true)
    }

    async fn finish_sweep_lease(
        &self,
        kind: SweepKind,
        holder: Uuid,
        cooldown: std::time::Duration,
    ) -> Result<()> {
        let now = std::time::Instant::now();
        let mut st = self.st();
        if let Some(cur) = st.sweep_leases.get_mut(&kind)
            && cur.holder == holder
        {
            cur.claimed_until = now;
            cur.next_run_at = now + cooldown;
        }
        Ok(())
    }

    async fn purge_tombstone(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<OffsetDateTime>> {
        Ok(self.st().purge_tombstones.get(&(tenant, app)).copied())
    }

    async fn purged_apps(&self, tenant: TenantId) -> Result<Vec<NodeId>> {
        let st = self.st();
        let of = st.purge_tombstones.keys().filter(|(t, _)| *t == tenant);
        let mut apps: Vec<NodeId> = of.map(|(_, a)| *a).collect();
        apps.sort();
        Ok(apps)
    }

    async fn old_purge_tombstones(
        &self,
        age: std::time::Duration,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId)>> {
        let before = crate::now() - age;
        let mut old: Vec<_> = self
            .st()
            .purge_tombstones
            .iter()
            .filter(|(_, at)| **at < before)
            .map(|(k, at)| (*at, *k))
            .collect();
        old.sort();
        old.truncate(limit as usize);
        Ok(old.into_iter().map(|(_, k)| k).collect())
    }

    async fn clear_purge_tombstone(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.st().purge_tombstones.remove(&(tenant, app));
        Ok(())
    }

    async fn app_deployment_ids_after(
        &self,
        tenant: TenantId,
        app: NodeId,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>> {
        let mut ids: Vec<Uuid> = self
            .st()
            .deployments
            .values()
            .filter(|d| d.tenant_id == tenant && d.app_node_id == app)
            .map(|d| d.id)
            .filter(|id| after.is_none_or(|a| *id > a))
            .collect();
        ids.sort_unstable();
        ids.truncate(limit as usize);
        self.read_rows(ids.len()).await;
        Ok(ids)
    }

    async fn static_purge_cursor(&self, tenant: TenantId, app: NodeId) -> Result<Option<Uuid>> {
        Ok(self.st().purge_cursors.get(&(tenant, app)).copied())
    }

    async fn set_static_purge_cursor(
        &self,
        tenant: TenantId,
        app: NodeId,
        after: Uuid,
    ) -> Result<()> {
        self.st().purge_cursors.insert((tenant, app), after);
        Ok(())
    }

    async fn storage_usage(&self, tenant: TenantId) -> Result<StorageUsage> {
        Ok(self.st().storage.get(&tenant).copied().unwrap_or_default())
    }

    async fn lock_static_sites(
        &self,
        _tenant: TenantId,
        _exclusive: bool,
        _wait: std::time::Duration,
    ) -> Result<LiveSwitchLock> {
        // One process: the service's own lock serializes the writers and the collection.
        Ok(LiveSwitchLock::unheld())
    }

    async fn grant_bindings_of_run(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        rows: Vec<NewBinding>,
        fence: Option<RunFence>,
    ) -> Result<Vec<BindingRow>> {
        use crate::authz::RelationshipUpdate;
        #[cfg(test)]
        Faults::hit(&self.faults.grants)?;
        let tenant = ctx.tenant;
        let now = crate::now();
        let made: Vec<BindingRow> = {
            let mut st = self.st();
            st.holds(tenant, fence)?;
            for r in &rows {
                if !st.deployments.contains_key(&(tenant, r.deployment_id)) {
                    return Err(Error::not_found("deployment"));
                }
            }
            let made: Vec<BindingRow> = rows
                .into_iter()
                .map(|r| BindingRow {
                    tenant_id: tenant,
                    id: r.id,
                    app_node_id: r.app_node_id,
                    deployment_id: r.deployment_id,
                    principal_id: r.principal_id,
                    name: r.name,
                    kind: r.kind,
                    target_node_id: r.target_node_id,
                    role: r.role,
                    api: r.api,
                    scopes: r.scopes,
                    on_behalf_of_user: r.on_behalf_of_user,
                    granted_by: ctx.actor,
                    created_at: now,
                    revoked_at: None,
                    revoke_reason: None,
                })
                .collect();
            for b in &made {
                st.bindings.insert((tenant, b.id), b.clone());
            }
            made
        };
        let mut touches = Vec::new();
        for b in &made {
            for t in super::super::bindings::principal_tuples(tenant, b.app_node_id, b.principal_id)
                .into_iter()
                .chain(super::super::bindings::binding_tuples(b))
            {
                let u = RelationshipUpdate::Touch(t);
                if !touches.contains(&u) {
                    touches.push(u);
                }
            }
        }
        let written = async {
            if !touches.is_empty() {
                authz.write(touches).await?;
            }
            for b in &made {
                self.journal(
                    ctx,
                    b.app_node_id,
                    vec![(EventType::AppBindingGranted, binding_granted_data(b))],
                    now,
                )?;
            }
            Ok::<_, Error>(())
        }
        .await;
        if let Err(e) = written {
            let mut st = self.st();
            for b in &made {
                st.bindings.remove(&(tenant, b.id));
            }
            return Err(e);
        }
        Ok(made)
    }

    async fn revoke_bindings_of_run(
        &self,
        ctx: &Context,
        authz: &dyn crate::authz::Authz,
        ids: &[Uuid],
        reason: RevokeReason,
        fence: Option<RunFence>,
    ) -> Result<Vec<BindingRow>> {
        use crate::authz::RelationshipUpdate;
        {
            let mut failing = self.failing_revokes.lock().expect("failing revokes");
            if let Some((r, n)) = failing.as_mut()
                && *r == reason
                && *n > 0
            {
                *n -= 1;
                return Err(Error::Internal("a revocation failed (test)".into()));
            }
        }
        let tenant = ctx.tenant;
        let now = crate::now();
        let (ended, deletes) = {
            let mut st = self.st();
            st.holds(tenant, fence)?;
            let mut ended = Vec::new();
            for id in ids {
                if let Some(b) = st.bindings.get_mut(&(tenant, *id))
                    && b.revoked_at.is_none()
                {
                    b.revoked_at = Some(now);
                    b.revoke_reason = Some(reason);
                    ended.push(b.clone());
                }
            }
            // A tuple goes only when no other active row of the principal implies it.
            let mut deletes = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for b in &ended {
                for t in super::super::bindings::binding_consumer_tuples(b) {
                    let kept = st.bindings.values().any(|o| {
                        o.tenant_id == tenant
                            && o.is_active()
                            && o.principal_id == b.principal_id
                            && super::super::bindings::binding_consumer_tuples(o).contains(&t)
                    });
                    if !kept && seen.insert(t.clone()) {
                        deletes.push(RelationshipUpdate::Delete(t));
                    }
                }
            }
            (ended, deletes)
        };
        for b in &ended {
            self.journal(
                ctx,
                b.app_node_id,
                vec![(
                    EventType::AppBindingRevoked,
                    binding_revoked_data(b, reason),
                )],
                now,
            )?;
        }
        if !deletes.is_empty() {
            authz.write(deletes).await?;
        }
        Ok(ended)
    }

    async fn list_bindings(&self, tenant: TenantId, q: &BindingQuery) -> Result<Vec<BindingRow>> {
        let st = self.st();
        Ok(st
            .bindings
            .values()
            .filter(|b| {
                b.tenant_id == tenant
                    && q.app.is_none_or(|a| b.app_node_id == a)
                    && q.principal.is_none_or(|p| b.principal_id == p)
                    && q.deployment.is_none_or(|d| b.deployment_id == d)
                    && q.target.is_none_or(|t| b.target_node_id == t)
                    && q.after.is_none_or(|a| b.id > a)
                    && (!q.active_only || b.is_active())
            })
            .take(q.limit as usize)
            .cloned()
            .collect())
    }

    async fn draft_branch_bindings(
        &self,
        tenant: TenantId,
        app: NodeId,
        name: &str,
        draft: &str,
        limit: u32,
    ) -> Result<Vec<BindingRow>> {
        let st = self.st();
        Ok(st
            .bindings
            .values()
            .filter(|b| {
                b.tenant_id == tenant
                    && b.app_node_id == app
                    && b.name == name
                    && b.kind == BindingKind::DatabaseBranch
                    && b.is_active()
                    && st
                        .deployments
                        .get(&(tenant, b.deployment_id))
                        .is_some_and(|d| d.draft.as_deref() == Some(draft))
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }

    async fn ended_preview_bindings(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<BindingRow>> {
        let st = self.st();
        Ok(st
            .bindings
            .values()
            .filter(|b| {
                b.tenant_id == tenant
                    && app.is_none_or(|a| b.app_node_id == a)
                    && b.is_active()
                    && b.principal_id != b.app_node_id.0
                    && !st
                        .deployments
                        .get(&(tenant, b.principal_id))
                        .is_some_and(|d| {
                            matches!(
                                d.state,
                                DeploymentState::Pending
                                    | DeploymentState::Running
                                    | DeploymentState::Ready
                            )
                        })
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }

    async fn binding_targets(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>> {
        let st = self.st();
        let set: std::collections::BTreeSet<NodeId> = st
            .bindings
            .values()
            .filter(|b| {
                b.tenant_id == tenant && b.is_active() && after.is_none_or(|a| b.target_node_id > a)
            })
            .map(|b| b.target_node_id)
            .collect();
        Ok(set.into_iter().take(limit as usize).collect())
    }

    async fn binding_tenants(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<TenantId>> {
        let st = self.st();
        let set: std::collections::BTreeSet<TenantId> = st
            .bindings
            .keys()
            .map(|(t, _)| *t)
            .filter(|t| after.is_none_or(|a| *t > a))
            .collect();
        Ok(set.into_iter().take(limit as usize).collect())
    }

    async fn delete_app_bindings(
        &self,
        tenant: TenantId,
        authz: &dyn crate::authz::Authz,
        app: NodeId,
        limit: u32,
    ) -> Result<usize> {
        use crate::authz::RelationshipUpdate;
        let gone: Vec<BindingRow> = {
            let st = self.st();
            st.bindings
                .values()
                .filter(|b| b.tenant_id == tenant && b.app_node_id == app)
                .take(limit as usize)
                .cloned()
                .collect()
        };
        let mut deletes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for b in &gone {
            let tuples = super::super::bindings::principal_tuples(tenant, app, b.principal_id)
                .into_iter()
                .chain(if b.is_active() {
                    super::super::bindings::binding_consumer_tuples(b)
                } else {
                    Vec::new()
                });
            for t in tuples {
                if seen.insert(t.clone()) {
                    deletes.push(RelationshipUpdate::Delete(t));
                }
            }
        }
        if !deletes.is_empty() {
            authz.write(deletes).await?;
        }
        let mut st = self.st();
        for b in &gone {
            st.bindings.remove(&(tenant, b.id));
        }
        Ok(gone.len())
    }

    async fn record_gateway_metrics(
        &self,
        tenant: TenantId,
        slots: &[GatewayMetricSlot],
        received_at: OffsetDateTime,
    ) -> Result<usize> {
        let mut st = self.st();
        let mut recorded = 0usize;
        for slot in slots {
            if slot.tenant_id != tenant || !slot.is_valid() {
                continue;
            }
            let live = st
                .apps
                .get(&(tenant, slot.app_node_id))
                .and_then(|a| a.live_deployment_id);
            if live != Some(slot.deployment_id) {
                continue;
            }
            // A slot of the watch window is frozen at its end.
            let frozen = st
                .rollback_watches
                .get(&(tenant, slot.deployment_id))
                .is_some_and(|w| slot.slot_at < w.watch_until && w.watch_until <= received_at);
            if frozen {
                continue;
            }
            let key = (
                tenant,
                slot.app_node_id,
                slot.deployment_id,
                slot.gateway_id,
                slot.slot_at,
            );
            let entry = st.gateway_metrics.entry(key).or_insert(*slot);
            entry.requests = entry.requests.max(slot.requests);
            entry.gateway_5xx = entry.gateway_5xx.max(slot.gateway_5xx);
            entry.upstream_5xx = entry.upstream_5xx.max(slot.upstream_5xx);
            entry.sources = entry.sources.max(slot.sources);
            entry.error_sources = entry.error_sources.max(slot.error_sources);
            entry.anonymous |= slot.anonymous;
            entry.anonymous_error |= slot.anonymous_error;
            entry.people = entry.people.max(slot.people);
            entry.error_people = entry.error_people.max(slot.error_people);
            recorded += 1;
        }
        Ok(recorded)
    }

    async fn gateway_metric_totals(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<GatewayMetricTotals> {
        let st = self.st();
        let mut out = GatewayMetricTotals::default();
        for ((t, a, d, _, slot_at), v) in &st.gateway_metrics {
            if *t != tenant || *a != app || *d != deployment || *slot_at < from || *slot_at >= to {
                continue;
            }
            let slot_errors = v.error_sources.saturating_add(u64::from(v.anonymous_error));
            let upstream_visitors = slot_errors
                .saturating_sub(v.gateway_5xx)
                .min(v.upstream_5xx);
            out.min_upstream_error_visitors =
                out.min_upstream_error_visitors.max(upstream_visitors);
            out.requests = out.requests.saturating_add(v.requests);
            out.gateway_5xx = out.gateway_5xx.saturating_add(v.gateway_5xx);
            out.upstream_5xx = out.upstream_5xx.saturating_add(v.upstream_5xx);
            out.sources = out.sources.max(v.sources);
            out.error_sources = out.error_sources.max(v.error_sources);
            out.anonymous |= v.anonymous;
            out.anonymous_error |= v.anonymous_error;
            out.people = out.people.max(v.people);
            out.error_people = out.error_people.max(v.error_people);
        }
        Ok(out)
    }

    async fn prune_gateway_metrics(&self, before: OffsetDateTime) -> Result<usize> {
        let mut st = self.st();
        let len = st.gateway_metrics.len();
        st.gateway_metrics.retain(|(_, _, _, _, s), _| *s >= before);
        Ok(len - st.gateway_metrics.len())
    }

    async fn list_active_rollback_watches(
        &self,
        now: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>> {
        let st = self.st();
        Ok(due_watches(&st, now, per_tenant, limit))
    }

    async fn claim_rollback_watches(
        &self,
        now: OffsetDateTime,
        until: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>> {
        let mut st = self.st();
        let mut due = due_watches(&st, now, per_tenant, limit);
        let token = Uuid::now_v7();
        for w in &mut due {
            w.claimed_until = Some(until);
            w.claim_token = Some(token);
            if let Some(row) = st.rollback_watches.get_mut(&(w.tenant_id, w.deployment_id)) {
                row.claimed_until = Some(until);
                row.claim_token = Some(token);
            }
        }
        Ok(due)
    }

    async fn claim_rollback_issue_retries(
        &self,
        after: OffsetDateTime,
        before: OffsetDateTime,
        now: OffsetDateTime,
        per_tenant: u32,
        limit: u32,
    ) -> Result<Vec<RollbackWatch>> {
        let mut st = self.st();
        let mut out: Vec<RollbackWatch> = st
            .rollback_watches
            .values()
            .filter(|w| {
                matches!(
                    w.state,
                    RollbackWatchState::RolledBack
                        | RollbackWatchState::MigrationBlocked
                        | RollbackWatchState::RollbackBlocked
                ) && w.issue_node_id.is_none()
                    && w.resolved_at.is_some_and(|at| after <= at && at < before)
                    && w.issue_retry_at.is_none_or(|at| at <= now)
            })
            .cloned()
            .collect();
        // Tenant by tenant (Kimi round 4, finding 2): each tenant's rows ranked by tries, then
        // age; then every tenant's first row before any tenant's second.
        out.sort_by_key(|w| (w.issue_attempts, w.resolved_at, w.deployment_id));
        let mut taken: HashMap<TenantId, u32> = HashMap::new();
        let mut ranked: Vec<(u32, RollbackWatch)> = out
            .into_iter()
            .filter_map(|w| {
                let n = taken.entry(w.tenant_id).or_default();
                *n += 1;
                (*n <= per_tenant).then_some((*n, w))
            })
            .collect();
        ranked.sort_by_key(|(rank, w)| (*rank, w.issue_attempts, w.resolved_at, w.deployment_id));
        let mut out: Vec<RollbackWatch> = ranked.into_iter().map(|(_, w)| w).collect();
        out.truncate(limit as usize);
        for w in &mut out {
            let delay = issue_retry_delay(w.issue_attempts);
            w.issue_attempts = w.issue_attempts.saturating_add(1);
            w.issue_retry_at = Some(now + delay);
            if let Some(row) = st.rollback_watches.get_mut(&(w.tenant_id, w.deployment_id)) {
                row.issue_attempts = w.issue_attempts;
                row.issue_retry_at = w.issue_retry_at;
            }
        }
        Ok(out)
    }

    async fn set_rollback_watch_plan(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        plan: &serde_json::Value,
    ) -> Result<()> {
        let mut st = self.st();
        if let Some(w) = st.rollback_watches.get_mut(&(tenant, deployment))
            && w.state == RollbackWatchState::Watching
            && w.claim_token == claim
        {
            w.issue_plan = Some(plan.clone());
        }
        Ok(())
    }

    async fn defer_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        next_attempt_at: OffsetDateTime,
    ) -> Result<()> {
        let mut st = self.st();
        if let Some(w) = st.rollback_watches.get_mut(&(tenant, deployment))
            && w.state == RollbackWatchState::Watching
            && w.claim_token == claim
        {
            w.attempts = w.attempts.saturating_add(1);
            w.next_attempt_at = Some(
                w.next_attempt_at
                    .map_or(next_attempt_at, |at| at.max(next_attempt_at)),
            );
            w.claimed_until = None;
            w.claim_token = None;
        }
        Ok(())
    }

    async fn touch_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        at: OffsetDateTime,
    ) -> Result<()> {
        let mut st = self.st();
        if let Some(w) = st.rollback_watches.get_mut(&(tenant, deployment))
            && w.state == RollbackWatchState::Watching
            && w.claim_token == claim
        {
            w.checked_at = Some(at);
            w.claimed_until = None;
            w.claim_token = None;
        }
        Ok(())
    }

    async fn count_start_check(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Uuid,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let mut st = self.st();
        match st.rollback_watches.get_mut(&(tenant, deployment)) {
            Some(w)
                if w.state == RollbackWatchState::Watching && w.claim_token == Some(claim) =>
            {
                w.check_starts = w.check_starts.saturating_add(1);
                w.check_at = Some(at);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn end_start_check(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Uuid,
        result: StartCheckResult,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let mut st = self.st();
        match st.rollback_watches.get_mut(&(tenant, deployment)) {
            Some(w)
                if w.state == RollbackWatchState::Watching && w.claim_token == Some(claim) =>
            {
                w.check_failures = match result {
                    StartCheckResult::Ok => 0,
                    StartCheckResult::Failed => w.check_failures.saturating_add(1),
                    StartCheckResult::Unknown => w.check_failures,
                };
                w.check_result = Some(result.as_str().to_owned());
                w.check_at = Some(at);
                w.checked_at = Some(at);
                w.claimed_until = None;
                w.claim_token = None;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn hand_over_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        from: Option<Uuid>,
        to: Option<Uuid>,
        until: OffsetDateTime,
    ) -> Result<bool> {
        let mut st = self.st();
        match st.rollback_watches.get_mut(&(tenant, deployment)) {
            Some(w)
                if w.state == RollbackWatchState::Watching
                    && from.is_some()
                    && w.claim_token == from =>
            {
                w.claim_token = to;
                w.claimed_until = Some(until);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn get_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
    ) -> Result<Option<RollbackWatch>> {
        Ok(self
            .st()
            .rollback_watches
            .get(&(tenant, deployment))
            .cloned())
    }

    async fn update_rollback_watch_signals(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        crash_count: i32,
        unhealthy_count: i32,
        last_crashed_instance: Option<Uuid>,
    ) -> Result<()> {
        let mut st = self.st();
        if let Some(w) = st.rollback_watches.get_mut(&(tenant, deployment))
            && w.state == RollbackWatchState::Watching
            && w.claim_token == claim
        {
            w.crash_count = crash_count.max(0);
            w.unhealthy_count = unhealthy_count.max(0);
            w.last_crashed_instance = last_crashed_instance;
        }
        Ok(())
    }

    async fn resolve_rollback_watch(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        state: RollbackWatchState,
        now: OffsetDateTime,
        reason: Option<&str>,
        issue_node_id: Option<NodeId>,
        rolled_back_to_id: Option<Uuid>,
    ) -> Result<bool> {
        let mut st = self.st();
        let Inner {
            rollback_watches,
            apps,
            ..
        } = &mut *st;
        let Some(w) = rollback_watches.get_mut(&(tenant, deployment)) else {
            return Ok(false);
        };
        if w.state != RollbackWatchState::Watching || w.claim_token != claim {
            return Ok(false);
        }
        w.state = state;
        w.resolved_at = Some(now);
        let reason = if state == RollbackWatchState::Passed
            && apps
                .get(&(tenant, w.app_node_id))
                .is_none_or(|a| !a.settings.auto_rollback.enabled)
        {
            Some("setting_off")
        } else {
            reason
        };
        w.reason = reason.map(str::to_owned);
        w.issue_node_id = issue_node_id;
        w.rolled_back_to_id = rolled_back_to_id;
        Ok(true)
    }

    async fn set_rollback_watch_issue(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        issue_node_id: NodeId,
    ) -> Result<()> {
        let mut st = self.st();
        if let Some(w) = st.rollback_watches.get_mut(&(tenant, deployment)) {
            w.issue_node_id = Some(issue_node_id);
        }
        Ok(())
    }

    async fn suggest_rollback(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        claim: Option<Uuid>,
        now: OffsetDateTime,
        suggestion: RollbackSuggestion<'_>,
    ) -> Result<bool> {
        let mut st = self.st();
        let Inner {
            rollback_watches,
            apps,
            ..
        } = &mut *st;
        let Some(w) = rollback_watches.get_mut(&(tenant, deployment)) else {
            return Ok(false);
        };
        if w.state != RollbackWatchState::Watching
            || w.claim_token != claim
            || w.suggested_at.is_some()
            || apps
                .get(&(tenant, w.app_node_id))
                .is_none_or(|a| !a.settings.auto_rollback.enabled)
        {
            return Ok(false);
        }
        let ctx = crate::apps::rollback::app_actor_context(tenant, w.app_node_id);
        self.journal(&ctx, w.app_node_id, vec![suggestion.entry(deployment)], now)?;
        w.suggested_at = Some(now);
        w.signal = Some(suggestion.signal.as_str().to_owned());
        w.issue_plan = Some(suggestion.plan.clone());
        Ok(true)
    }

    async fn set_rollback_suggestion_issue(
        &self,
        tenant: TenantId,
        deployment: Uuid,
        issue_node_id: NodeId,
    ) -> Result<()> {
        if let Some(w) = self.st().rollback_watches.get_mut(&(tenant, deployment)) {
            w.suggestion_issue_id = Some(issue_node_id);
        }
        Ok(())
    }

    async fn latest_rollback_watch(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<RollbackWatch>> {
        Ok(self
            .st()
            .rollback_watches
            .values()
            .filter(|w| w.tenant_id == tenant && w.app_node_id == app)
            .max_by_key(|w| (w.published_at, w.deployment_id))
            .cloned())
    }

    async fn open_release_start(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        until: OffsetDateTime,
    ) -> Result<()> {
        let mut st = self.st();
        if !st.apps.contains_key(&(tenant, app)) {
            return Err(Error::not_found("app"));
        }
        let kept = crate::now() - RELEASE_START_KEPT;
        st.release_starts
            .retain(|(t, _), (_, exp)| *t != tenant || *exp > kept);
        st.release_starts.insert((tenant, deployment), (app, until));
        Ok(())
    }

    async fn release_start_open(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool> {
        Ok(self
            .st()
            .release_starts
            .get(&(tenant, deployment))
            .is_some_and(|(a, exp)| *a == app && *exp > now))
    }

    async fn expire_release_start(&self, tenant: TenantId, deployment: Uuid) -> Result<()> {
        let now = crate::now();
        if let Some((_, until)) = self.st().release_starts.get_mut(&(tenant, deployment)) {
            *until = (*until).min(now);
        }
        Ok(())
    }

    async fn stray_release_starts(
        &self,
        after: Option<(TenantId, Uuid)>,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<StrayReleaseStart>> {
        let mut all: Vec<StrayReleaseStart> = {
            let st = self.st();
            st.release_starts
                .iter()
                .filter(|(k, _)| after.is_none_or(|a| **k > a) && !st.deployments.contains_key(k))
                .map(|((tenant, dep), (app, until))| StrayReleaseStart {
                    tenant_id: *tenant,
                    app_node_id: *app,
                    deployment_id: *dep,
                    until: *until,
                })
                .collect()
        };
        all.sort_by_key(StrayReleaseStart::key);
        let mut out = Vec::new();
        for s in all {
            if out.len() >= limit as usize {
                break;
            }
            if s.until <= now || self.standing(s.tenant_id, s.app_node_id).await?.trashed {
                out.push(s);
            }
        }
        Ok(out)
    }

    async fn end_release_start(&self, tenant: TenantId, deployment: Uuid) -> Result<()> {
        self.st().release_starts.remove(&(tenant, deployment));
        Ok(())
    }

    async fn release_start_compat_until(&self) -> Result<Option<OffsetDateTime>> {
        Ok(self.st().release_start_compat_until)
    }

    async fn begin_image_heal(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        trigger: HealTrigger,
        old_digest: &str,
        bound: HealBound,
        limit: u32,
    ) -> Result<HealBegin> {
        let now = crate::now();
        let mut st = self.st();
        let names = st.deployments.get(&(tenant, deployment)).is_some_and(|d| {
            d.app_node_id == app
                && d.version_id.is_some()
                && d.artifacts_reclaimed_at.is_none()
                && d.image_digest.as_deref() == Some(old_digest)
        });
        if !names {
            return Ok(HealBegin::Changed);
        }
        let last = st
            .image_heals
            .iter()
            .filter(|((t, _), (h, _))| *t == tenant && h.deployment_id == deployment)
            .max_by_key(|(_, (h, _))| (h.started_at, h.id))
            .map(|(k, v)| (*k, v.clone()));
        if let Some((key, (h, until))) = last {
            match h.state {
                HealState::Running if until > now => return Ok(HealBegin::Running),
                HealState::Running => {
                    if let Some((row, _)) = st.image_heals.get_mut(&key) {
                        row.state = HealState::Failed;
                        row.reason = Some("abandoned".into());
                        row.ended_at = Some(now);
                    }
                }
                HealState::SourceGone => return Ok(HealBegin::SourceGone(h)),
                HealState::Failed if h.ended_at.is_some_and(|e| e + bound.retry_after > now) => {
                    return Ok(HealBegin::Waiting);
                }
                _ => {}
            }
        }
        let count = st
            .image_heals
            .iter()
            .filter(|((t, _), (h, _))| *t == tenant && h.started_at + bound.window > now)
            .count() as u32;
        if count >= limit.min(bound.max) {
            return Ok(HealBegin::Bounded { count });
        }
        let heal = ImageHeal {
            tenant_id: tenant,
            id: Uuid::now_v7(),
            app_node_id: app,
            deployment_id: deployment,
            trigger,
            state: HealState::Running,
            old_digest: old_digest.to_owned(),
            new_digest: None,
            reason: None,
            started_at: now,
            ended_at: None,
            claim_token: Uuid::now_v7(),
            issue_node_id: None,
        };
        st.image_heals
            .insert((tenant, heal.id), (heal.clone(), now + bound.lease));
        Ok(HealBegin::Started(heal))
    }

    async fn end_image_heal(
        &self,
        tenant: TenantId,
        id: Uuid,
        token: Uuid,
        state: HealState,
        new_digest: Option<&str>,
        reason: Option<&str>,
    ) -> Result<bool> {
        if state == HealState::Running {
            return Err(Error::Internal("a rebuild cannot end as running".into()));
        }
        if let Some(d) = new_digest {
            super::check_image_digest(d)?;
        }
        let mut st = self.st();
        Ok(match st.image_heals.get_mut(&(tenant, id)) {
            Some((h, _)) if h.state == HealState::Running && h.claim_token == token => {
                h.state = state;
                h.new_digest = new_digest.map(str::to_owned);
                h.reason = reason.map(str::to_owned);
                h.ended_at = Some(crate::now());
                true
            }
            _ => false,
        })
    }

    async fn set_image_heal_issue(&self, tenant: TenantId, id: Uuid, issue: NodeId) -> Result<()> {
        if let Some((h, _)) = self.st().image_heals.get_mut(&(tenant, id)) {
            h.issue_node_id = Some(issue);
        }
        Ok(())
    }

    async fn image_heals(&self, tenant: TenantId, deployment: Uuid) -> Result<Vec<ImageHeal>> {
        let mut out: Vec<ImageHeal> = self
            .st()
            .image_heals
            .iter()
            .filter(|((t, _), (h, _))| *t == tenant && h.deployment_id == deployment)
            .map(|(_, (h, _))| h.clone())
            .collect();
        out.sort_by_key(|h| std::cmp::Reverse((h.started_at, h.id)));
        Ok(out)
    }

    async fn image_heal_running(&self, tenant: TenantId, app: NodeId) -> Result<bool> {
        let now = crate::now();
        Ok(self.st().image_heals.iter().any(|((t, _), (h, until))| {
            *t == tenant && h.app_node_id == app && h.state == HealState::Running && *until > now
        }))
    }

    async fn renew_image_heal(
        &self,
        tenant: TenantId,
        id: Uuid,
        token: Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        let now = crate::now();
        Ok(match self.st().image_heals.get_mut(&(tenant, id)) {
            Some((h, until))
                if h.claim_token == token && h.state == HealState::Running && *until > now =>
            {
                *until = now + lease;
                true
            }
            _ => false,
        })
    }

    async fn replace_image_digest(
        &self,
        heal: &ImageHeal,
        new: &str,
        audit: &dyn crate::audit::AuditLog,
    ) -> Result<bool> {
        super::check_image_digest(new)?;
        let now = crate::now();
        let tenant = heal.tenant_id;
        let same: Vec<(Uuid, bool, Option<OffsetDateTime>)> = {
            let mut st = self.st();
            let held = st
                .image_heals
                .get(&(heal.tenant_id, heal.id))
                .is_some_and(|(h, until)| {
                    h.claim_token == heal.claim_token
                        && h.state == HealState::Running
                        && *until > now
                });
            if !held {
                return Ok(false);
            }
            let mut ids: Vec<Uuid> = st
                .deployments
                .values()
                .filter(|d| d.tenant_id == tenant && d.app_node_id == heal.app_node_id)
                .filter(|d| d.version_id.is_some())
                .filter(|d| d.image_digest.as_deref() == Some(heal.old_digest.as_str()))
                .map(|d| d.id)
                .collect();
            if !ids.contains(&heal.deployment_id) {
                return Ok(false);
            }
            ids.sort();
            let app = (tenant, heal.app_node_id);
            let link = (app, heal.old_digest.clone(), new.to_owned());
            st.images_moved.push(link);
            ids.into_iter()
                .map(|id| {
                    let key = (tenant, id);
                    if let Some(d) = st.deployments.get_mut(&key) {
                        d.image_digest = Some(new.to_owned());
                    }
                    let swept = st.images_swept.remove(&key);
                    (id, swept, st.images_unkept.remove(&key))
                })
                .collect()
        };
        let moved: Vec<Uuid> = same.iter().map(|(id, ..)| *id).collect();
        // As the rollback of the Postgres transaction: a failed audit record puts the releases
        // back, while they still name what this call wrote.
        let (old, named) = (heal.old_digest.clone(), new.to_owned());
        let app = (tenant, heal.app_node_id);
        let undo = Undo::new(self, move |st: &mut Inner| {
            let link = (app, old.clone(), named.clone());
            if let Some(i) = st.images_moved.iter().rposition(|l| *l == link) {
                st.images_moved.remove(i);
            }
            for (id, swept, unkept) in same {
                let key = (tenant, id);
                if let Some(d) = st.deployments.get_mut(&key)
                    && d.image_digest.as_deref() == Some(named.as_str())
                {
                    d.image_digest = Some(old.clone());
                    if swept {
                        st.images_swept.insert(key);
                    }
                    if let Some(at) = unkept {
                        st.images_unkept.insert(key, at);
                    }
                }
            }
        });
        let ctx = crate::apps::rollback::app_actor_context(heal.tenant_id, heal.app_node_id);
        audit
            .record(&ctx, super::image_rebuilt_entry(heal, new, &moved))
            .await?;
        undo.disarm();
        Ok(true)
    }
}

/// The undo of an audited address change of the memory store (card ADDR-1): it runs when it is
/// dropped without [`Undo::disarm`], so a failed audit record and a cancelled call both put the
/// state back, as the rollback of a Postgres transaction.
struct Undo<'a> {
    store: &'a MemoryAppStore,
    undo: Option<UndoFn<'a>>,
}

/// What an [`Undo`] runs on the store's rows.
type UndoFn<'a> = Box<dyn FnOnce(&mut Inner) + Send + 'a>;

impl<'a> Undo<'a> {
    fn new(store: &'a MemoryAppStore, undo: impl FnOnce(&mut Inner) + Send + 'a) -> Self {
        Self {
            store,
            undo: Some(Box::new(undo)),
        }
    }

    /// The change stays.
    fn disarm(mut self) {
        self.undo = None;
    }
}

impl Drop for Undo<'_> {
    fn drop(&mut self) {
        if let Some(undo) = self.undo.take() {
            undo(&mut self.store.inner.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

/// The due watches of [`AppStore::list_active_rollback_watches`].
fn due_watches(st: &Inner, now: OffsetDateTime, per_tenant: u32, limit: u32) -> Vec<RollbackWatch> {
    let mut active: Vec<RollbackWatch> = st
        .rollback_watches
        .values()
        .filter(|w| {
            w.state == RollbackWatchState::Watching
                && w.next_attempt_at.is_none_or(|at| at <= now)
                && w.claimed_until.is_none_or(|at| at <= now)
        })
        .cloned()
        .collect();
    active.sort_by_key(|w| {
        (
            w.checked_at.is_some(),
            w.checked_at,
            w.published_at,
            w.deployment_id,
        )
    });
    let mut taken: HashMap<TenantId, u32> = HashMap::new();
    active.retain(|w| {
        let n = taken.entry(w.tenant_id).or_default();
        *n += 1;
        *n <= per_tenant
    });
    active.truncate(limit as usize);
    active
}
