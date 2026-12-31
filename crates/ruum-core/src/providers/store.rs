//! The platform side of typed nodes: the `typed_nodes` rows (the state of the control loop,
//! section 8.1) and the hook delivery queue (`provider_deliveries`, section 7.1).
//!
//! [`TypedNodeStore`] is the border. [`MemoryTypedNodeStore`] implements it in memory, and
//! [`super::postgres::PgTypedNodeStore`] on the tables of `migrations/0004_databases.sql`. One
//! suite (the `tests` module of this file) runs on both.
//!
//! Rows are made in the caller's transaction, not through the trait: a typed node, its first
//! manifest version and its `typed_nodes` row are one unit (a deferred trigger checks it), and a
//! delivery is written with the journal entry it comes from. So each store offers its own
//! functions for that ([`MemoryTypedNodeStore::insert`], [`MemoryTypedNodeStore::enqueue`],
//! [`super::postgres::insert_typed_node`], [`super::postgres::enqueue`]). The trait holds what
//! the platform does with the rows afterwards:
//!
//! - [`TypedNodeStore::report`]: a status report updates the row only when its generation is
//!   greater than the stored one, in one step. An older or equal one is ignored.
//! - [`TypedNodeStore::reconcile_candidates`]: the rows that the reconciler
//!   ([`super::reconciler`]) must look at.
//! - [`TypedNodeStore::deliver_next`]: takes the oldest due delivery that is first in its
//!   queue, hands it to a [`Deliver`] while it holds it, and records the outcome. Each node has
//!   its own queue in `seq` order; the tenant hooks of a tenant have one queue of their own, in
//!   the order they were written. A delivery that waits for a retry blocks the later ones of its
//!   queue. Two workers never take the same delivery, and never two of one queue at a time.
//!
//! Every row is keyed by tenant: a node or a delivery ID of one tenant gives nothing in another.

use super::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ------------------------------------------------------------------------------- typed nodes

/// A new `typed_nodes` row. The node and its first manifest version are written with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTypedNode {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    /// The provider ID, for example `ruum.database`.
    pub provider: String,
    /// The node type, for example `database`.
    pub type_name: String,
    /// The first manifest version.
    pub desired_version: VersionId,
}

impl NewTypedNode {
    /// The checks of the table: the patterns of the provider ID and the type.
    pub fn check(&self) -> Result<()> {
        if !name_ok(&self.provider, true) {
            return Err(bad_request(format!(
                "provider id {:?} does not match ^[a-z][a-z0-9_.-]{{1,62}}$",
                self.provider
            )));
        }
        if !name_ok(&self.type_name, false) {
            return Err(bad_request(format!(
                "type {:?} does not match ^[a-z][a-z0-9_.]{{1,62}}$",
                self.type_name
            )));
        }
        Ok(())
    }
}

fn name_ok(s: &str, dash: bool) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && (2..=63).contains(&s.len())
        && chars.all(|c| {
            c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || c == '_'
                || c == '.'
                || (dash && c == '-')
        })
}

/// A `typed_nodes` row.
#[derive(Clone, Debug, PartialEq)]
pub struct TypedNodeRow {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub provider: String,
    pub type_name: String,
    /// The newest manifest version.
    pub desired_version: VersionId,
    /// The manifest version that the content matches, as the provider reported it.
    pub observed_version: Option<VersionId>,
    pub state: ProviderState,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub detail: serde_json::Map<String, Value>,
    /// The generation of the stored report; 0 before the first report.
    pub generation: i64,
    /// When the stored state was written.
    pub state_at: OffsetDateTime,
    /// The provider's own small state (not content).
    pub provider_state: Value,
}

impl TypedNodeRow {
    /// True when the reconciler must look at the row: the state is `provisioning`,
    /// `updating` or `degraded`, or the observed version is behind the desired one. A row in
    /// `failed` or `deleted` waits for a new manifest version or a person (section 8.1: the
    /// control loop stops when the provider reports `failed`).
    pub fn needs_reconcile(&self) -> bool {
        let busy = matches!(
            self.state,
            ProviderState::Provisioning | ProviderState::Updating | ProviderState::Degraded
        );
        let behind = self.observed_version != Some(self.desired_version);
        (busy || behind) && !matches!(self.state, ProviderState::Failed | ProviderState::Deleted)
    }
}

/// What [`TypedNodeStore::report`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportOutcome {
    /// The report was newer than the stored one and is stored now.
    Stored,
    /// The report was not newer than the stored one; nothing changed (`409` in `reportStatus`).
    Ignored,
}

/// A row for the reconciler, with the manifest of its desired version and the principal pair
/// that wrote that version.
#[derive(Clone, Debug, PartialEq)]
pub struct ReconcileItem {
    pub row: TypedNodeRow,
    pub manifest: Value,
    pub by: ActorPair,
}

/// The checks of a status before it is stored: `reason` is snake_case and at most 63
/// characters, `message` at most 1000 characters (the checks of the table).
pub fn check_status(status: &ProviderStatus) -> Result<()> {
    if let Some(r) = &status.reason {
        let mut chars = r.chars();
        let ok = matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
            && r.len() <= 63
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !ok {
            return Err(bad_request(
                "reason is a snake_case word of at most 63 characters",
            ));
        }
    }
    if status
        .message
        .as_ref()
        .is_some_and(|m| m.chars().count() > 1000)
    {
        return Err(bad_request("message has at most 1000 characters"));
    }
    Ok(())
}

/// The name of a state in the database (`provider_state`).
pub(crate) fn state_name(s: ProviderState) -> &'static str {
    match s {
        ProviderState::Provisioning => "provisioning",
        ProviderState::Ready => "ready",
        ProviderState::Updating => "updating",
        ProviderState::Degraded => "degraded",
        ProviderState::Suspended => "suspended",
        ProviderState::Failed => "failed",
        ProviderState::Deleted => "deleted",
    }
}

/// The state of a database name.
pub(crate) fn parse_state(s: &str) -> Result<ProviderState> {
    Ok(match s {
        "provisioning" => ProviderState::Provisioning,
        "ready" => ProviderState::Ready,
        "updating" => ProviderState::Updating,
        "degraded" => ProviderState::Degraded,
        "suspended" => ProviderState::Suspended,
        "failed" => ProviderState::Failed,
        "deleted" => ProviderState::Deleted,
        other => return Err(Error::Internal(format!("unknown provider state {other}"))),
    })
}

/// The name of a hook in the database (`provider_hook`).
pub(crate) fn hook_name(h: HookKind) -> &'static str {
    match h {
        HookKind::Copied => "copied",
        HookKind::Moved => "moved",
        HookKind::Renamed => "renamed",
        HookKind::Trashed => "trashed",
        HookKind::Restored => "restored",
        HookKind::Purged => "purged",
        HookKind::AccessChanged => "access_changed",
        HookKind::TenantExported => "tenant_exported",
        HookKind::TenantDeleted => "tenant_deleted",
    }
}

// -------------------------------------------------------------------------------- deliveries

/// A new delivery of a lifecycle hook. The tenant, the node, `seq` and the target come from
/// the hook itself; the queue keeps the hook as the payload.
#[derive(Clone, Debug, PartialEq)]
pub struct NewDelivery {
    /// The `Ruum-Delivery-Id`. Unique per tenant: a second delivery with the same ID in the
    /// same tenant is the same delivery and is not written again.
    pub delivery_id: DeliveryId,
    /// The provider of the node's type.
    pub provider: String,
    pub hook: HookDelivery,
}

impl NewDelivery {
    /// The checks of the table: a tenant hook has no node and no `seq`, a node hook has both;
    /// only `copied` has a target.
    pub fn check(&self) -> Result<()> {
        let h = &self.hook;
        if h.hook.is_tenant_hook() {
            if h.node_id.is_some() || h.seq.is_some() {
                return Err(bad_request("a tenant hook has no node_id and no seq"));
            }
        } else if h.node_id.is_none() || h.seq.is_none() {
            return Err(bad_request("a node hook needs node_id and seq"));
        }
        if h.target_node_id.is_some() != (h.hook == HookKind::Copied) {
            return Err(bad_request(
                "only copied has a target_node_id, and it needs one",
            ));
        }
        Ok(())
    }

    /// The payload as it is stored.
    pub(crate) fn payload(&self) -> Result<Value> {
        serde_json::to_value(&self.hook).map_err(|e| Error::Internal(e.to_string()))
    }
}

/// A delivery that a worker holds.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingDelivery {
    pub tenant_id: TenantId,
    pub delivery_id: DeliveryId,
    pub provider: String,
    /// The hook kind of the row (the `hook` column on Postgres). The delivery rules
    /// ([`super::deliveries::must_succeed`]) go by it, not by the payload's `hook.hook`: the
    /// column is written by `enqueue` with the payload and still reads when the payload does
    /// not (re-review-P-2 F-1).
    pub kind: HookKind,
    pub hook: HookDelivery,
    /// The failed attempts before this one.
    pub attempts: i32,
}

/// The outcome of one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// The provider took the hook (`200` or `202`).
    Delivered,
    /// The attempt failed (`5xx`, `408`, `429`, no answer, or any error of a hook that must
    /// succeed); try again after `after`.
    /// `error` is a status and a code, never a value of the content.
    Retry { error: String, after: Duration },
    /// The provider refused the hook for good (a `4xx` other than `408` and `429`). The
    /// delivery ends (`delivered_at` is set) and `error` says why, so the queue goes on.
    /// Never for `purged` and `tenant_deleted`: they must succeed eventually, so every error
    /// of theirs is a [`DeliveryOutcome::Retry`]
    /// ([`must_succeed`](super::deliveries::must_succeed)).
    Refused { error: String },
}

/// `last_error` of a `purged` that the provider took while something still refers to the node.
pub const TOMBSTONE_REFERENCED: &str = "tombstone_referenced";

/// A delete hook that waits longer than this is late ([`WaitingHooks::late_deletes`]). Provisional.
pub const DELETE_LATE: Duration = Duration::from_secs(3600);

/// From this many failed attempts on, a hook is tried often ([`WaitingHooks::tried_often`]): about
/// two hours with the default backoff. Provisional.
pub const TRIED_OFTEN: i32 = 10;

/// The deliveries that wait, of all tenants. Counts and times only.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WaitingHooks {
    pub waiting: i64,
    /// The delete hooks (`purged`, `tenant_deleted`) that are older than [`DELETE_LATE`].
    pub late_deletes: i64,
    /// The age of the oldest delete hook, in seconds; 0 when none waits.
    pub oldest_delete_seconds: f64,
    /// The hooks with [`TRIED_OFTEN`] failed attempts or more.
    pub tried_often: i64,
    pub max_attempts: i32,
}

/// The state of one delivery, for tests and operators.
#[derive(Clone, Debug, PartialEq)]
pub struct DeliveryState {
    pub tenant_id: TenantId,
    pub delivery_id: DeliveryId,
    pub provider: String,
    pub hook: HookKind,
    pub node_id: Option<NodeId>,
    pub target_node_id: Option<NodeId>,
    pub seq: Option<i64>,
    pub attempts: i32,
    pub next_attempt_at: OffsetDateTime,
    /// The end of the delivery: delivered, or refused for good (then `last_error` is set).
    pub delivered_at: Option<OffsetDateTime>,
    pub last_error: Option<String>,
}

/// Hands one delivery to its provider. [`super::deliveries::RegistryDeliver`] is the real one.
#[async_trait]
pub trait Deliver: Send + Sync {
    async fn deliver(&self, d: &PendingDelivery) -> DeliveryOutcome;

    /// The delay before the next attempt after `failed` failed attempts, for a delivery that
    /// the store retries without a call to [`Deliver::deliver`] (a delete hook whose payload
    /// does not read).
    fn retry_after(&self, failed: i32) -> Duration {
        super::deliveries::Backoff::default().after(failed)
    }
}

/// The outcome of a `purged` that the provider took while something still refers to the node.
pub(super) fn still_referenced(d: &PendingDelivery, deliver: &dyn Deliver) -> DeliveryOutcome {
    DeliveryOutcome::Retry {
        error: TOMBSTONE_REFERENCED.into(),
        after: deliver.retry_after(d.attempts + 1),
    }
}

/// What `last_error` holds for an error: the status and the code, never the message (a
/// provider's message may quote values).
pub fn error_text(e: &Error) -> String {
    format!("{} {}", e.http_status(), e.to_api().code.as_str())
}

// ------------------------------------------------------------------------------------ trait

/// The platform side of typed nodes. Every method that names a tenant reads and writes only
/// that tenant's rows; the two scans of the background tasks
/// ([`TypedNodeStore::reconcile_candidates`], [`TypedNodeStore::deliver_next`]) read every
/// tenant and hand each row on with its own tenant.
#[async_trait]
pub trait TypedNodeStore: Send + Sync {
    /// The row of a typed node.
    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<TypedNodeRow>>;

    /// Stores a status report when its generation is greater than the stored one. A node
    /// without a row in this tenant is `not_found`.
    async fn report(&self, tenant: TenantId, status: &ProviderStatus) -> Result<ReportOutcome>;

    /// The rows that [`TypedNodeRow::needs_reconcile`] picks and whose state is older than
    /// `settled`, oldest state first, at most `limit`, from every tenant.
    async fn reconcile_candidates(
        &self,
        settled: Duration,
        limit: usize,
    ) -> Result<Vec<ReconcileItem>>;

    /// The state of one delivery of this tenant.
    async fn delivery(
        &self,
        tenant: TenantId,
        delivery: DeliveryId,
    ) -> Result<Option<DeliveryState>>;

    /// Takes the oldest due delivery that is first in its queue (from any tenant), calls
    /// `deliver` while it holds it, and records the outcome. `None` when nothing is due.
    async fn deliver_next(
        &self,
        deliver: &dyn Deliver,
    ) -> Result<Option<(PendingDelivery, DeliveryOutcome)>> {
        self.deliver_next_of(None, deliver).await
    }

    /// [`Self::deliver_next`] of one tenant. A delivered `purged` also ends the node on the platform
    /// side. While something still refers to the node, that is not possible: the outcome is a retry
    /// ([`TOMBSTONE_REFERENCED`]), and the node keeps its place in the plan until it is gone.
    async fn deliver_next_of(
        &self,
        tenant: Option<TenantId>,
        deliver: &dyn Deliver,
    ) -> Result<Option<(PendingDelivery, DeliveryOutcome)>>;

    /// The tenants that have a due delivery which is first in its queue, the one that waits longest
    /// first.
    async fn due_tenants(&self, limit: usize) -> Result<Vec<TenantId>>;

    /// What waits in the queues of all tenants, for the platform's own alarm.
    async fn waiting(&self) -> Result<WaitingHooks>;

    /// Makes a waiting delivery due now (an operator's "retry now"). False when the delivery
    /// does not exist in this tenant or has ended.
    async fn retry_now(&self, tenant: TenantId, delivery: DeliveryId) -> Result<bool>;

    /// True when a `copied` delivery of this tenant has `node` as its target: the node is a
    /// copy, and its content comes with that hook, never with `createTypedNode` (card P-3).
    async fn is_copy_target(&self, tenant: TenantId, node: NodeId) -> Result<bool>;

    /// The journal entry of the last trash of `node` (also with a folder above it), 0 when it never
    /// was there. The `trashed` delivery is written with the trash itself, by every release of the
    /// platform (card PUBLISH-2). A caller that reads it again and finds a greater one knows that the node went
    /// to the trash in between, whatever the clocks say.
    async fn last_trash(&self, tenant: TenantId, node: NodeId) -> Result<i64>;

    /// When `node` last came back from the trash, by the clock of the store (as the times of its
    /// other rows); `None` when it never did.
    async fn last_restore_at(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<OffsetDateTime>>;

    /// How many typed nodes of `type_name` this tenant has whose state is not `deleted`: also
    /// those still `provisioning`, those in the trash and those that failed. A copy's node
    /// counts here from the commit of the copy, before its provider wrote its own row (the
    /// `copied` hook runs later), so the plan counts of apps see it (card LIMITS-3, T-319).
    async fn count_live(&self, tenant: TenantId, type_name: &str) -> Result<u32>;
}

// ----------------------------------------------------------------------------- the platform

/// The [`PlatformApi`] of an in-process provider: status reports go into the store
/// (`reportStatus`: `409` for an older generation, `404` for an unknown node); the check API
/// and uploads go to `inner`.
pub struct StoreReports {
    store: Arc<dyn TypedNodeStore>,
    inner: Arc<dyn PlatformApi>,
}

impl StoreReports {
    pub fn new(store: Arc<dyn TypedNodeStore>, inner: Arc<dyn PlatformApi>) -> Self {
        Self { store, inner }
    }
}

#[async_trait]
impl PlatformApi for StoreReports {
    async fn report_status(&self, report: StatusReport) -> Result<()> {
        match self.store.report(report.tenant_id, &report.status).await? {
            ReportOutcome::Stored => Ok(()),
            ReportOutcome::Ignored => Err(conflict(format!(
                "generation {} is not newer than the stored one",
                report.status.generation
            ))),
        }
    }

    async fn check_access(&self, req: CheckRequest) -> Result<CheckResult> {
        self.inner.check_access(req).await
    }

    async fn write_upload(
        &self,
        tenant: TenantId,
        upload: &UploadTarget,
        bytes: Vec<u8>,
    ) -> Result<NodeId> {
        self.inner.write_upload(tenant, upload, bytes).await
    }
}

/// A status without a reason.
pub(crate) fn status(
    node: NodeId,
    state: ProviderState,
    generation: i64,
    observed: Option<VersionId>,
) -> ProviderStatus {
    ProviderStatus {
        node_id: node,
        state,
        generation,
        observed_version_id: observed,
        reason: None,
        message: None,
        detail: None,
        export: None,
        at: crate::now(),
    }
}

/// The generation of the next report of an in-process provider: one more than the stored one. It
/// never comes from a clock: the servers write side by side, and their clocks differ.
///
/// The previous release takes its number from its clock. During a rolling deploy both work on one row:
/// this release counts on from any stored number, and a report applies only when its number is higher
/// than the stored one.
pub fn generation_after(row: Option<&TypedNodeRow>) -> i64 {
    row.map_or(0, |r| r.generation).saturating_add(1)
}

/// Whether the state of the row belongs to its lifecycle hooks: an answer about a version does not
/// change it. The restore reports the next state.
pub fn settled(row: &TypedNodeRow) -> bool {
    matches!(row.state, ProviderState::Suspended | ProviderState::Deleted)
}

/// The answer of an in-process provider that has applied `version` at once: ready, one generation after
/// the stored status, or the state that a hook gave the node ([`settled`]). A hook that comes after the
/// read of `row` has a higher or the same generation, so the answer changes nothing then.
pub fn applied(node: NodeId, version: VersionId, row: Option<&TypedNodeRow>) -> ProviderStatus {
    let mut s = status(
        node,
        ProviderState::Ready,
        generation_after(row),
        Some(version),
    );
    if let Some(row) = row.filter(|r| settled(r)) {
        s.state = row.state;
        s.reason = row.reason.clone();
        s.message = row.message.clone();
        s.detail = Some(row.detail.clone());
    }
    s
}

/// How often [`report_next`] reads the row again after another report came first.
const REPORT_TRIES: usize = 8;

/// Reports the status that `make` gives for the stored row, one generation after it. When another
/// report came first, the row is read again and `make` decides again: `None` says that the row needs
/// this report no more. Returns whether a status was stored. A conflict is never taken for success:
/// after [`REPORT_TRIES`] of them the answer is `503`, so a hook is delivered again.
pub async fn report_next(
    typed: &dyn TypedNodeStore,
    platform: &dyn PlatformApi,
    tenant: TenantId,
    node: NodeId,
    make: &(dyn Fn(&TypedNodeRow) -> Option<ProviderStatus> + Send + Sync),
) -> Result<bool> {
    for _ in 0..REPORT_TRIES {
        let row = typed
            .get(tenant, node)
            .await?
            .ok_or_else(|| node_not_found(node))?;
        let Some(mut status) = make(&row) else {
            return Ok(false);
        };
        status.generation = generation_after(Some(&row));
        let report = StatusReport {
            status,
            tenant_id: tenant,
            delivery_id: None,
        };
        match platform.report_status(report).await {
            Err(Error::Api(e)) if e.code == ErrorCode::Conflict => {}
            other => return other.map(|()| true),
        }
    }
    Err(Error::api(
        ErrorCode::Unavailable,
        "other reports of this node came first each time; try again",
    ))
}

/// Reports the status that answered a create, if the node has no report yet: what came since (the
/// trash, another server's create) is newer.
pub async fn report_first(
    typed: &dyn TypedNodeStore,
    platform: &dyn PlatformApi,
    tenant: TenantId,
    status: &ProviderStatus,
) -> Result<bool> {
    report_next(typed, platform, tenant, status.node_id, &|row| {
        (row.state == ProviderState::Provisioning && row.observed_version.is_none())
            .then(|| status.clone())
    })
    .await
}

// ------------------------------------------------------------------------------- the memory

/// The in-memory store. It also stands in for the manifest versions (`versions` rows) that the
/// reconciler reads.
#[derive(Default)]
pub struct MemoryTypedNodeStore {
    inner: Mutex<MemInner>,
}

#[derive(Default)]
struct MemInner {
    rows: HashMap<(TenantId, NodeId), TypedNodeRow>,
    /// (tenant, version) -> (node, manifest, author)
    versions: HashMap<(TenantId, VersionId), (NodeId, Value, ActorPair)>,
    deliveries: BTreeMap<(TenantId, DeliveryId), MemDelivery>,
    /// Nodes that something still refers to (the foreign keys of Postgres).
    referenced: HashSet<(TenantId, NodeId)>,
    /// Deliveries that a worker holds (the row lock of Postgres).
    held: HashSet<(TenantId, DeliveryId)>,
    /// The write order of deliveries (`created_at`).
    written: u64,
}

#[derive(Clone)]
struct MemDelivery {
    provider: String,
    hook: HookDelivery,
    attempts: i32,
    next_attempt_at: OffsetDateTime,
    delivered_at: Option<OffsetDateTime>,
    last_error: Option<String>,
    written: u64,
    written_at: OffsetDateTime,
}

impl MemDelivery {
    /// The queue of the delivery: its node, or the tenant hooks (`None`).
    fn queue(&self) -> Option<NodeId> {
        self.hook.node_id
    }

    /// The order within the queue: `seq` for a node, the delivery ID (a UUIDv7) for the tenant
    /// hooks.
    fn order(&self, id: DeliveryId) -> (i64, DeliveryId) {
        (self.hook.seq.unwrap_or(0), id)
    }

    fn state(&self, tenant: TenantId, id: DeliveryId) -> DeliveryState {
        DeliveryState {
            tenant_id: tenant,
            delivery_id: id,
            provider: self.provider.clone(),
            hook: self.hook.hook,
            node_id: self.hook.node_id,
            target_node_id: self.hook.target_node_id,
            seq: self.hook.seq,
            attempts: self.attempts,
            next_attempt_at: self.next_attempt_at,
            delivered_at: self.delivered_at,
            last_error: self.last_error.clone(),
        }
    }
}

impl MemInner {
    /// The due deliveries that are first in their queues and that nobody holds, oldest first.
    fn due(&self) -> Vec<((TenantId, DeliveryId), MemDelivery)> {
        let now = crate::now();
        let open: Vec<(&(TenantId, DeliveryId), &MemDelivery)> = self
            .deliveries
            .iter()
            .filter(|(_, d)| d.delivered_at.is_none())
            .collect();
        let first_in_queue = |key: &(TenantId, DeliveryId), d: &MemDelivery| {
            !open.iter().any(|(k, e)| {
                k.0 == key.0 && e.queue() == d.queue() && e.order(k.1) < d.order(key.1)
            })
        };
        let mut due: Vec<_> = open
            .iter()
            .filter(|(k, d)| {
                d.next_attempt_at <= now && !self.held.contains(k) && first_in_queue(k, d)
            })
            .map(|(k, d)| (**k, (*d).clone()))
            .collect();
        due.sort_by_key(|(k, d)| (d.next_attempt_at, d.written, k.1));
        due
    }
}

impl MemoryTypedNodeStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the stored state of a node older (tests).
    #[cfg(test)]
    pub(crate) fn age(&self, tenant: TenantId, node: NodeId, by: Duration) {
        if let Some(r) = self.lock().rows.get_mut(&(tenant, node)) {
            r.state_at -= by;
        }
    }

    /// Something refers to a node from now on, or no more (tests).
    #[cfg(test)]
    pub(crate) fn set_referenced(&self, tenant: TenantId, node: NodeId, on: bool) {
        let mut inner = self.lock();
        if on {
            inner.referenced.insert((tenant, node));
        } else {
            inner.referenced.remove(&(tenant, node));
        }
    }

    /// Makes a delivery older (tests).
    #[cfg(test)]
    pub(crate) fn age_delivery(&self, tenant: TenantId, id: DeliveryId, by: Duration) {
        if let Some(d) = self.lock().deliveries.get_mut(&(tenant, id)) {
            d.written_at -= by;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes a typed node's row and its first manifest version (`manifest`, written by `by`).
    /// `conflict` when the node has a row.
    pub fn insert(
        &self,
        new: NewTypedNode,
        manifest: Value,
        by: ActorPair,
    ) -> Result<TypedNodeRow> {
        new.check()?;
        let mut inner = self.lock();
        let key = (new.tenant_id, new.node_id);
        if inner.rows.contains_key(&key) {
            return Err(conflict(format!("typed node {} has a row", new.node_id)));
        }
        let now = crate::now();
        let row = TypedNodeRow {
            tenant_id: new.tenant_id,
            node_id: new.node_id,
            provider: new.provider,
            type_name: new.type_name,
            desired_version: new.desired_version,
            observed_version: None,
            state: ProviderState::Provisioning,
            reason: None,
            message: None,
            detail: serde_json::Map::new(),
            generation: 0,
            state_at: now,
            provider_state: Value::Object(Default::default()),
        };
        inner.versions.insert(
            (new.tenant_id, new.desired_version),
            (new.node_id, manifest, by),
        );
        inner.rows.insert(key, row.clone());
        Ok(row)
    }

    /// The rows of `type_name` in this tenant whose state is not `deleted` (the in-memory
    /// database store counts copies with them, card LIMITS-3).
    pub fn live_rows(&self, tenant: TenantId, type_name: &str) -> Vec<TypedNodeRow> {
        self.lock()
            .rows
            .values()
            .filter(|r| {
                r.tenant_id == tenant
                    && r.type_name == type_name
                    && r.state != ProviderState::Deleted
            })
            .cloned()
            .collect()
    }

    /// The manifest of a version of a typed node in this tenant.
    pub fn manifest(&self, tenant: TenantId, version: VersionId) -> Option<Value> {
        self.lock()
            .versions
            .get(&(tenant, version))
            .map(|(_, m, _)| m.clone())
    }

    /// Writes a new manifest version of a typed node and makes it the desired one.
    pub fn set_desired(
        &self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
        manifest: Value,
        by: ActorPair,
    ) -> Result<()> {
        let mut inner = self.lock();
        let row = inner
            .rows
            .get_mut(&(tenant, node))
            .ok_or_else(|| node_not_found(node))?;
        row.desired_version = version;
        inner
            .versions
            .insert((tenant, version), (node, manifest, by));
        Ok(())
    }

    /// Writes a delivery. False when the tenant has a delivery with this ID already (nothing
    /// changes).
    pub fn enqueue(&self, d: NewDelivery) -> Result<bool> {
        d.check()?;
        let mut inner = self.lock();
        let key = (d.hook.tenant_id, d.delivery_id);
        if inner.deliveries.contains_key(&key) {
            return Ok(false);
        }
        inner.written += 1;
        let written = inner.written;
        inner.deliveries.insert(
            key,
            MemDelivery {
                provider: d.provider,
                hook: d.hook,
                attempts: 0,
                next_attempt_at: crate::now(),
                delivered_at: None,
                last_error: None,
                written,
                written_at: crate::now(),
            },
        );
        Ok(true)
    }
}

#[async_trait]
impl TypedNodeStore for MemoryTypedNodeStore {
    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<TypedNodeRow>> {
        Ok(self.lock().rows.get(&(tenant, node)).cloned())
    }

    async fn report(&self, tenant: TenantId, status: &ProviderStatus) -> Result<ReportOutcome> {
        check_status(status)?;
        let mut inner = self.lock();
        let row = inner
            .rows
            .get_mut(&(tenant, status.node_id))
            .ok_or_else(|| node_not_found(status.node_id))?;
        if status.generation <= row.generation {
            return Ok(ReportOutcome::Ignored);
        }
        row.state = status.state;
        row.reason = status.reason.clone();
        row.message = status.message.clone();
        row.detail = status.detail.clone().unwrap_or_default();
        row.generation = status.generation;
        row.observed_version = status.observed_version_id;
        row.state_at = crate::now();
        if row.type_name == "database"
            && status.state == ProviderState::Ready
            && let Some(obj) = row.provider_state.as_object_mut()
        {
            obj.entry("first_ready_at").or_insert_with(|| {
                serde_json::json!(row.state_at.unix_timestamp_nanos().to_string())
            });
        }
        Ok(ReportOutcome::Stored)
    }

    async fn reconcile_candidates(
        &self,
        settled: Duration,
        limit: usize,
    ) -> Result<Vec<ReconcileItem>> {
        let inner = self.lock();
        let before = crate::now() - settled;
        let mut rows: Vec<&TypedNodeRow> = inner
            .rows
            .values()
            .filter(|r| r.needs_reconcile() && r.state_at <= before)
            .collect();
        rows.sort_by_key(|r| (r.state_at, r.tenant_id, r.node_id));
        rows.into_iter()
            .take(limit)
            .map(|r| {
                let (_, manifest, by) = inner
                    .versions
                    .get(&(r.tenant_id, r.desired_version))
                    .ok_or_else(|| Error::Internal("the desired version is missing".into()))?;
                Ok(ReconcileItem {
                    row: r.clone(),
                    manifest: manifest.clone(),
                    by: *by,
                })
            })
            .collect()
    }

    async fn delivery(
        &self,
        tenant: TenantId,
        delivery: DeliveryId,
    ) -> Result<Option<DeliveryState>> {
        Ok(self
            .lock()
            .deliveries
            .get(&(tenant, delivery))
            .map(|d| d.state(tenant, delivery)))
    }

    async fn deliver_next_of(
        &self,
        tenant: Option<TenantId>,
        deliver: &dyn Deliver,
    ) -> Result<Option<(PendingDelivery, DeliveryOutcome)>> {
        let pending = {
            let mut inner = self.lock();
            let pick = inner
                .due()
                .into_iter()
                .find(|(k, _)| tenant.is_none_or(|t| t == k.0));
            let Some((key, d)) = pick else {
                return Ok(None);
            };
            inner.held.insert(key);
            PendingDelivery {
                tenant_id: key.0,
                delivery_id: key.1,
                provider: d.provider,
                kind: d.hook.hook,
                hook: d.hook,
                attempts: d.attempts,
            }
        };
        let key = (pending.tenant_id, pending.delivery_id);
        // Releases the delivery when the call panics or the future is dropped, as the row
        // lock of Postgres goes with its transaction (re-review-P-2 F-2). The delivery stays
        // due and unchanged.
        struct Release<'a>(&'a MemoryTypedNodeStore, (TenantId, DeliveryId));
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.lock().held.remove(&self.1);
            }
        }
        let release = Release(self, key);
        let mut outcome = deliver.deliver(&pending).await;
        let mut inner = self.lock();
        inner.held.remove(&key);
        if outcome == DeliveryOutcome::Delivered
            && pending.kind == HookKind::Purged
            && let Some(node) = pending.hook.node_id
            && inner.referenced.contains(&(pending.tenant_id, node))
        {
            outcome = still_referenced(&pending, deliver);
        }
        std::mem::forget(release);
        if let Some(d) = inner.deliveries.get_mut(&key) {
            let now = crate::now();
            d.attempts += 1;
            match &outcome {
                DeliveryOutcome::Delivered => {
                    d.delivered_at = Some(now);
                    d.last_error = None;
                }
                DeliveryOutcome::Retry { error, after } => {
                    d.last_error = Some(error.clone());
                    d.next_attempt_at = now + *after;
                }
                DeliveryOutcome::Refused { error } => {
                    d.delivered_at = Some(now);
                    d.last_error = Some(error.clone());
                }
            }
        }
        // A delivered `purged` ends the typed node on the platform side too: its row and its
        // manifest versions go (card P-3; the Postgres store deletes the rows that the purge
        // kept for the provider).
        if outcome == DeliveryOutcome::Delivered
            && pending.kind == HookKind::Purged
            && let Some(node) = pending.hook.node_id
        {
            let tenant = pending.tenant_id;
            inner.rows.remove(&(tenant, node));
            inner
                .versions
                .retain(|(t, _), (n, _, _)| !(*t == tenant && *n == node));
        }
        Ok(Some((pending, outcome)))
    }

    async fn due_tenants(&self, limit: usize) -> Result<Vec<TenantId>> {
        let mut out = Vec::new();
        for ((tenant, _), _) in self.lock().due() {
            if out.len() < limit && !out.contains(&tenant) {
                out.push(tenant);
            }
        }
        Ok(out)
    }

    async fn waiting(&self) -> Result<WaitingHooks> {
        let now = crate::now();
        let inner = self.lock();
        let mut w = WaitingHooks::default();
        for d in inner
            .deliveries
            .values()
            .filter(|d| d.delivered_at.is_none())
        {
            w.waiting += 1;
            w.max_attempts = w.max_attempts.max(d.attempts);
            w.tried_often += i64::from(d.attempts >= TRIED_OFTEN);
            if super::deliveries::must_succeed(d.hook.hook) {
                let age = now - d.written_at;
                w.late_deletes += i64::from(age > DELETE_LATE);
                w.oldest_delete_seconds = w.oldest_delete_seconds.max(age.as_seconds_f64());
            }
        }
        Ok(w)
    }

    async fn retry_now(&self, tenant: TenantId, delivery: DeliveryId) -> Result<bool> {
        let mut inner = self.lock();
        match inner.deliveries.get_mut(&(tenant, delivery)) {
            Some(d) if d.delivered_at.is_none() => {
                d.next_attempt_at = crate::now();
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn is_copy_target(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(self.lock().deliveries.iter().any(|((t, _), d)| {
            *t == tenant && d.hook.hook == HookKind::Copied && d.hook.target_node_id == Some(node)
        }))
    }

    async fn last_trash(&self, tenant: TenantId, node: NodeId) -> Result<i64> {
        Ok(self
            .lock()
            .deliveries
            .iter()
            .filter(|((t, _), d)| {
                *t == tenant && d.hook.hook == HookKind::Trashed && d.hook.node_id == Some(node)
            })
            .filter_map(|(_, d)| d.hook.seq)
            .max()
            .unwrap_or(0))
    }

    async fn last_restore_at(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<OffsetDateTime>> {
        Ok(self
            .lock()
            .deliveries
            .iter()
            .filter(|((t, _), d)| {
                *t == tenant && d.hook.hook == HookKind::Restored && d.hook.node_id == Some(node)
            })
            .map(|(_, d)| d.written_at)
            .max())
    }

    async fn count_live(&self, tenant: TenantId, type_name: &str) -> Result<u32> {
        let n = self
            .lock()
            .rows
            .values()
            .filter(|r| {
                r.tenant_id == tenant
                    && r.type_name == type_name
                    && r.state != ProviderState::Deleted
            })
            .count();
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

// ------------------------------------------------------------------------------------ suite

#[cfg(test)]
mod tests {
    //! The suite of the store: the same cases on [`MemoryTypedNodeStore`] and on
    //! [`PgTypedNodeStore`] (`#[sqlx::test]`, one database per case, as the non-superuser role
    //! of `DATABASE_URL`, so row-level security is on). With `RUUM_SUITE_RLS=off` the Postgres
    //! harness turns `FORCE` off on both tables, so the cases test the tenant filters of the
    //! queries alone (the mutation check uses it).

    use super::*;
    use crate::actor::Actor;
    use crate::ids::UserId;
    use crate::providers::deliveries::{Backoff, DeliveryWorker, Round, must_succeed, outcome_of};
    use crate::providers::memory::{MemoryPlatform, MemoryProvider};
    use crate::providers::postgres::{self as pg, PgTypedNodeStore};
    use crate::providers::reconciler::{Reconciler, apply_delivery_id, create_delivery_id};
    use sqlx::PgPool;
    use std::sync::atomic::{AtomicBool, Ordering};

    const PROVIDER: &str = MemoryProvider::ID;
    const TYPE: &str = MemoryProvider::TYPE;
    const HOUR: Duration = Duration::from_secs(3600);

    // ------------------------------------------------------------------------- harnesses

    /// What the cases need beyond the trait: the rows that the caller's transaction writes.
    #[async_trait]
    trait Harness: Send + Sync {
        fn store(&self) -> Arc<dyn TypedNodeStore>;
        /// A new tenant (Postgres: the tenant, a user and the root folder).
        async fn tenant(&self) -> TenantId;
        /// A typed node, its first manifest version and its `typed_nodes` row, in one
        /// transaction.
        async fn typed_node(
            &self,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        );
        /// A new manifest version that becomes the desired one, in one transaction.
        async fn new_version(
            &self,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        );
        /// For a node hook, a journal entry and the delivery with its `seq`, in one
        /// transaction; a tenant hook has no entry. Returns whether the delivery was written
        /// and the `seq`.
        async fn enqueue(&self, d: NewDelivery) -> (bool, Option<i64>);
        /// Puts the node in the trash, and lets a row refer to it from now on, or no more.
        async fn refer(&self, tenant: TenantId, node: NodeId, on: bool);
        /// Whether the platform still keeps the node after its purge.
        async fn kept(&self, tenant: TenantId, node: NodeId) -> bool;
        /// Makes a delivery older.
        async fn age(&self, tenant: TenantId, id: DeliveryId, by: Duration);
    }

    #[derive(Default)]
    struct MemHarness {
        store: Arc<MemoryTypedNodeStore>,
        seqs: Mutex<HashMap<TenantId, i64>>,
    }

    #[async_trait]
    impl Harness for MemHarness {
        fn store(&self) -> Arc<dyn TypedNodeStore> {
            self.store.clone()
        }
        async fn tenant(&self) -> TenantId {
            TenantId::new()
        }
        async fn typed_node(
            &self,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        ) {
            self.store
                .insert(new_row(tenant, node, version), manifest.clone(), by.into())
                .unwrap();
        }
        async fn new_version(
            &self,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        ) {
            self.store
                .set_desired(tenant, node, version, manifest.clone(), by.into())
                .unwrap();
        }
        async fn enqueue(&self, mut d: NewDelivery) -> (bool, Option<i64>) {
            if !d.hook.hook.is_tenant_hook() {
                let mut seqs = self.seqs.lock().unwrap();
                let seq = seqs.entry(d.hook.tenant_id).or_default();
                *seq += 1;
                d.hook.seq = Some(*seq);
            }
            let seq = d.hook.seq;
            (self.store.enqueue(d).unwrap(), seq)
        }
        async fn refer(&self, tenant: TenantId, node: NodeId, on: bool) {
            self.store.set_referenced(tenant, node, on);
        }
        async fn kept(&self, tenant: TenantId, node: NodeId) -> bool {
            self.store.lock().rows.contains_key(&(tenant, node))
        }
        async fn age(&self, tenant: TenantId, id: DeliveryId, by: Duration) {
            self.store.age_delivery(tenant, id, by);
        }
    }

    struct PgHarness {
        pool: PgPool,
        store: Arc<PgTypedNodeStore>,
        /// tenant -> (owner, root)
        tenants: Mutex<HashMap<TenantId, (UserId, NodeId)>>,
    }

    impl PgHarness {
        async fn new(pool: PgPool) -> Self {
            if std::env::var("RUUM_SUITE_RLS").is_ok_and(|v| v.trim() == "off") {
                for q in [
                    "alter table typed_nodes no force row level security",
                    "alter table provider_deliveries no force row level security",
                ] {
                    sqlx::query(q).execute(&pool).await.unwrap();
                }
            }
            Self {
                store: Arc::new(PgTypedNodeStore::new(pool.clone())),
                pool,
                tenants: Mutex::default(),
            }
        }

        fn owner(&self, tenant: TenantId) -> (UserId, NodeId) {
            self.tenants.lock().unwrap()[&tenant]
        }

        async fn version_row(
            conn: &mut sqlx::PgConnection,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        ) {
            let bytes = serde_json::to_vec(manifest).unwrap();
            sqlx::query(
                "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
                 content_hash, actor_kind, actor, on_behalf_of) \
                 values ($1, $2, $3, $4, 'typed_manifest_v1', $5, $6, $7, $8, $9)",
            )
            .bind(version)
            .bind(tenant)
            .bind(node)
            .bind(&bytes)
            .bind(bytes.len() as i64)
            .bind(&blake3::hash(&bytes).as_bytes()[..])
            .bind(by.actor.kind)
            .bind(by.actor.id.0)
            .bind(by.on_behalf_of.map(|u| u.0))
            .execute(&mut *conn)
            .await
            .unwrap();
            sqlx::query("update nodes set head_version = $3 where tenant_id = $1 and id = $2")
                .bind(tenant)
                .bind(node)
                .bind(version)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
    }

    #[async_trait]
    impl Harness for PgHarness {
        fn store(&self) -> Arc<dyn TypedNodeStore> {
            self.store.clone()
        }
        async fn tenant(&self) -> TenantId {
            let (tenant, owner, root) = (TenantId::new(), UserId::new(), NodeId::new());
            let mut tx = self.pool.begin().await.unwrap();
            for q in [
                "set local ruum.system = 'on'",
                "set constraints all deferred",
            ] {
                sqlx::query(q).execute(&mut *tx).await.unwrap();
            }
            sqlx::query(
                "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
                 values ($1, 'team', 'team', 'team', $2, 'user', $3)",
            )
            .bind(tenant)
            .bind(root)
            .bind(owner.0)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "insert into users (id, tenant_id, email, email_verified, display_name) \
                 values ($1, $2, $3, true, 'x')",
            )
            .bind(owner.0)
            .bind(tenant)
            .bind(format!("{}@example.test", owner.0))
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
                 created_by, updated_kind, updated_by) \
                 values ($1, $2, null, 'root', 'folder', $3, 'user', $3, 'user', $3)",
            )
            .bind(root)
            .bind(tenant)
            .bind(owner.0)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            self.tenants.lock().unwrap().insert(tenant, (owner, root));
            tenant
        }
        async fn typed_node(
            &self,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        ) {
            let (owner, root) = self.owner(tenant);
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            sqlx::query(
                "insert into nodes (id, tenant_id, parent_id, name, kind, type, owner_id, \
                 created_kind, created_by, updated_kind, updated_by) \
                 values ($1, $2, $3, $4, 'typed', $5, $6, 'user', $6, 'user', $6)",
            )
            .bind(node)
            .bind(tenant)
            .bind(root)
            .bind(node.to_string())
            .bind(TYPE)
            .bind(owner.0)
            .execute(&mut *tx)
            .await
            .unwrap();
            Self::version_row(&mut tx, tenant, node, version, manifest, by).await;
            pg::insert_typed_node(&mut tx, &new_row(tenant, node, version))
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        async fn new_version(
            &self,
            tenant: TenantId,
            node: NodeId,
            version: VersionId,
            manifest: &Value,
            by: Actor,
        ) {
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            Self::version_row(&mut tx, tenant, node, version, manifest, by).await;
            pg::set_desired_version(&mut tx, tenant, node, version)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        async fn enqueue(&self, mut d: NewDelivery) -> (bool, Option<i64>) {
            let tenant = d.hook.tenant_id;
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            if !d.hook.hook.is_tenant_hook() {
                sqlx::query(
                    "insert into journal_counters (tenant_id) values ($1) on conflict do nothing",
                )
                .bind(tenant)
                .execute(&mut *tx)
                .await
                .unwrap();
                let seq: i64 = sqlx::query_scalar("select ruum_next_seq($1)")
                    .bind(tenant)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query(
                    "insert into journal (tenant_id, seq, node_id, type, actor_kind, actor) \
                     values ($1, $2, $3, 'node.moved', 'user', $4)",
                )
                .bind(tenant)
                .bind(seq)
                .bind(d.hook.node_id)
                .bind(d.hook.by.actor.id)
                .execute(&mut *tx)
                .await
                .unwrap();
                d.hook.seq = Some(seq);
            }
            let written = pg::enqueue(&mut tx, &d).await.unwrap();
            tx.commit().await.unwrap();
            (written, d.hook.seq)
        }
        async fn refer(&self, tenant: TenantId, node: NodeId, on: bool) {
            let (owner, _) = self.owner(tenant);
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            let trash = "update nodes set trashed_at = coalesce(trashed_at, now()), trash_root = id \
                 where tenant_id = $1 and id = $2";
            // A node below it: its foreign key refuses the delete.
            let below = if on {
                "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
                 created_by, updated_kind, updated_by) \
                 values (gen_random_uuid(), $1, $2, 'refers', 'folder', $3, 'user', $3, 'user', $3)"
            } else {
                "delete from nodes where tenant_id = $1 and parent_id = $2 and owner_id = $3"
            };
            sqlx::query(trash)
                .bind(tenant)
                .bind(node)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(below)
                .bind(tenant)
                .bind(node)
                .bind(owner.0)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        async fn kept(&self, tenant: TenantId, node: NodeId) -> bool {
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            sqlx::query_scalar(
                "select exists (select 1 from nodes where tenant_id = $1 and id = $2)",
            )
            .bind(tenant)
            .bind(node)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
        }
        async fn age(&self, tenant: TenantId, id: DeliveryId, by: Duration) {
            let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant)
                .await
                .unwrap();
            let done = sqlx::query(
                "update provider_deliveries set created_at = created_at - make_interval(secs => $3) \
                 where tenant_id = $1 and delivery_id = $2",
            )
            .bind(tenant)
            .bind(id.0)
            .bind(by.as_secs_f64())
            .execute(&mut *tx)
            .await
            .unwrap();
            assert_eq!(done.rows_affected(), 1);
            tx.commit().await.unwrap();
        }
    }

    // --------------------------------------------------------------------------- helpers

    fn new_row(tenant: TenantId, node: NodeId, version: VersionId) -> NewTypedNode {
        NewTypedNode {
            tenant_id: tenant,
            node_id: node,
            provider: PROVIDER.into(),
            type_name: TYPE.into(),
            desired_version: version,
        }
    }

    fn person() -> Actor {
        Actor::user(UserId::new())
    }

    fn status(
        node: NodeId,
        state: ProviderState,
        generation: i64,
        observed: Option<VersionId>,
    ) -> ProviderStatus {
        ProviderStatus {
            node_id: node,
            state,
            generation,
            observed_version_id: observed,
            reason: None,
            message: None,
            detail: None,
            export: None,
            at: crate::now(),
        }
    }

    fn hook(kind: HookKind, tenant: TenantId, node: Option<NodeId>) -> HookDelivery {
        HookDelivery {
            hook: kind,
            tenant_id: tenant,
            node_id: node,
            seq: None,
            target_node_id: None,
            data: None,
            by: person().into(),
            at: crate::now(),
        }
    }

    fn delivery(kind: HookKind, tenant: TenantId, node: Option<NodeId>) -> NewDelivery {
        NewDelivery {
            delivery_id: DeliveryId::new(),
            provider: PROVIDER.into(),
            hook: hook(kind, tenant, node),
        }
    }

    /// A node with a row: the first manifest version written by a person.
    async fn node_with_row(h: &dyn Harness, tenant: TenantId) -> (NodeId, VersionId) {
        let (node, v1) = (NodeId::new(), VersionId::new());
        h.typed_node(
            tenant,
            node,
            v1,
            &serde_json::json!({ "title": "A" }),
            person(),
        )
        .await;
        (node, v1)
    }

    /// (tenant, delivery, node, seq) of a delivered hook.
    type Delivered = (TenantId, DeliveryId, Option<NodeId>, Option<i64>);

    /// A [`Deliver`] that records what it delivered, answers planned outcomes first, and
    /// notices two deliveries of one queue at the same time.
    #[derive(Default)]
    struct Recorder {
        log: Mutex<Vec<Delivered>>,
        plan: Mutex<HashMap<(TenantId, DeliveryId), Vec<DeliveryOutcome>>>,
        busy: Mutex<HashSet<(TenantId, Option<NodeId>)>>,
        overlap: AtomicBool,
        delay: Duration,
    }

    impl Recorder {
        fn with_delay(delay: Duration) -> Self {
            Self {
                delay,
                ..Default::default()
            }
        }
        fn plan(&self, tenant: TenantId, d: DeliveryId, outcomes: Vec<DeliveryOutcome>) {
            self.plan.lock().unwrap().insert((tenant, d), outcomes);
        }
        fn delivered(&self) -> Vec<(TenantId, DeliveryId)> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .map(|(t, d, _, _)| (*t, *d))
                .collect()
        }
    }

    #[async_trait]
    impl Deliver for Recorder {
        async fn deliver(&self, d: &PendingDelivery) -> DeliveryOutcome {
            let queue = (d.tenant_id, d.hook.node_id);
            if !self.busy.lock().unwrap().insert(queue) {
                self.overlap.store(true, Ordering::SeqCst);
            }
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.busy.lock().unwrap().remove(&queue);
            let planned = self
                .plan
                .lock()
                .unwrap()
                .get_mut(&(d.tenant_id, d.delivery_id))
                .filter(|v| !v.is_empty())
                .map(|v| v.remove(0));
            if let Some(o) = planned {
                return o;
            }
            self.log
                .lock()
                .unwrap()
                .push((d.tenant_id, d.delivery_id, d.hook.node_id, d.hook.seq));
            DeliveryOutcome::Delivered
        }
    }

    fn retry_in_an_hour() -> DeliveryOutcome {
        DeliveryOutcome::Retry {
            error: "503 unavailable".into(),
            after: HOUR,
        }
    }

    fn worker(h: &dyn Harness, r: &Arc<Recorder>) -> DeliveryWorker {
        DeliveryWorker::with_deliver(h.store(), r.clone())
    }

    // ----------------------------------------------------------------------------- cases

    /// A new row: provisioning, generation 0, nothing observed; another tenant sees nothing.
    async fn typed_rows_are_kept_per_tenant(h: &dyn Harness) {
        let s = h.store();
        let (a, b) = (h.tenant().await, h.tenant().await);
        let (node, v1) = node_with_row(h, a).await;
        let row = s.get(a, node).await.unwrap().expect("the row");
        assert_eq!(row.tenant_id, a);
        assert_eq!(row.node_id, node);
        assert_eq!(row.provider, PROVIDER);
        assert_eq!(row.type_name, TYPE);
        assert_eq!(row.desired_version, v1);
        assert_eq!(row.observed_version, None);
        assert_eq!(row.state, ProviderState::Provisioning);
        assert_eq!(row.generation, 0);
        assert!(row.reason.is_none() && row.message.is_none() && row.detail.is_empty());
        assert!(row.needs_reconcile());
        assert!(
            s.get(b, node).await.unwrap().is_none(),
            "another tenant sees no row"
        );
        assert!(s.get(a, NodeId::new()).await.unwrap().is_none());

        let v2 = VersionId::new();
        h.new_version(a, node, v2, &serde_json::json!({ "title": "B" }), person())
            .await;
        assert_eq!(s.get(a, node).await.unwrap().unwrap().desired_version, v2);
    }

    /// A report with an older generation is ignored: 3, then 2, reads 3.
    async fn an_older_generation_is_ignored(h: &dyn Harness) {
        let s = h.store();
        let (a, b) = (h.tenant().await, h.tenant().await);
        let (node, v1) = node_with_row(h, a).await;

        let mut three = status(node, ProviderState::Ready, 3, Some(v1));
        three.message = Some("ready".into());
        let mut detail = serde_json::Map::new();
        detail.insert("rows".into(), Value::from(3));
        three.detail = Some(detail.clone());
        assert_eq!(s.report(a, &three).await.unwrap(), ReportOutcome::Stored);
        let mut two = status(node, ProviderState::Failed, 2, None);
        two.reason = Some("old_news".into());
        assert_eq!(s.report(a, &two).await.unwrap(), ReportOutcome::Ignored);
        let row = s.get(a, node).await.unwrap().unwrap();
        assert_eq!(row.generation, 3);
        assert_eq!(row.state, ProviderState::Ready);
        assert_eq!(row.observed_version, Some(v1));
        assert_eq!(row.reason, None);
        assert_eq!(row.message.as_deref(), Some("ready"));
        assert_eq!(row.detail, detail);
        assert!(!row.needs_reconcile());
        // The same generation again is ignored too.
        let same = status(node, ProviderState::Degraded, 3, Some(v1));
        assert_eq!(s.report(a, &same).await.unwrap(), ReportOutcome::Ignored);
        assert_eq!(
            s.get(a, node).await.unwrap().unwrap().state,
            ProviderState::Ready
        );

        // Another tenant cannot report on the node, and an unknown node is not found.
        let foreign = status(node, ProviderState::Failed, 9, None);
        let err = s.report(b, &foreign).await.unwrap_err();
        assert_eq!(err.http_status(), 404);
        assert_eq!(s.get(a, node).await.unwrap().unwrap().generation, 3);
        let err = s
            .report(a, &status(NodeId::new(), ProviderState::Ready, 1, None))
            .await
            .unwrap_err();
        assert_eq!(err.http_status(), 404);

        // The checks of the table: a snake_case reason, a short message.
        let mut bad = status(node, ProviderState::Failed, 4, None);
        bad.reason = Some("Not Snake".into());
        assert_eq!(s.report(a, &bad).await.unwrap_err().http_status(), 400);
        let mut long = status(node, ProviderState::Ready, 4, Some(v1));
        long.message = Some("x".repeat(1001));
        assert_eq!(s.report(a, &long).await.unwrap_err().http_status(), 400);
        assert_eq!(s.get(a, node).await.unwrap().unwrap().generation, 3);

        let mut four = status(node, ProviderState::Degraded, 4, Some(v1));
        four.reason = Some("disk_full".into());
        assert_eq!(s.report(a, &four).await.unwrap(), ReportOutcome::Stored);
        let row = s.get(a, node).await.unwrap().unwrap();
        assert_eq!((row.generation, row.state), (4, ProviderState::Degraded));
        assert_eq!(row.reason.as_deref(), Some("disk_full"));
        assert!(row.detail.is_empty(), "a report without detail clears it");
    }

    /// The reconciler's rows: the condition of typed_nodes_reconcile_idx without failed and
    /// deleted rows, from every tenant, with the manifest and the author of the desired version.
    async fn reconcile_candidates_follow_the_index(h: &dyn Harness) {
        let s = h.store();
        let (a, b) = (h.tenant().await, h.tenant().await);
        let author = person();
        let mut expect = HashSet::new();
        let mut skip = HashSet::new();
        // (tenant, state, observed behind)
        let cases = [
            (a, ProviderState::Ready, false, false),
            (a, ProviderState::Provisioning, false, true),
            (b, ProviderState::Updating, false, true),
            (a, ProviderState::Degraded, false, true),
            (b, ProviderState::Ready, true, true),
            (a, ProviderState::Suspended, false, false),
            (a, ProviderState::Suspended, true, true),
            (b, ProviderState::Failed, true, false),
            (a, ProviderState::Deleted, true, false),
        ];
        let mut manifests = HashMap::new();
        for (tenant, state, behind, picked) in cases {
            let (node, v1) = (NodeId::new(), VersionId::new());
            let m1 = serde_json::json!({ "title": format!("{node}") });
            h.typed_node(tenant, node, v1, &m1, author).await;
            s.report(tenant, &status(node, state, 1, Some(v1)))
                .await
                .unwrap();
            let mut desired = m1;
            if behind {
                let v2 = VersionId::new();
                desired = serde_json::json!({ "title": format!("{node}"), "limit": 20 });
                h.new_version(tenant, node, v2, &desired, author).await;
            }
            manifests.insert(node, desired);
            if picked {
                expect.insert((tenant, node));
            } else {
                skip.insert((tenant, node));
            }
        }
        let got = s.reconcile_candidates(Duration::ZERO, 100).await.unwrap();
        let keys: HashSet<(TenantId, NodeId)> = got
            .iter()
            .map(|i| (i.row.tenant_id, i.row.node_id))
            .collect();
        assert_eq!(keys, expect);
        for i in &got {
            assert_eq!(i.manifest, manifests[&i.row.node_id]);
            assert_eq!(i.by, ActorPair::from(author));
            assert!(i.row.needs_reconcile());
        }
        // Oldest state first, and the limit.
        let times: Vec<OffsetDateTime> = got.iter().map(|i| i.row.state_at).collect();
        assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
        assert_eq!(
            s.reconcile_candidates(Duration::ZERO, 2)
                .await
                .unwrap()
                .len(),
            2
        );
        // A row whose state just changed waits.
        assert!(s.reconcile_candidates(HOUR, 100).await.unwrap().is_empty());
    }

    /// The reconciler applies the newest manifest version through the registry, polls busy
    /// nodes, and stops at `failed`.
    async fn the_reconciler_applies_the_newest_version(h: &dyn Harness) {
        let s = h.store();
        let platform = Arc::new(StoreReports::new(
            s.clone(),
            Arc::new(MemoryPlatform::new()),
        ));
        let provider = Arc::new(MemoryProvider::new(platform));
        let mut registry = ProviderRegistry::new();
        registry.register(provider.clone()).unwrap();
        let rec = Reconciler::new(s.clone(), Arc::new(registry)).settled(Duration::ZERO);
        let (a, b) = (h.tenant().await, h.tenant().await);

        // A ready node at v1, as the create path leaves it.
        let (node, v1) = node_with_row(h, a).await;
        let created = provider
            .create_typed_node(
                DeliveryId::new(),
                CreateTypedNodeRequest {
                    tenant_id: a,
                    node_id: node,
                    parent_id: None,
                    type_name: TYPE.into(),
                    version_id: v1,
                    manifest: serde_json::json!({ "title": "A" }),
                    source: Source::Empty,
                    by: person().into(),
                },
            )
            .await
            .unwrap();
        s.report(a, created.body()).await.unwrap();
        assert_eq!(
            rec.run_once().await.unwrap(),
            Default::default(),
            "nothing to do"
        );

        // A new manifest version: the reconciler applies it.
        let v2 = VersionId::new();
        let author = person();
        h.new_version(
            a,
            node,
            v2,
            &serde_json::json!({ "title": "B", "limit": 20 }),
            author,
        )
        .await;
        let round = rec.run_once().await.unwrap();
        assert_eq!(
            (round.applied, round.stored, round.errors),
            (1, 1, 0),
            "{round:?}"
        );
        let row = s.get(a, node).await.unwrap().unwrap();
        assert_eq!(row.observed_version, Some(v2));
        assert_eq!(row.state, ProviderState::Ready);
        let at_provider = provider.get_typed_node_status(a, node).await.unwrap();
        assert_eq!(at_provider.observed_version_id, Some(v2));
        assert_eq!(at_provider.generation, row.generation);
        // The delivery was the reconciler's own ID: sending it again changes nothing.
        let again = provider
            .apply_manifest(
                apply_delivery_id(a, node, v2),
                node,
                ApplyManifestRequest {
                    tenant_id: a,
                    version_id: v2,
                    manifest: serde_json::json!({ "title": "B", "limit": 20 }),
                    previous_version_id: v1,
                    by: author.into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(again.body().generation, row.generation);
        assert_eq!(rec.run_once().await.unwrap(), Default::default());

        // A version the provider fails to apply: the row is failed and the loop stops.
        let v3 = VersionId::new();
        h.new_version(
            a,
            node,
            v3,
            &serde_json::json!({ "title": "C", "fail": true }),
            author,
        )
        .await;
        let round = rec.run_once().await.unwrap();
        assert_eq!((round.applied, round.stored), (1, 1));
        let row = s.get(a, node).await.unwrap().unwrap();
        assert_eq!(row.state, ProviderState::Failed);
        assert_eq!(row.reason.as_deref(), Some("apply_failed"));
        assert_eq!(row.observed_version, Some(v2));
        assert_eq!(
            rec.run_once().await.unwrap(),
            Default::default(),
            "failed stops the loop"
        );

        // A node that the provider made but never reported (another tenant): polled.
        let (polled, pv1) = node_with_row(h, b).await;
        provider
            .create_typed_node(
                DeliveryId::new(),
                CreateTypedNodeRequest {
                    tenant_id: b,
                    node_id: polled,
                    parent_id: None,
                    type_name: TYPE.into(),
                    version_id: pv1,
                    manifest: serde_json::json!({ "title": "P" }),
                    source: Source::Empty,
                    by: person().into(),
                },
            )
            .await
            .unwrap();
        // And a row the provider does not know (the create never reached it): the poll
        // answers 404, so the reconciler sends createTypedNode again (review-P-2 note 2,
        // card D-1) with a stable delivery ID.
        let (lost, lv1) = node_with_row(h, b).await;
        let round = rec.run_once().await.unwrap();
        assert_eq!(
            (round.polled, round.created, round.stored, round.errors),
            (2, 1, 2, 0),
            "{round:?}"
        );
        let row = s.get(b, polled).await.unwrap().unwrap();
        assert_eq!(
            (row.state, row.observed_version),
            (ProviderState::Ready, Some(pv1))
        );
        let row = s.get(b, lost).await.unwrap().unwrap();
        assert!(
            row.generation > 0,
            "the create reached the provider: {row:?}"
        );
        let at_provider = provider.get_typed_node_status(b, lost).await.unwrap();
        assert_eq!(at_provider.node_id, lost);
        // The same delivery again is the same create for the provider.
        let again = provider
            .create_typed_node(
                create_delivery_id(b, lost, lv1),
                CreateTypedNodeRequest {
                    tenant_id: b,
                    node_id: lost,
                    parent_id: None,
                    type_name: TYPE.into(),
                    version_id: lv1,
                    manifest: serde_json::json!({ "title": "A" }),
                    source: Source::Empty,
                    by: person().into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(again.body().node_id, lost);
        // A row whose create the provider refuses for good (an invalid manifest, 422): failed,
        // not sent again every round.
        let (refused, rv1) = (NodeId::new(), VersionId::new());
        h.typed_node(
            b,
            refused,
            rv1,
            &serde_json::json!({ "title": "R", "fail": "yes" }),
            person(),
        )
        .await;
        let round = rec.run_once().await.unwrap();
        assert_eq!((round.created, round.failed), (1, 1), "{round:?}");
        let row = s.get(b, refused).await.unwrap().unwrap();
        assert_eq!(row.state, ProviderState::Failed);
        assert_eq!(row.reason.as_deref(), Some("create_refused"));
        assert_eq!(row.observed_version, None);
        assert_eq!(
            rec.run_once().await.unwrap().created,
            0,
            "failed stops the loop"
        );
        // A 4xx from applyManifest (an invalid manifest) is final too: failed, not retried.
        let pv2 = VersionId::new();
        h.new_version(
            b,
            polled,
            pv2,
            &serde_json::json!({ "title": "P", "fail": "yes" }),
            person(),
        )
        .await;
        let round = rec.run_once().await.unwrap();
        assert_eq!((round.applied, round.failed), (1, 1), "{round:?}");
        let row = s.get(b, polled).await.unwrap().unwrap();
        assert_eq!(row.state, ProviderState::Failed);
        assert_eq!(row.reason.as_deref(), Some("manifest_refused"));
        assert_eq!(row.observed_version, Some(pv1));
        assert!(
            row.message.as_deref().is_some_and(|m| m.contains("422")),
            "{row:?}"
        );
        assert_eq!(rec.run_once().await.unwrap().applied, 0);
        // The failed node of tenant a did not move.
        assert_eq!(
            s.get(a, node).await.unwrap().unwrap().state,
            ProviderState::Failed
        );
    }

    /// A failed delivery is retried in seq order per node: a later seq never goes while an
    /// earlier one waits; other nodes go on.
    async fn a_failed_delivery_is_retried_in_seq_order(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let (n1, n2) = (NodeId::new(), NodeId::new());
        let first = delivery(HookKind::Moved, t, Some(n1));
        let second = delivery(HookKind::Renamed, t, Some(n1));
        let third = delivery(HookKind::Trashed, t, Some(n1));
        let other = delivery(HookKind::Moved, t, Some(n2));
        let mut seqs = Vec::new();
        for d in [&first, &second, &third, &other] {
            let (written, seq) = h.enqueue(d.clone()).await;
            assert!(written);
            seqs.push(seq.unwrap());
        }
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));
        let r = Arc::new(Recorder::default());
        r.plan(t, first.delivery_id, vec![retry_in_an_hour()]);
        let w = worker(h, &r);

        let round = w.run_once(100).await.unwrap();
        assert_eq!((round.delivered, round.retried), (1, 1), "{round:?}");
        assert_eq!(r.delivered(), vec![(t, other.delivery_id)]);
        let st = s.delivery(t, first.delivery_id).await.unwrap().unwrap();
        assert_eq!(st.attempts, 1);
        assert_eq!(st.last_error.as_deref(), Some("503 unavailable"));
        assert!(st.delivered_at.is_none());
        assert!(st.next_attempt_at > crate::now() + Duration::from_secs(1800));
        assert_eq!(st.seq, Some(seqs[0]));
        assert_eq!(st.node_id, Some(n1));
        assert_eq!(st.hook, HookKind::Moved);
        let st = s.delivery(t, second.delivery_id).await.unwrap().unwrap();
        assert_eq!(
            (st.attempts, st.delivered_at),
            (0, None),
            "the later seq waits"
        );

        // Nothing is due while the first waits.
        assert_eq!(w.run_once(100).await.unwrap(), Default::default());

        // Retry now: the three go in seq order.
        assert!(
            !s.retry_now(h.tenant().await, first.delivery_id)
                .await
                .unwrap()
        );
        assert!(s.retry_now(t, first.delivery_id).await.unwrap());
        let round = w.run_once(100).await.unwrap();
        assert_eq!(round.delivered, 3, "{round:?}");
        assert_eq!(
            r.delivered(),
            vec![
                (t, other.delivery_id),
                (t, first.delivery_id),
                (t, second.delivery_id),
                (t, third.delivery_id)
            ]
        );
        let st = s.delivery(t, first.delivery_id).await.unwrap().unwrap();
        assert_eq!(st.attempts, 2);
        assert!(st.delivered_at.is_some() && st.last_error.is_none());
        assert!(
            !s.retry_now(t, first.delivery_id).await.unwrap(),
            "it has ended"
        );
        assert_eq!(w.run_once(100).await.unwrap(), Default::default());
    }

    /// A refusal (a 4xx other than 408 and 429) ends the delivery, and its queue goes on.
    async fn a_refused_delivery_ends_and_the_queue_goes_on(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let n = NodeId::new();
        let (first, second) = (
            delivery(HookKind::Moved, t, Some(n)),
            delivery(HookKind::Renamed, t, Some(n)),
        );
        h.enqueue(first.clone()).await;
        h.enqueue(second.clone()).await;
        let r = Arc::new(Recorder::default());
        r.plan(
            t,
            first.delivery_id,
            vec![DeliveryOutcome::Refused {
                error: "404 not_found".into(),
            }],
        );
        let round = worker(h, &r).run_once(100).await.unwrap();
        assert_eq!((round.refused, round.delivered), (1, 1));
        let st = s.delivery(t, first.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_some());
        assert_eq!(st.last_error.as_deref(), Some("404 not_found"));
        assert_eq!(r.delivered(), vec![(t, second.delivery_id)]);
    }

    /// The tenant hooks of a tenant have their own queue, apart from the nodes and from other
    /// tenants.
    async fn tenant_hooks_have_their_own_queue(h: &dyn Harness) {
        let s = h.store();
        let (a, b) = (h.tenant().await, h.tenant().await);
        let export = delivery(HookKind::TenantExported, a, None);
        let delete = delivery(HookKind::TenantDeleted, a, None);
        let node_hook = delivery(HookKind::Moved, a, Some(NodeId::new()));
        let theirs = delivery(HookKind::TenantExported, b, None);
        for d in [&export, &delete, &node_hook, &theirs] {
            let (written, seq) = h.enqueue(d.clone()).await;
            assert!(written);
            assert_eq!(seq.is_none(), d.hook.hook.is_tenant_hook());
        }
        let r = Arc::new(Recorder::default());
        r.plan(a, export.delivery_id, vec![retry_in_an_hour()]);
        let w = worker(h, &r);
        w.run_once(100).await.unwrap();
        let got: HashSet<(TenantId, DeliveryId)> = r.delivered().into_iter().collect();
        assert_eq!(
            got,
            HashSet::from([(a, node_hook.delivery_id), (b, theirs.delivery_id)]),
            "a waiting tenant hook blocks only the later tenant hooks of its tenant"
        );
        let st = s.delivery(a, delete.delivery_id).await.unwrap().unwrap();
        assert_eq!((st.attempts, st.node_id, st.seq), (0, None, None));
        s.retry_now(a, export.delivery_id).await.unwrap();
        w.run_once(100).await.unwrap();
        let log = r.delivered();
        assert_eq!(
            &log[2..],
            &[(a, export.delivery_id), (a, delete.delivery_id)]
        );
    }

    /// Deliveries are keyed by (tenant, delivery): the same ID twice in a tenant is written
    /// once, and the same ID in another tenant is another delivery that gives nothing of the
    /// first.
    async fn deliveries_are_keyed_by_tenant(h: &dyn Harness) {
        let s = h.store();
        let (a, b, c) = (h.tenant().await, h.tenant().await, h.tenant().await);
        let (na, nb) = (NodeId::new(), NodeId::new());
        let mine = delivery(HookKind::Moved, a, Some(na));
        assert!(h.enqueue(mine.clone()).await.0);
        assert!(
            !h.enqueue(mine.clone()).await.0,
            "the same delivery is written once"
        );
        let mut theirs = delivery(HookKind::Trashed, b, Some(nb));
        theirs.delivery_id = mine.delivery_id;
        assert!(
            h.enqueue(theirs.clone()).await.0,
            "another tenant, another delivery"
        );

        let st = s.delivery(a, mine.delivery_id).await.unwrap().unwrap();
        assert_eq!(
            (st.tenant_id, st.node_id, st.hook),
            (a, Some(na), HookKind::Moved)
        );
        let st = s.delivery(b, mine.delivery_id).await.unwrap().unwrap();
        assert_eq!(
            (st.tenant_id, st.node_id, st.hook),
            (b, Some(nb), HookKind::Trashed)
        );
        assert!(s.delivery(c, mine.delivery_id).await.unwrap().is_none());

        let r = Arc::new(Recorder::default());
        let round = worker(h, &r).run_once(100).await.unwrap();
        assert_eq!(round.delivered, 2);
        let mut got = r.delivered();
        got.sort();
        let mut want = vec![(a, mine.delivery_id), (b, mine.delivery_id)];
        want.sort();
        assert_eq!(got, want, "each tenant's delivery once");
        assert!(
            s.delivery(a, mine.delivery_id)
                .await
                .unwrap()
                .unwrap()
                .delivered_at
                .is_some()
        );
        assert!(
            s.delivery(b, mine.delivery_id)
                .await
                .unwrap()
                .unwrap()
                .delivered_at
                .is_some()
        );
        // Retry now in another tenant does not touch the delivery.
        let mut later = delivery(HookKind::Moved, a, Some(na));
        later.delivery_id = DeliveryId::new();
        h.enqueue(later.clone()).await;
        let r2 = Arc::new(Recorder::default());
        r2.plan(a, later.delivery_id, vec![retry_in_an_hour()]);
        worker(h, &r2).run_once(100).await.unwrap();
        assert!(!s.retry_now(b, later.delivery_id).await.unwrap());
        assert!(s.delivery(b, later.delivery_id).await.unwrap().is_none());
    }

    /// Several workers at the same time: every delivery once, each queue in order, never two
    /// deliveries of one queue at a time.
    async fn workers_never_deliver_one_row_twice(h: &dyn Harness) {
        let tenants = [h.tenant().await, h.tenant().await];
        let mut all = Vec::new();
        for t in tenants {
            let nodes = [NodeId::new(), NodeId::new(), NodeId::new()];
            for _ in 0..4 {
                for n in nodes {
                    let d = delivery(HookKind::Moved, t, Some(n));
                    h.enqueue(d.clone()).await;
                    all.push((t, d.delivery_id));
                }
            }
            for _ in 0..2 {
                let d = delivery(HookKind::TenantExported, t, None);
                h.enqueue(d.clone()).await;
                all.push((t, d.delivery_id));
            }
        }
        let r = Arc::new(Recorder::with_delay(Duration::from_millis(3)));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let w = worker(h, &r);
            tasks.push(tokio::spawn(async move {
                let mut n = 0;
                loop {
                    let round = w.run_once(5).await.unwrap();
                    n += round.delivered;
                    if round.delivered == 0 {
                        return n;
                    }
                }
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        // A worker may stop while another holds the last rows; finish them.
        worker(h, &r).run_once(1000).await.unwrap();
        let log = r.log.lock().unwrap().clone();
        let mut got: Vec<(TenantId, DeliveryId)> =
            log.iter().map(|(t, d, _, _)| (*t, *d)).collect();
        got.sort();
        all.sort();
        assert_eq!(got, all, "every delivery exactly once");
        assert!(
            !r.overlap.load(Ordering::SeqCst),
            "two deliveries of one queue at a time"
        );
        let mut last: HashMap<(TenantId, Option<NodeId>), (i64, DeliveryId)> = HashMap::new();
        for (t, d, n, seq) in log {
            let key = (seq.unwrap_or(0), d);
            if let Some(prev) = last.insert((t, n), key) {
                assert!(prev < key, "queue {n:?} went out of order");
            }
        }
    }

    /// The worker delivers through the registry; `last_error` holds a status and a code, never
    /// a value.
    async fn the_worker_delivers_through_the_registry(h: &dyn Harness) {
        let s = h.store();
        let platform = Arc::new(StoreReports::new(
            s.clone(),
            Arc::new(MemoryPlatform::new()),
        ));
        let provider = Arc::new(MemoryProvider::new(platform));
        let mut registry = ProviderRegistry::new();
        registry.register(provider.clone()).unwrap();
        let w = DeliveryWorker::new(
            s.clone(),
            Arc::new(registry),
            Backoff {
                first: HOUR,
                max: HOUR,
            },
        );
        let t = h.tenant().await;
        let (node, v1) = node_with_row(h, t).await;
        let created = provider
            .create_typed_node(
                DeliveryId::new(),
                CreateTypedNodeRequest {
                    tenant_id: t,
                    node_id: node,
                    parent_id: None,
                    type_name: TYPE.into(),
                    version_id: v1,
                    manifest: serde_json::json!({ "title": "A" }),
                    source: Source::Empty,
                    by: person().into(),
                },
            )
            .await
            .unwrap();
        s.report(t, created.body()).await.unwrap();

        // trashed: the provider suspends the node and reports into the store.
        let trash = delivery(HookKind::Trashed, t, Some(node));
        h.enqueue(trash.clone()).await;
        // moved of a node the provider does not know: 404, refused for good.
        let unknown = NodeId::new();
        let lost = delivery(HookKind::Moved, t, Some(unknown));
        h.enqueue(lost.clone()).await;
        // A provider that is not registered: retried.
        let mut nobody = delivery(HookKind::Moved, t, Some(NodeId::new()));
        nobody.provider = "no.such".into();
        h.enqueue(nobody.clone()).await;

        let round = w.run_once(100).await.unwrap();
        assert_eq!(
            (round.delivered, round.refused, round.retried),
            (1, 1, 1),
            "{round:?}"
        );
        assert_eq!(
            provider.get_typed_node_status(t, node).await.unwrap().state,
            ProviderState::Suspended
        );
        let row = s.get(t, node).await.unwrap().unwrap();
        assert_eq!(
            row.state,
            ProviderState::Suspended,
            "the report reached the store"
        );
        let st = s.delivery(t, lost.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_some());
        assert_eq!(st.last_error.as_deref(), Some("404 not_found"));
        let st = s.delivery(t, nobody.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_none());
        assert_eq!(st.last_error.as_deref(), Some("provider_not_registered"));
        assert!(st.next_attempt_at > crate::now() + Duration::from_secs(1800));

        // A provider error's message never reaches last_error.
        let marker = format!("personal{}", Uuid::now_v7().simple());
        let r = Arc::new(Recorder::default());
        let leaky = delivery(HookKind::Moved, t, Some(NodeId::new()));
        h.enqueue(leaky.clone()).await;
        r.plan(
            t,
            leaky.delivery_id,
            vec![outcome_of(
                &Error::Internal(marker.clone()),
                HookKind::Moved,
                1,
                &Backoff::default(),
            )],
        );
        worker(h, &r).run_once(100).await.unwrap();
        let st = s.delivery(t, leaky.delivery_id).await.unwrap().unwrap();
        assert_eq!(st.last_error.as_deref(), Some("500 internal"));
        assert!(!format!("{st:?}").contains(&marker));
    }

    /// A provider that answers every hook with `422` and delegates the rest to the memory
    /// provider: it breaks the contract for the hooks that delete data.
    struct RefusesHooks(MemoryProvider);

    #[async_trait]
    impl Provider for RefusesHooks {
        fn descriptor(&self) -> ProviderDescriptor {
            self.0.descriptor()
        }
        async fn validate_manifest(
            &self,
            delivery: DeliveryId,
            req: ValidateRequest,
        ) -> Result<ValidationResult> {
            self.0.validate_manifest(delivery, req).await
        }
        async fn create_typed_node(
            &self,
            delivery: DeliveryId,
            req: CreateTypedNodeRequest,
        ) -> Result<Reply<ProviderStatus>> {
            self.0.create_typed_node(delivery, req).await
        }
        async fn apply_manifest(
            &self,
            delivery: DeliveryId,
            node: NodeId,
            req: ApplyManifestRequest,
        ) -> Result<Reply<ProviderStatus>> {
            self.0.apply_manifest(delivery, node, req).await
        }
        async fn get_typed_node_status(
            &self,
            tenant: TenantId,
            node: NodeId,
        ) -> Result<ProviderStatus> {
            self.0.get_typed_node_status(tenant, node).await
        }
        async fn deliver_hook(
            &self,
            _delivery: DeliveryId,
            _hook: HookDelivery,
        ) -> Result<Reply<HookResult>> {
            Err(invalid("the hook does not validate", "a test provider"))
        }
        async fn list_provider_versions(
            &self,
            tenant: TenantId,
            node: NodeId,
            page: PageRequest,
        ) -> Result<ProviderVersionPage> {
            self.0.list_provider_versions(tenant, node, page).await
        }
        async fn restore_provider_version(
            &self,
            delivery: DeliveryId,
            node: NodeId,
            req: RestoreRequest,
        ) -> Result<ProviderStatus> {
            self.0.restore_provider_version(delivery, node, req).await
        }
        async fn export_typed_node(
            &self,
            delivery: DeliveryId,
            node: NodeId,
            req: ExportRequest,
        ) -> Result<ProviderStatus> {
            self.0.export_typed_node(delivery, node, req).await
        }
    }

    /// `purged` and `tenant_deleted` must succeed eventually: a final `4xx` does not end them,
    /// it is retried with the backoff. Another hook with the same error is refused.
    async fn a_delete_hook_is_retried_after_a_4xx(h: &dyn Harness) {
        let s = h.store();
        let platform = Arc::new(StoreReports::new(
            s.clone(),
            Arc::new(MemoryPlatform::new()),
        ));
        let mut registry = ProviderRegistry::new();
        registry
            .register(Arc::new(RefusesHooks(MemoryProvider::new(platform))))
            .unwrap();
        let w = DeliveryWorker::new(
            s.clone(),
            Arc::new(registry),
            Backoff {
                first: HOUR,
                max: HOUR,
            },
        );
        let t = h.tenant().await;
        let purged = delivery(HookKind::Purged, t, Some(NodeId::new()));
        h.enqueue(purged.clone()).await;
        let moved = delivery(HookKind::Moved, t, Some(NodeId::new()));
        h.enqueue(moved.clone()).await;
        let gone = delivery(HookKind::TenantDeleted, t, None);
        h.enqueue(gone.clone()).await;

        let round = w.run_once(100).await.unwrap();
        assert_eq!(
            (round.delivered, round.refused, round.retried),
            (0, 1, 2),
            "{round:?}"
        );
        for d in [&purged, &gone] {
            let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
            assert!(
                st.delivered_at.is_none(),
                "{:?} is still due later",
                st.hook
            );
            assert_eq!(st.attempts, 1);
            assert_eq!(st.last_error.as_deref(), Some("422 validation_failed"));
            assert!(st.next_attempt_at > crate::now() + Duration::from_secs(1800));
        }
        let st = s.delivery(t, moved.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_some(), "moved is refused for good");
        assert_eq!(st.attempts, 1);
        assert_eq!(st.last_error.as_deref(), Some("422 validation_failed"));

        // Nothing is due now; "retry now" sends the delete again, and it is still retried.
        assert_eq!(w.run_once(100).await.unwrap(), Round::default());
        assert!(s.retry_now(t, purged.delivery_id).await.unwrap());
        let round = w.run_once(100).await.unwrap();
        assert_eq!((round.retried, round.refused), (1, 0), "{round:?}");
        let st = s.delivery(t, purged.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_none());
        assert_eq!(st.attempts, 2);
    }

    /// Card P-3: a copy's content comes with its `copied` hook. The store knows the target of a
    /// `copied` delivery per tenant, and the reconciler never sends `createTypedNode` (an empty
    /// node) for a copy that the provider does not know; a node that is no copy is created
    /// again as before.
    async fn copies_are_never_created_again(h: &dyn Harness) {
        let s = h.store();
        let platform = Arc::new(StoreReports::new(
            s.clone(),
            Arc::new(MemoryPlatform::new()),
        ));
        let provider = Arc::new(MemoryProvider::new(platform));
        let mut registry = ProviderRegistry::new();
        registry.register(provider.clone()).unwrap();
        let rec = Reconciler::new(s.clone(), Arc::new(registry)).settled(Duration::ZERO);
        let (a, b) = (h.tenant().await, h.tenant().await);
        let (source, _) = node_with_row(h, a).await;
        let (target, _) = node_with_row(h, a).await;
        let (lost, _) = node_with_row(h, a).await;
        let mut copied = delivery(HookKind::Copied, a, Some(source));
        copied.hook.target_node_id = Some(target);
        let (written, _) = h.enqueue(copied).await;
        assert!(written);
        assert!(s.is_copy_target(a, target).await.unwrap());
        assert!(!s.is_copy_target(a, source).await.unwrap());
        assert!(!s.is_copy_target(a, lost).await.unwrap());
        assert!(!s.is_copy_target(b, target).await.unwrap());
        // The last trash (card PUBLISH-2).
        let hour = time::Duration::hours(1);
        let (before, after) = (crate::now() - hour, crate::now() + hour);
        assert_eq!(s.last_trash(a, source).await.unwrap(), 0);
        let (_, first) = h
            .enqueue(delivery(HookKind::Trashed, a, Some(source)))
            .await;
        let (_, second) = h
            .enqueue(delivery(HookKind::Trashed, a, Some(source)))
            .await;
        assert!(second > first);
        assert_eq!(Some(s.last_trash(a, source).await.unwrap()), second);
        assert_eq!(s.last_trash(a, target).await.unwrap(), 0);
        assert_eq!(s.last_trash(b, source).await.unwrap(), 0);
        assert_eq!(s.last_restore_at(a, source).await.unwrap(), None);
        h.enqueue(delivery(HookKind::Restored, a, Some(source)))
            .await;
        let back = s.last_restore_at(a, source).await.unwrap().unwrap();
        assert!(before < back && back < after);
        assert_eq!(s.last_restore_at(a, target).await.unwrap(), None);
        assert_eq!(s.last_restore_at(b, source).await.unwrap(), None);
        let round = rec.run_once().await.unwrap();
        // `lost` (no copy) is created again; `target` waits for its hook; `source` too was
        // never made by this provider, and is no copy target: created again.
        assert_eq!(round.created, 2, "{round:?}");
        assert!(round.errors >= 1, "{round:?}");
        assert!(
            provider.get_typed_node_status(a, target).await.is_err(),
            "the copy got an empty node from createTypedNode"
        );
    }

    /// The platform, with another report that comes first `races` times.
    struct Raced {
        inner: StoreReports,
        typed: Arc<dyn TypedNodeStore>,
        races: std::sync::atomic::AtomicUsize,
        /// What the other report says.
        other: ProviderState,
    }

    #[async_trait]
    impl PlatformApi for Raced {
        async fn report_status(&self, r: StatusReport) -> Result<()> {
            if self
                .races
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                let mut first = r.status.clone();
                first.state = self.other;
                let stored = self.typed.report(r.tenant_id, &first).await.unwrap();
                assert_eq!(stored, ReportOutcome::Stored);
            }
            self.inner.report_status(r).await
        }
        async fn check_access(&self, req: CheckRequest) -> Result<CheckResult> {
            self.inner.check_access(req).await
        }
        async fn write_upload(
            &self,
            tenant: TenantId,
            upload: &UploadTarget,
            bytes: Vec<u8>,
        ) -> Result<NodeId> {
            self.inner.write_upload(tenant, upload, bytes).await
        }
    }

    /// Card PROVSAFE: a report of an in-process provider goes on from the stored generation,
    /// however far ahead it is. Another report that comes first is no success: the row is read and
    /// decided again, and an end to that is an error that may be tried again.
    async fn the_next_report_goes_on_from_the_stored_one(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let (node, v1) = node_with_row(h, t).await;
        let raced = |races: usize| Raced {
            inner: StoreReports::new(s.clone(), Arc::new(MemoryPlatform::new())),
            typed: s.clone(),
            races: races.into(),
            other: ProviderState::Degraded,
        };
        let ready = |_: &TypedNodeRow| Some(status(node, ProviderState::Ready, 0, Some(v1)));
        let row = async || s.get(t, node).await.unwrap().unwrap();

        assert!(report_next(&*s, &raced(0), t, node, &ready).await.unwrap());
        assert_eq!(
            (row().await.generation, row().await.state),
            (1, ProviderState::Ready)
        );
        // The clock of the previous release, years ahead.
        let ahead = (crate::now().unix_timestamp() + 100_000_000) * 1_000_000;
        s.report(t, &status(node, ProviderState::Suspended, ahead, Some(v1)))
            .await
            .unwrap();
        assert!(report_next(&*s, &raced(0), t, node, &ready).await.unwrap());
        assert_eq!(
            (row().await.generation, row().await.state),
            (ahead + 1, ProviderState::Ready)
        );
        // Two reports come first: this one is stored after them.
        assert!(report_next(&*s, &raced(2), t, node, &ready).await.unwrap());
        assert_eq!(
            (row().await.generation, row().await.state),
            (ahead + 4, ProviderState::Ready)
        );
        // What came first can make the report needless.
        let unless = |r: &TypedNodeRow| {
            (r.state != ProviderState::Degraded)
                .then(|| status(node, ProviderState::Ready, 0, Some(v1)))
        };
        assert!(!report_next(&*s, &raced(1), t, node, &unless).await.unwrap());
        assert_eq!(row().await.state, ProviderState::Degraded);
        let e = report_next(&*s, &raced(usize::MAX), t, node, &ready).await;
        assert!(
            matches!(&e, Err(Error::Api(a)) if a.code == ErrorCode::Unavailable),
            "{e:?}"
        );
        assert_eq!(row().await.state, ProviderState::Degraded);
        let nobody = report_next(&*s, &raced(0), t, NodeId::new(), &ready).await;
        assert!(matches!(nobody, Err(Error::Api(a)) if a.code == ErrorCode::NotFound));

        // What a provider has applied does not change the state that a hook gave the node.
        for (state, want) in [
            (ProviderState::Suspended, ProviderState::Suspended),
            (ProviderState::Degraded, ProviderState::Ready),
        ] {
            let mut r = row().await;
            r.state = state;
            r.reason = Some("trashed".into());
            r.message = Some("in the trash".into());
            r.detail = serde_json::Map::from_iter([("copy_of".into(), serde_json::json!(node))]);
            let s = applied(node, v1, Some(&r));
            assert_eq!((s.state, s.generation), (want, r.generation + 1));
            let kept = want == ProviderState::Suspended;
            assert_eq!(s.reason.is_some(), kept);
            assert_eq!(s.message.is_some(), kept);
            assert_eq!(s.detail, kept.then(|| r.detail.clone()));
        }

        // The answer of a create counts for a node without a report only.
        let made = |n| status(n, ProviderState::Ready, 7, None);
        assert!(!report_first(&*s, &raced(0), t, &made(node)).await.unwrap());
        assert_eq!(row().await.state, ProviderState::Degraded);
        let (fresh, _) = node_with_row(h, t).await;
        assert!(report_first(&*s, &raced(0), t, &made(fresh)).await.unwrap());
        assert_eq!(s.get(t, fresh).await.unwrap().unwrap().generation, 1);
    }

    /// Card PROVSAFE: the provider ended its part of a purge while something still refers to the
    /// node. The purge is not done: it comes again, holds the later hooks of the node, and ends once
    /// nothing refers to it.
    async fn a_purge_that_cannot_end_comes_again(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let (node, _) = node_with_row(h, t).await;
        h.refer(t, node, true).await;
        let purged = delivery(HookKind::Purged, t, Some(node));
        h.enqueue(purged.clone()).await;
        let later = delivery(HookKind::Moved, t, Some(node));
        h.enqueue(later.clone()).await;
        let r = Arc::new(Recorder::default());
        let w = worker(h, &r);
        for attempts in 1..=2 {
            s.retry_now(t, purged.delivery_id).await.unwrap();
            let round = w.run_once(100).await.unwrap();
            assert_eq!((round.retried, round.delivered), (1, 0), "{round:?}");
            let st = s.delivery(t, purged.delivery_id).await.unwrap().unwrap();
            assert_eq!(st.delivered_at, None);
            assert_eq!(st.attempts, attempts);
            assert_eq!(st.last_error.as_deref(), Some(TOMBSTONE_REFERENCED));
            assert!(st.next_attempt_at > crate::now());
            assert!(h.kept(t, node).await);
            let held = s.delivery(t, later.delivery_id).await.unwrap().unwrap();
            assert_eq!((held.attempts, held.delivered_at), (0, None));
        }
        h.refer(t, node, false).await;
        assert!(s.retry_now(t, purged.delivery_id).await.unwrap());
        assert_eq!(w.run_once(100).await.unwrap().delivered, 2);
        let st = s.delivery(t, purged.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_some());
        assert_eq!(st.last_error, None);
        assert!(!h.kept(t, node).await);
    }

    /// A [`Deliver`] that takes `slow` for each hook of the tenants in `of`, and notes the order.
    struct Slow {
        of: Vec<TenantId>,
        slow: Duration,
        done: Mutex<Vec<TenantId>>,
    }

    #[async_trait]
    impl Deliver for Slow {
        async fn deliver(&self, d: &PendingDelivery) -> DeliveryOutcome {
            if self.of.contains(&d.tenant_id) {
                tokio::time::sleep(self.slow).await;
            }
            self.done.lock().unwrap().push(d.tenant_id);
            DeliveryOutcome::Delivered
        }
    }

    /// Card PROVSAFE: spaces whose hooks take long, as many as have a turn at a time, hold up the
    /// hooks of another space for one turn at most, and still get all of theirs.
    async fn a_slow_space_does_not_hold_up_the_others(h: &dyn Harness) {
        use crate::providers::deliveries::{TENANTS_AT_ONCE, TURN_LIMIT};
        let each = 2 * TURN_LIMIT + 1;
        let mut of = Vec::new();
        for _ in 0..TENANTS_AT_ONCE {
            of.push(h.tenant().await);
        }
        for t in &of {
            for _ in 0..each {
                h.enqueue(delivery(HookKind::Moved, *t, Some(NodeId::new())))
                    .await;
            }
        }
        let quick = h.tenant().await;
        h.enqueue(delivery(HookKind::Moved, quick, Some(NodeId::new())))
            .await;
        let slow = Arc::new(Slow {
            of: of.clone(),
            slow: Duration::from_millis(10),
            done: Mutex::default(),
        });
        let s = h.store();
        assert_eq!(
            s.due_tenants(100).await.unwrap(),
            [of.clone(), vec![quick]].concat()
        );
        assert_eq!(s.due_tenants(1).await.unwrap(), of[..1]);
        let round = DeliveryWorker::with_deliver(s.clone(), slow.clone())
            .run_once(1000)
            .await
            .unwrap();
        assert_eq!(round.delivered, each * TENANTS_AT_ONCE + 1);
        let done = slow.done.lock().unwrap().clone();
        let at = done.iter().position(|t| *t == quick).unwrap();
        assert!(at <= TURN_LIMIT * TENANTS_AT_ONCE, "after {at} others");
        assert_eq!(s.due_tenants(100).await.unwrap(), []);
        // The limit of a round holds over all spaces.
        for t in [of[0], quick] {
            for _ in 0..3 {
                h.enqueue(delivery(HookKind::Moved, t, Some(NodeId::new())))
                    .await;
            }
        }
        let w = DeliveryWorker::with_deliver(s.clone(), slow.clone());
        assert_eq!(w.run_once(4).await.unwrap().delivered, 4);
        assert_eq!(w.run_once(4).await.unwrap().delivered, 2);
    }

    /// Card PROVSAFE: spaces with more due hooks than a round delivers do not take the next round too: the
    /// space that had no turn comes first.
    async fn the_next_round_goes_on_with_the_others(h: &dyn Harness) {
        use crate::providers::deliveries::{TENANTS_AT_ONCE, TURN_LIMIT};
        let round = TURN_LIMIT * TENANTS_AT_ONCE;
        for _ in 0..TENANTS_AT_ONCE {
            let t = h.tenant().await;
            for _ in 0..3 * TURN_LIMIT {
                h.enqueue(delivery(HookKind::Moved, t, Some(NodeId::new())))
                    .await;
            }
        }
        let quick = h.tenant().await;
        h.enqueue(delivery(HookKind::Moved, quick, Some(NodeId::new())))
            .await;
        let r = Arc::new(Slow {
            of: Vec::new(),
            slow: Duration::ZERO,
            done: Mutex::default(),
        });
        let w = DeliveryWorker::with_deliver(h.store(), r.clone());
        for _ in 0..2 {
            assert_eq!(w.run_once(round).await.unwrap().delivered, round);
        }
        assert!(r.done.lock().unwrap().contains(&quick));
    }

    /// Card PROVSAFE: what waits, for the alarm: a delete hook that is late, and a hook that was
    /// tried often.
    async fn what_waits_is_counted(h: &dyn Harness) {
        let s = h.store();
        assert_eq!(s.waiting().await.unwrap(), WaitingHooks::default());
        let t = h.tenant().await;
        let mut ids = HashMap::new();
        for kind in [HookKind::Purged, HookKind::Moved, HookKind::TenantDeleted] {
            let node = (!kind.is_tenant_hook()).then(NodeId::new);
            let d = delivery(kind, t, node);
            h.enqueue(d.clone()).await;
            ids.insert(hook_name(kind), d.delivery_id);
        }
        let w = s.waiting().await.unwrap();
        assert_eq!(
            (w.waiting, w.late_deletes, w.tried_often),
            (3, 0, 0),
            "{w:?}"
        );
        assert!(w.oldest_delete_seconds < 60.0);
        for id in ids.values() {
            h.age(t, *id, DELETE_LATE + HOUR).await;
        }
        let w = s.waiting().await.unwrap();
        assert_eq!(
            (w.waiting, w.late_deletes),
            (3, 2),
            "a moved is never late: {w:?}"
        );
        assert!((7200.0..7300.0).contains(&w.oldest_delete_seconds), "{w:?}");
        let r = Arc::new(Recorder::default());
        let moved = ids[hook_name(HookKind::Moved)];
        r.plan(t, moved, vec![retry_in_an_hour(); TRIED_OFTEN as usize]);
        for n in 1..=TRIED_OFTEN {
            s.retry_now(t, moved).await.unwrap();
            worker(h, &r).run_once(100).await.unwrap();
            let w = s.waiting().await.unwrap();
            assert_eq!(w.max_attempts, n);
            assert_eq!(w.tried_often, i64::from(n == TRIED_OFTEN));
            assert_eq!((w.waiting, w.late_deletes), (1, 0));
        }
    }

    macro_rules! suite {
        ($($case:ident),* $(,)?) => {
            mod memory_runs {
                $(
                    #[tokio::test]
                    async fn $case() {
                        super::$case(&super::MemHarness::default()).await;
                    }
                )*
            }
            mod postgres_runs {
                $(
                    #[sqlx::test(migrations = "../../migrations")]
                    async fn $case(pool: sqlx::PgPool) {
                        super::$case(&super::PgHarness::new(pool).await).await;
                    }
                )*
            }
        };
    }

    suite!(
        typed_rows_are_kept_per_tenant,
        an_older_generation_is_ignored,
        reconcile_candidates_follow_the_index,
        the_reconciler_applies_the_newest_version,
        a_failed_delivery_is_retried_in_seq_order,
        a_refused_delivery_ends_and_the_queue_goes_on,
        tenant_hooks_have_their_own_queue,
        deliveries_are_keyed_by_tenant,
        workers_never_deliver_one_row_twice,
        the_worker_delivers_through_the_registry,
        a_delete_hook_is_retried_after_a_4xx,
        copies_are_never_created_again,
        the_next_report_goes_on_from_the_stored_one,
        a_purge_that_cannot_end_comes_again,
        a_slow_space_does_not_hold_up_the_others,
        the_next_round_goes_on_with_the_others,
        what_waits_is_counted,
    );

    // -------------------------------------------------------------- re-review-P-2 cases
    // The hostile cases of the re-review of P-2 (H1 to H7 of `re-review-p2.md`) and the cases
    // of its follow-ups F-1 and F-2.

    #[derive(Clone)]
    enum Step {
        Fail(fn() -> Error),
        Panic,
    }

    /// A provider whose deliver_hook follows a script; an empty script delegates to memory.
    struct Scripted {
        inner: MemoryProvider,
        script: Mutex<std::collections::VecDeque<Step>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Scripted {
        fn new(inner: MemoryProvider, steps: Vec<Step>) -> Self {
            Self {
                inner,
                script: Mutex::new(steps.into()),
                calls: Default::default(),
            }
        }
    }

    #[async_trait]
    impl Provider for Scripted {
        fn descriptor(&self) -> ProviderDescriptor {
            self.inner.descriptor()
        }
        async fn validate_manifest(
            &self,
            d: DeliveryId,
            r: ValidateRequest,
        ) -> Result<ValidationResult> {
            self.inner.validate_manifest(d, r).await
        }
        async fn create_typed_node(
            &self,
            d: DeliveryId,
            r: CreateTypedNodeRequest,
        ) -> Result<Reply<ProviderStatus>> {
            self.inner.create_typed_node(d, r).await
        }
        async fn apply_manifest(
            &self,
            d: DeliveryId,
            n: NodeId,
            r: ApplyManifestRequest,
        ) -> Result<Reply<ProviderStatus>> {
            self.inner.apply_manifest(d, n, r).await
        }
        async fn get_typed_node_status(&self, t: TenantId, n: NodeId) -> Result<ProviderStatus> {
            self.inner.get_typed_node_status(t, n).await
        }
        async fn deliver_hook(&self, d: DeliveryId, h: HookDelivery) -> Result<Reply<HookResult>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let step = self.script.lock().unwrap().pop_front();
            match step {
                Some(Step::Fail(f)) => Err(f()),
                Some(Step::Panic) => panic!("hostile provider panics"),
                None => self.inner.deliver_hook(d, h).await,
            }
        }
        async fn list_provider_versions(
            &self,
            t: TenantId,
            n: NodeId,
            p: PageRequest,
        ) -> Result<ProviderVersionPage> {
            self.inner.list_provider_versions(t, n, p).await
        }
        async fn restore_provider_version(
            &self,
            d: DeliveryId,
            n: NodeId,
            r: RestoreRequest,
        ) -> Result<ProviderStatus> {
            self.inner.restore_provider_version(d, n, r).await
        }
        async fn export_typed_node(
            &self,
            d: DeliveryId,
            n: NodeId,
            r: ExportRequest,
        ) -> Result<ProviderStatus> {
            self.inner.export_typed_node(d, n, r).await
        }
    }

    fn scripted_worker(h: &dyn Harness, steps: Vec<Step>) -> (DeliveryWorker, Arc<Scripted>) {
        let s = h.store();
        let platform = Arc::new(StoreReports::new(
            s.clone(),
            Arc::new(MemoryPlatform::new()),
        ));
        let p = Arc::new(Scripted::new(MemoryProvider::new(platform), steps));
        let mut registry = ProviderRegistry::new();
        registry.register(p.clone()).unwrap();
        (
            DeliveryWorker::new(
                s,
                Arc::new(registry),
                Backoff {
                    first: HOUR,
                    max: HOUR,
                },
            ),
            p,
        )
    }

    /// Every error the platform knows, as a provider error.
    fn all_errors() -> Vec<fn() -> Error> {
        macro_rules! e {
            ($($c:ident),*) => { vec![$(|| Error::api(ErrorCode::$c, "hostile \"quoted\" value")),*] };
        }
        let mut v: Vec<fn() -> Error> = e!(
            BadRequest,
            ValidationFailed,
            Unauthenticated,
            TokenExpired,
            PermissionDenied,
            ScopeExceeded,
            UserRequired,
            NotFound,
            Conflict,
            NameTaken,
            VersionMismatch,
            IdempotencyKeyReused,
            PreconditionFailed,
            PayloadTooLarge,
            RangeNotSatisfiable,
            CursorExpired,
            QuotaExceeded,
            PlanLimitReached,
            RateLimited,
            AgentDisabled,
            ChunkMissing,
            HashMismatch,
            DatabaseNotReady,
            QueryFailed,
            ReadOnlyQuery,
            StatementTimeout,
            WriteGrantRequired,
            MigrationFailed,
            DatabaseTooLarge,
            StatementNotAllowed,
            ClassReadRequired,
            WorkspaceLimitReached,
            NotImplemented,
            Internal,
            Unavailable
        );
        v.push(|| Error::Internal("boom".into()));
        v.push(|| Error::Database(sqlx::Error::PoolTimedOut));
        v
    }

    /// H1: a purged and a tenant_deleted get every error the platform knows, one after the
    /// other, with "retry now" between rounds. They never end; the first 2xx ends them.
    async fn rrp2_every_error_keeps_a_delete_due(h: &dyn Harness) {
        assert_eq!(
            all_errors().len(),
            ErrorCode::ALL.len() + 2,
            "the list covers ErrorCode::ALL"
        );
        let s = h.store();
        let t = h.tenant().await;
        let purged = delivery(HookKind::Purged, t, Some(NodeId::new()));
        let gone = delivery(HookKind::TenantDeleted, t, None);
        h.enqueue(purged.clone()).await;
        h.enqueue(gone.clone()).await;
        // Each error twice in a row (once per delivery), in order.
        let steps: Vec<Step> = all_errors()
            .into_iter()
            .flat_map(|f| [Step::Fail(f), Step::Fail(f)])
            .collect();
        let n = all_errors().len();
        let (w, p) = scripted_worker(h, steps);
        for i in 0..n {
            let round = w.run_once(100).await.unwrap();
            assert_eq!(
                (round.delivered, round.refused, round.retried),
                (0, 0, 2),
                "error {i}: {round:?}"
            );
            for d in [&purged, &gone] {
                let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
                assert!(st.delivered_at.is_none(), "error {i}: {:?} ended", st.hook);
                assert_eq!(st.attempts as usize, i + 1);
                let le = st.last_error.clone().unwrap();
                assert!(!le.contains("hostile") && !le.contains("boom"), "{le}");
                assert!(s.retry_now(t, d.delivery_id).await.unwrap());
            }
        }
        // Script empty: the memory provider answers 2xx.
        let round = w.run_once(100).await.unwrap();
        assert_eq!(
            (round.delivered, round.refused, round.retried),
            (2, 0, 0),
            "{round:?}"
        );
        for d in [&purged, &gone] {
            let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
            assert!(st.delivered_at.is_some());
            assert_eq!(st.last_error, None);
            assert_eq!(st.attempts as usize, n + 1);
        }
        assert_eq!(p.calls.load(Ordering::SeqCst), 2 * n + 2);
    }

    /// H2: every non-delete hook IS refused on a final 4xx (the fix did not widen the retry).
    async fn rrp2_other_hooks_still_refused(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        for kind in HookKind::ALL.iter().copied().filter(|k| !must_succeed(*k)) {
            let node = if kind.is_tenant_hook() {
                None
            } else {
                Some(NodeId::new())
            };
            let mut d = delivery(kind, t, node);
            if kind == HookKind::Copied {
                d.hook.target_node_id = Some(NodeId::new());
            }
            h.enqueue(d.clone()).await;
            let (w, _) =
                scripted_worker(h, vec![Step::Fail(|| Error::api(ErrorCode::NotFound, "x"))]);
            let round = w.run_once(1).await.unwrap();
            assert_eq!(round.refused, 1, "{kind:?}: {round:?}");
            let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
            assert!(st.delivered_at.is_some(), "{kind:?}");
        }
    }

    /// H3: a purged behind a refused moved of the same node: the queue goes on to purged, and
    /// purged is not refused; a later hook of the node waits behind it.
    async fn rrp2_purged_in_a_queue(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let n = NodeId::new();
        let moved = delivery(HookKind::Moved, t, Some(n));
        let purged = delivery(HookKind::Purged, t, Some(n));
        let after = delivery(HookKind::Renamed, t, Some(n));
        for d in [&moved, &purged, &after] {
            h.enqueue(d.clone()).await;
        }
        let f: fn() -> Error = || Error::api(ErrorCode::ValidationFailed, "x");
        let (w, p) = scripted_worker(h, vec![Step::Fail(f), Step::Fail(f)]);
        let round = w.run_once(100).await.unwrap();
        assert_eq!(
            (round.delivered, round.refused, round.retried),
            (0, 1, 1),
            "{round:?}"
        );
        assert!(
            s.delivery(t, purged.delivery_id)
                .await
                .unwrap()
                .unwrap()
                .delivered_at
                .is_none()
        );
        let st = s.delivery(t, after.delivery_id).await.unwrap().unwrap();
        assert_eq!(st.attempts, 0, "a later hook waits behind the purged");
        assert_eq!(p.calls.load(Ordering::SeqCst), 2);
    }

    /// H4: an unregistered provider for a purged: retried, never ended.
    async fn rrp2_unregistered_provider(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let mut d = delivery(HookKind::Purged, t, Some(NodeId::new()));
        d.provider = "gone-provider".into();
        h.enqueue(d.clone()).await;
        let (w, _) = scripted_worker(h, vec![]);
        let round = w.run_once(1).await.unwrap();
        assert_eq!(round.retried, 1, "{round:?}");
        let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_none());
        assert_eq!(st.last_error.as_deref(), Some("provider_not_registered"));
    }

    /// H5 (F-2): a provider that panics on purged. The panic is a provider error (`500
    /// internal`): a retry with the backoff, never an end; after "retry now" the purged is
    /// delivered.
    async fn rrp2_panic_keeps_purged(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let d = delivery(HookKind::Purged, t, Some(NodeId::new()));
        h.enqueue(d.clone()).await;
        let (w, p) = scripted_worker(h, vec![Step::Panic]);
        let round = w.run_once(1).await.unwrap();
        assert_eq!(
            (round.delivered, round.refused, round.retried),
            (0, 0, 1),
            "{round:?}"
        );
        let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_none(), "a panic does not end the purged");
        assert_eq!(st.attempts, 1);
        assert_eq!(st.last_error.as_deref(), Some("500 internal"));
        assert!(st.next_attempt_at > crate::now() + Duration::from_secs(1800));
        assert!(s.retry_now(t, d.delivery_id).await.unwrap());
        let round = w.run_once(1).await.unwrap();
        assert_eq!(
            round.delivered, 1,
            "the purged is delivered after the panic: {round:?}"
        );
        assert_eq!(p.calls.load(Ordering::SeqCst), 2);
    }

    /// A [`Deliver`] that panics on its first `panics` calls, then delivers.
    struct PanicsFirst {
        panics: usize,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl PanicsFirst {
        fn new(panics: usize) -> Arc<Self> {
            Arc::new(Self {
                panics,
                calls: Default::default(),
            })
        }
    }

    #[async_trait]
    impl Deliver for PanicsFirst {
        async fn deliver(&self, _: &PendingDelivery) -> DeliveryOutcome {
            if self.calls.fetch_add(1, Ordering::SeqCst) < self.panics {
                panic!("a hostile deliver panics");
            }
            DeliveryOutcome::Delivered
        }
    }

    /// F-2: a panic in the round itself (not in the provider) leaves the delivery due and
    /// unchanged; the memory store does not keep it held. The next round delivers it, without
    /// "retry now".
    async fn a_panic_in_a_round_leaves_the_delivery_due(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let d = delivery(HookKind::Purged, t, Some(NodeId::new()));
        h.enqueue(d.clone()).await;
        let p = PanicsFirst::new(1);
        let w = Arc::new(DeliveryWorker::with_deliver(s.clone(), p.clone()));
        let w2 = w.clone();
        let joined = tokio::spawn(async move { w2.run_once(1).await }).await;
        assert!(joined.is_err(), "the round panicked");
        let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
        assert!(st.delivered_at.is_none(), "a panic does not end the purged");
        assert_eq!(st.attempts, 0, "nothing is recorded for a panic");
        let round = w.run_once(1).await.unwrap();
        assert_eq!(round.delivered, 1, "{round:?}");
        assert_eq!(p.calls.load(Ordering::SeqCst), 2);
    }

    /// F-2: [`DeliveryWorker::run`] goes on after a round that panics, and delivers the
    /// delivery in a later round.
    async fn the_worker_loop_survives_a_panic(h: &dyn Harness) {
        let s = h.store();
        let t = h.tenant().await;
        let d = delivery(HookKind::TenantDeleted, t, None);
        h.enqueue(d.clone()).await;
        let p = PanicsFirst::new(2);
        let w = Arc::new(DeliveryWorker::with_deliver(s.clone(), p.clone()));
        let w2 = w.clone();
        let task = tokio::spawn(async move { w2.run(Duration::from_millis(20)).await });
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
            if st.delivered_at.is_some() {
                assert_eq!(st.attempts, 1, "the panics recorded nothing");
                break;
            }
            assert!(!task.is_finished(), "the worker loop ended");
            assert!(
                std::time::Instant::now() < deadline,
                "not delivered after two panics"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!task.is_finished(), "the worker loop ended");
        task.abort();
        assert_eq!(p.calls.load(Ordering::SeqCst), 3);
    }

    mod rrp2 {
        use super::*;
        suite!(
            rrp2_every_error_keeps_a_delete_due,
            rrp2_other_hooks_still_refused,
            rrp2_purged_in_a_queue,
            rrp2_unregistered_provider,
            rrp2_panic_keeps_purged,
            a_panic_in_a_round_leaves_the_delivery_due,
            the_worker_loop_survives_a_panic,
        );
    }

    async fn pg_rewrite(pool: &PgPool, t: TenantId, d: DeliveryId, q: &'static str) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let r = sqlx::query(q)
            .bind(t)
            .bind(d.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(r.rows_affected(), 1);
        tx.commit().await.unwrap();
    }

    /// The state of a row read by SQL: delivered_at, last_error, attempts, next_attempt_at.
    async fn pg_row(
        pool: &PgPool,
        t: TenantId,
        d: DeliveryId,
    ) -> (Option<OffsetDateTime>, Option<String>, i32, OffsetDateTime) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let row = sqlx::query_as(
            "select delivered_at, last_error, attempts, next_attempt_at from provider_deliveries \
             where tenant_id = $1 and delivery_id = $2",
        )
        .bind(t)
        .bind(d.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        row
    }

    /// H6 (F-1, Postgres): a purged and a tenant_deleted row whose payload no longer reads (a
    /// version skew or a bad backfill). They go by the hook column: retried with the backoff
    /// and `payload_unreadable`, never ended, and the provider is not called. A later hook of
    /// the node waits behind the purged.
    #[sqlx::test(migrations = "../../migrations")]
    async fn rrp2_pg_unreadable_purged_payload(pool: PgPool) {
        let h = PgHarness::new(pool.clone()).await;
        let t = h.tenant().await;
        let node = NodeId::new();
        let purged = delivery(HookKind::Purged, t, Some(node));
        let after = delivery(HookKind::Renamed, t, Some(node));
        let gone = delivery(HookKind::TenantDeleted, t, None);
        for d in [&purged, &after, &gone] {
            h.enqueue(d.clone()).await;
        }
        for d in [&purged, &gone] {
            pg_rewrite(&pool, t, d.delivery_id, "update provider_deliveries set payload = payload - 'by' where tenant_id = $1 and delivery_id = $2").await;
        }
        let (w, p) = scripted_worker(&h, vec![]);
        for _ in 0..2 {
            assert!(
                w.run_once(10).await.is_err(),
                "an unreadable payload is an error"
            );
        }
        assert!(
            w.run_once(10).await.unwrap() == Round::default(),
            "nothing is due"
        );
        for d in [&purged, &gone] {
            let (delivered_at, last_error, attempts, next) = pg_row(&pool, t, d.delivery_id).await;
            assert!(
                delivered_at.is_none(),
                "an unreadable delete hook ended without a 2xx"
            );
            assert_eq!(last_error.as_deref(), Some("payload_unreadable"));
            assert_eq!(attempts, 1);
            assert!(
                next > crate::now() + Duration::from_secs(1800),
                "the backoff"
            );
        }
        let (_, _, attempts, _) = pg_row(&pool, t, after.delivery_id).await;
        assert_eq!(attempts, 0, "a later hook waits behind the purged");
        assert_eq!(p.calls.load(Ordering::SeqCst), 0);

        // A deploy that reads the payload delivers it.
        for d in [&purged, &gone] {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("select set_config('ruum.system', 'on', true)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "update provider_deliveries set payload = payload || jsonb_build_object('by', $3::jsonb), \
                 next_attempt_at = now() where tenant_id = $1 and delivery_id = $2",
            )
            .bind(t)
            .bind(d.delivery_id.0)
            .bind(serde_json::to_value(d.hook.by).unwrap())
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        // The renamed of a node the memory provider does not know is refused (404).
        let round = w.run_once(10).await.unwrap();
        assert_eq!((round.delivered, round.refused), (2, 1), "{round:?}");
    }

    /// F-1 (Postgres): another hook whose payload does not read is still refused for good, so
    /// its queue goes on.
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_unreadable_moved_payload_is_refused(pool: PgPool) {
        let h = PgHarness::new(pool.clone()).await;
        let t = h.tenant().await;
        let node = NodeId::new();
        let moved = delivery(HookKind::Moved, t, Some(node));
        let after = delivery(HookKind::Renamed, t, Some(node));
        for d in [&moved, &after] {
            h.enqueue(d.clone()).await;
        }
        pg_rewrite(&pool, t, moved.delivery_id, "update provider_deliveries set payload = payload - 'by' where tenant_id = $1 and delivery_id = $2").await;
        let (w, p) = scripted_worker(&h, vec![]);
        assert!(w.run_once(10).await.is_err());
        let (delivered_at, last_error, attempts, _) = pg_row(&pool, t, moved.delivery_id).await;
        assert!(delivered_at.is_some(), "refused for good");
        assert_eq!(last_error.as_deref(), Some("payload_unreadable"));
        assert_eq!(attempts, 1);
        // The renamed reaches the provider (it does not know the node: 404, refused).
        let round = w.run_once(10).await.unwrap();
        assert_eq!(round.refused, 1, "the queue goes on: {round:?}");
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
    }

    /// H7 (F-1, Postgres): hook column 'purged' but payload hook 'moved'; the provider answers
    /// 422. The rules go by the column: retried, not refused.
    #[sqlx::test(migrations = "../../migrations")]
    async fn rrp2_pg_column_payload_mismatch(pool: PgPool) {
        let h = PgHarness::new(pool.clone()).await;
        let s = h.store();
        let t = h.tenant().await;
        let d = delivery(HookKind::Purged, t, Some(NodeId::new()));
        h.enqueue(d.clone()).await;
        pg_rewrite(
            &pool,
            t,
            d.delivery_id,
            "update provider_deliveries set payload = jsonb_set(payload, '{hook}', '\"moved\"') where tenant_id = $1 and delivery_id = $2",
        )
        .await;
        let (w, _) = scripted_worker(
            &h,
            vec![Step::Fail(|| Error::api(ErrorCode::ValidationFailed, "x"))],
        );
        let round = w.run_once(1).await.unwrap();
        assert_eq!(round.retried, 1, "{round:?}");
        let st = s.delivery(t, d.delivery_id).await.unwrap().unwrap();
        assert!(
            st.delivered_at.is_none(),
            "H7: column purged, payload moved: refused on 422"
        );
        assert_eq!(st.last_error.as_deref(), Some("422 validation_failed"));
    }

    /// Several workers on several threads (memory): the same rules as above.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn memory_workers_on_threads() {
        workers_never_deliver_one_row_twice(&MemHarness::default()).await;
    }

    #[test]
    fn new_rows_and_deliveries_are_checked() {
        let (t, n, v) = (TenantId::new(), NodeId::new(), VersionId::new());
        assert!(new_row(t, n, v).check().is_ok());
        let mut bad = new_row(t, n, v);
        bad.provider = "Ruum".into();
        assert!(bad.check().is_err());
        let mut bad = new_row(t, n, v);
        bad.type_name = "has-dash".into();
        assert!(bad.check().is_err());

        let mut d = delivery(HookKind::Moved, t, Some(n));
        assert!(d.check().is_err(), "a node hook needs seq");
        d.hook.seq = Some(1);
        assert!(d.check().is_ok());
        let mut tenant_hook = delivery(HookKind::TenantDeleted, t, Some(n));
        assert!(tenant_hook.check().is_err(), "a tenant hook has no node");
        tenant_hook.hook.node_id = None;
        assert!(tenant_hook.check().is_ok());
        let mut copied = delivery(HookKind::Copied, t, Some(n));
        copied.hook.seq = Some(2);
        assert!(copied.check().is_err(), "copied needs a target");
        copied.hook.target_node_id = Some(NodeId::new());
        assert!(copied.check().is_ok());
    }
}
