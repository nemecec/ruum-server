//! The database provider `ruum.database` (design 7.1 and 8.1; `contracts/providers/`): the
//! first-party provider of the node type `database`, in the server process.
//!
//! - `createTypedNode` answers `202` at once (long work never holds a caller, review-P-2 note
//!   3) and makes the database in a task: it loads the pseudonym key of the database through
//!   the tenant keys (card Q-4, [`TenantKeys::engine_key`]: the tenant key, `key_node_id` is
//!   `NULL` for a new database) and hands it to the engine, which installs it (decision
//!   0004-30). Then it writes the `databases` and `database_roles` rows and reports `ready`
//!   (or `failed` with a fixed text). The same delivery again, or a create of a node that is
//!   already made, answers with the current status and does the work once.
//! - `applyManifest`: the engine and its major version must stay (the manifest rules refuse a
//!   change first); the rest of a manifest of step 2 needs no engine work (classes are K-1's,
//!   the extensions are fixed), so the answer is `200` with the new observed version.
//! - `getTypedNodeStatus`: the status of a node that the provider knows; `404` for a node it
//!   never made, so the reconciler sends `createTypedNode` again (review-P-2 note 2).
//! - Copies (card P-3): the hook `copied` copies the source database into the new node (the
//!   platform made the node and its `typed_nodes` row, state `provisioning`). It answers `202`
//!   at once and copies in a task: the engine copy (Postgres: the drained `TEMPLATE` path of
//!   E-2) with the data that the platform set in `data.data` (`full` only for a person with
//!   `manage` on the source; a missing or unknown value is `masked`), the source's pseudonym
//!   key and its `key_node_id` (decisions 0004-25 and 0004-30: the key follows the data),
//!   then the lens of the copy from its manifest, the rows, and `ready` (or `failed` with a
//!   fixed text). A masked copy masks what the lens masks: each column of a table of the
//!   database's own schema by its class in the source's head manifest, `personal` when it has
//!   none; `personal` becomes a pseudonym, `secret` becomes `NULL`. A `Source::Copy` or
//!   `Source::Template` of `createTypedNode` is still refused with `422`, so no data goes
//!   anywhere except through the hook and a branch.
//! - Branches (cards D-3a and D-3b): `createTypedNode` with `Source::Branch` (`masked`,
//!   `schema_only` or `full` data; the platform checked who may ask for which) answers `202` at
//!   once and makes the branch in a task ([`super::branches`]). A ready masked branch whose
//!   masking left out constraints names them in `status.message`. A `Source::Empty` create of a node
//!   whose manifest names a `template` (a branch whose create the reconciler sends again after
//!   a restart, without its source) is refused with `422`, so the branch ends `failed` and
//!   never becomes an empty live database.
//! - `trashed`: the database stops serving (`suspended`, reason `in_trash`; the content stays).
//!   `restored`: it serves again (`ready`). Both answer `200` for a node the provider never
//!   made.
//! - `purged` and `tenant_deleted` drop the engine databases, delete the rows and drop the
//!   provider's copy of the key (review-P-1 note 6). Both are idempotent.
//! - App roles of bindings (card D-5, [`super::app_roles`]): `trashed` suspends every app role
//!   of the database (its sessions end, logins fail), `restored` resumes them; `purged` drops
//!   them with the engine database (`drop_database`), and the purge deletes their
//!   `database_roles` rows with the others. A copy or a branch gets no app role: the engine copy
//!   makes none and keeps no grant of one, and the copy's rows are the seven roles of step 2.
//!
//! Status texts are fixed texts of this file: never an engine message, never a value
//! (decision 0004-8).

use super::copy_jobs::{
    ClaimOutcome, CopyFinish, CopyJob, CopyJobKind, CopyJobState, FinishOutcome, NewCopyJob,
};
use super::manifest::{self, EngineSpec};
use super::{DatabaseRow, DatabaseStore, Engines, NODE_TYPE, PROVIDER_ID};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId, VersionId};
use crate::paging::PageRequest;
use crate::privacy::keys::TenantKeys;
use crate::providers::store::{TypedNodeStore, error_text};
use crate::providers::*;
use async_trait::async_trait;
use ruum_dbengine::{
    Catalog, ColumnRef, CopyData, DataClass, DatabaseEngine, DatabaseRef, EngineError, EngineKind,
    MaskAs, MaskPlan, NewDatabase, PlannedColumn, RelationKind,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// How long one server holds the lease of a provisioning or copy job (database clock).
pub const COPY_LEASE: Duration = Duration::from_secs(60);
/// How often a running provisioning or copy job renews its lease.
pub const COPY_RENEW_EVERY: Duration = Duration::from_secs(20);
/// How often the server's copy sweeper checks for expired copy jobs and orphan engine databases.
pub const COPY_SWEEP_EVERY: Duration = Duration::from_secs(15);
/// The most attempts a provisioning or copy job makes before ending `failed`.
pub const MAX_COPY_ATTEMPTS: i32 = 3;

/// The `reason` of a database that could not be made.
pub const REASON_PROVISIONING_FAILED: &str = "provisioning_failed";
/// The text of a database that could not be made. No engine text (decision 0004-8).
pub const MESSAGE_PROVISIONING_FAILED: &str =
    "The database could not be made. Try again later, or ask for help.";

/// The `reason` of a copy that could not be made.
pub const REASON_COPY_FAILED: &str = "copy_failed";
/// The text of a copy that could not be made. No engine text (decision 0004-8).
pub const MESSAGE_COPY_FAILED: &str =
    "The copy could not be made. Copy the database again, or ask for help.";
/// The `reason` of a database in the trash.
pub const REASON_IN_TRASH: &str = "in_trash";

/// What the provider works with.
pub struct ProviderDeps {
    pub engines: Engines,
    pub keys: Arc<TenantKeys>,
    pub store: Arc<dyn DatabaseStore>,
    /// Read only: the generation and the desired version of a node after a restart.
    pub typed: Arc<dyn TypedNodeStore>,
    /// Where the provider reports (`reportStatus`).
    pub platform: Arc<dyn PlatformApi>,
    /// Told when a manifest changes the confirmed classes (`data_classes`), so the lens of the
    /// database follows at once (review-Q-2-1 F-2): `updateDatabaseManifest` and
    /// `restoreVersion` both reach the database through `applyManifest`.
    pub masking: Arc<dyn crate::privacy::MaskingRules>,
    /// The `database_columns` rows: a branch gets copies of its source's (card D-3a). A masked
    /// copy takes each column's class as the lens does, the stricter of the store and the
    /// manifest (backlog 2026-11-09 S-18).
    pub columns: Arc<dyn super::classes::ColumnStore>,
    /// The largest source database size a branch may copy (rechecked under the source's
    /// migration lock right before copying, DB-4).
    pub max_branch_source_bytes: i64,
}

/// The `reason` of a branch that could not be made.
pub const REASON_BRANCH_FAILED: &str = "branch_failed";
/// The text of a branch that could not be made. No engine text (decision 0004-8).
pub const MESSAGE_BRANCH_FAILED: &str =
    "The branch could not be made. Make the branch again, or ask for help.";

/// Test-only crash points for verifying that a server killed at any step of a copy leaves
/// `ready`, `suspended` or `failed`, never stuck in `provisioning`, and never leaves an
/// abandoned engine copy behind (card DB-COPY).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyKillPoint {
    /// Killed right after claiming the job, before creating/copying in the engine.
    BeforeEngine,
    /// Killed right after the engine created/copied the database, before `record_copy_stage`.
    AfterEngineBeforeStage,
    /// Killed right after `record_copy_stage`, before `finish_copy_job`.
    AfterStageBeforeFinish,
    /// Killed right after `finish_copy_job` committed, before `report_status`.
    AfterFinishBeforeReport,
    /// Killed right after `fail_copy_job` marked the job `failed`, before `report_status`.
    AfterFailBeforeReport,
}

/// The provider.
pub struct DatabaseProvider {
    inner: Arc<Inner>,
}

struct Inner {
    deps: ProviderDeps,
    /// The nodes that this process knows: the last status, and the key of a made database.
    live: Mutex<HashMap<(TenantId, NodeId), Live>>,
    lease: Duration,
    #[cfg(test)]
    kill_at: Mutex<Option<CopyKillPoint>>,
}

struct Live {
    status: ProviderStatus,
    /// The provider's copy of the pseudonym key, dropped on `purged` and `tenant_deleted`.
    key: Option<ruum_dbengine::PseudonymKey>,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum MadeOutcome {
    Committed {
        key: ruum_dbengine::PseudonymKey,
        left_out: Vec<String>,
        trashed: bool,
    },
    LeaseLost,
}

fn reason_for_kind(kind: CopyJobKind) -> &'static str {
    match kind {
        CopyJobKind::Empty => REASON_PROVISIONING_FAILED,
        CopyJobKind::Branch => REASON_BRANCH_FAILED,
        CopyJobKind::Copy => REASON_COPY_FAILED,
    }
}

fn message_for_kind(kind: CopyJobKind) -> &'static str {
    match kind {
        CopyJobKind::Empty => MESSAGE_PROVISIONING_FAILED,
        CopyJobKind::Branch => MESSAGE_BRANCH_FAILED,
        CopyJobKind::Copy => MESSAGE_COPY_FAILED,
    }
}

/// Permanent `4xx` errors (other than `408` and `429`) fail the job immediately instead of
/// retrying.
fn is_permanent_copy_error(e: &Error) -> bool {
    let s = e.http_status();
    (400..500).contains(&s) && s != 408 && s != 429
}

impl DatabaseProvider {
    pub fn new(deps: ProviderDeps) -> Self {
        Self {
            inner: Arc::new(Inner {
                deps,
                live: Mutex::new(HashMap::new()),
                lease: COPY_LEASE,
                #[cfg(test)]
                kill_at: Mutex::new(None),
            }),
        }
    }

    /// Simulates a server killed at `point` on the next copy/provisioning run (tests).
    #[cfg(test)]
    pub(crate) fn kill_next_copy_at(&self, point: CopyKillPoint) {
        *self.inner.kill_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(point);
    }

    /// Recovers expired provisioning/copy jobs across all tenants (card DB-COPY, P-18, DB-5).
    /// Claims each expired job under the database's clock, drops any abandoned half copy,
    /// reopens a drained source if needed, and finishes or fails the job.
    pub async fn sweep_copy_jobs(&self) -> Result<usize> {
        let due = self.inner.deps.store.expired_copy_jobs(100).await?;
        let mut handled = 0;
        for (tenant, node) in due {
            match self
                .inner
                .deps
                .store
                .claim_expired_copy_job(tenant, node, self.inner.lease)
                .await?
            {
                ClaimOutcome::Claimed { job, claim_token } => {
                    self.inner.clone().execute_job(job, claim_token).await;
                    handled += 1;
                }
                ClaimOutcome::Busy(_) | ClaimOutcome::Finished(_) | ClaimOutcome::Missing => {}
            }
        }
        Ok(handled)
    }

    /// Drops unregistered live engine databases whose tenant belongs to this platform and whose
    /// node has no matching `databases` row, no actively leased copy job, and no running restore
    /// (card DB-COPY, T-192 part 2, Rule 4).
    pub async fn sweep_orphan_databases(
        &self,
        tenants: &dyn crate::tenants::TenantStore,
    ) -> Result<usize> {
        let mut dropped = 0;
        for engine in self.inner.all_engines() {
            let dbs = engine.list_databases(None, None).await.map_err(engine_error)?;
            for db_ref in dbs {
                let tenant = TenantId(db_ref.tenant_id);
                let node = NodeId(db_ref.node_id);
                // Only touch tenants known to this platform database (safe on a shared cluster).
                if tenants.find(tenant).await.is_err() {
                    continue;
                }
                if let Some(row) = self.inner.deps.store.get(tenant, node).await?
                    && row.cluster == db_ref.cluster
                    && row.engine_name == db_ref.engine_name
                {
                    continue;
                }
                if let Some(job) = self.inner.deps.store.get_copy_job(tenant, node).await?
                    && job.state == CopyJobState::Running
                    && job.lease_live
                {
                    continue;
                }
                if self.inner.deps.store.restoring(tenant, node).await? {
                    continue;
                }
                match engine.drop_database(&db_ref).await {
                    Ok(()) => {
                        tracing::info!(
                            %tenant,
                            %node,
                            engine_name = %db_ref.engine_name,
                            "dropped orphan engine database"
                        );
                        dropped += 1;
                    }
                    Err(EngineError::NotFound) => {}
                    Err(e) => tracing::warn!(
                        %tenant,
                        %node,
                        engine_name = %db_ref.engine_name,
                        error = %e,
                        "could not drop orphan engine database"
                    ),
                }
            }
        }
        Ok(dropped)
    }

    /// The descriptor of `ruum.database`.
    pub fn descriptor_of() -> ProviderDescriptor {
        ProviderDescriptor {
            id: PROVIDER_ID.into(),
            name: "Databases".into(),
            base_url: None,
            open_url: None,
            types: vec![TypeDescriptor {
                type_name: NODE_TYPE.into(),
                display_name: Some("Database".into()),
                icon: Some("database".into()),
                extension: None,
                manifest_schema: super::MANIFEST_SCHEMA_ID.into(),
                roles: TypeRoles {
                    view: "read-only queries".into(),
                    comment: None,
                    edit: "read and write rows".into(),
                    manage: "settings, migrations and restore".into(),
                },
                // A branch is a child of its database (decision 0004-18).
                child_types: vec![NODE_TYPE.into()],
            }],
            hooks: vec![
                HookKind::Copied,
                HookKind::Trashed,
                HookKind::Restored,
                HookKind::Purged,
                HookKind::TenantDeleted,
            ],
            features: Vec::new(),
        }
    }

    pub(super) async fn restore_status(
        &self,
        tenant: TenantId,
        node: NodeId,
        ok: bool,
    ) -> Result<()> {
        let d = &self.inner.deps;
        let typed = d
            .typed
            .get(tenant, node)
            .await?
            .ok_or_else(|| node_not_found(node))?;
        let generation = self.inner.next_generation(tenant, node).await?;
        let state = if ok {
            ProviderState::Ready
        } else {
            ProviderState::Failed
        };
        let mut s = status(node, state, generation, Some(typed.desired_version));
        if !ok {
            s.reason = Some("restore_failed".into());
        }
        if d.typed.report(tenant, &s).await? == crate::providers::store::ReportOutcome::Ignored {
            return Err(super::query::not_ready_error().into());
        }
        self.inner.set(tenant, &s);
        Ok(())
    }

    /// What the provider works with (tests).
    #[cfg(test)]
    pub(crate) fn deps(&self) -> &ProviderDeps {
        &self.inner.deps
    }

    /// True when the provider holds a key for the database (for tests of `purged`).
    pub fn holds_key(&self, tenant: TenantId, node: NodeId) -> bool {
        self.inner
            .lock()
            .get(&(tenant, node))
            .is_some_and(|l| l.key.is_some())
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(TenantId, NodeId), Live>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A generation greater than the stored one and than the last one of this process.
    async fn next_generation(&self, tenant: TenantId, node: NodeId) -> Result<i64> {
        let stored = self
            .deps
            .typed
            .get(tenant, node)
            .await?
            .map(|r| r.generation)
            .unwrap_or(0);
        let mine = self
            .lock()
            .get(&(tenant, node))
            .map(|l| l.status.generation)
            .unwrap_or(0);
        Ok(stored.max(mine) + 1)
    }

    fn engine(&self, kind: ruum_dbengine::EngineKind) -> Result<Arc<dyn DatabaseEngine>> {
        self.deps
            .engines
            .get(kind)
            .cloned()
            .ok_or_else(|| super::engine_not_available(kind))
    }

    fn all_engines(&self) -> Vec<Arc<dyn DatabaseEngine>> {
        let mut out = Vec::new();
        if let Some(pg) = &self.deps.engines.postgres {
            out.push(pg.clone());
        }
        if let Some(sq) = &self.deps.engines.sqlite
            && !out.iter().any(|e| Arc::ptr_eq(e, sq))
        {
            out.push(sq.clone());
        }
        out
    }

    async fn drop_from_all_engines(&self, db_ref: &DatabaseRef) -> Result<()> {
        for engine in self.all_engines() {
            match engine.drop_database(db_ref).await {
                Ok(()) | Err(EngineError::NotFound) => {}
                Err(e) => return Err(engine_error(e)),
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn take_kill(&self, point: CopyKillPoint) -> bool {
        let mut g = self.kill_at.lock().unwrap_or_else(|e| e.into_inner());
        if *g == Some(point) {
            *g = None;
            true
        } else {
            false
        }
    }

    fn set(&self, tenant: TenantId, status: &ProviderStatus) {
        let mut live = self.lock();
        let entry = live.entry((tenant, status.node_id)).or_insert(Live {
            status: status.clone(),
            key: None,
        });
        entry.status = status.clone();
    }

    /// Runs a leased provisioning/copy job in a spawned task.
    async fn run_job(self: Arc<Self>, job: CopyJob, claim_token: Uuid) {
        self.execute_job(job, claim_token).await;
    }

    /// Executes a claimed provisioning/copy job under `claim_token`: cleans up any abandoned half
    /// copy from a previous attempt, renews the lease in the background while working, commits
    /// atomically under the lease, and reports the final status (`ready`, `suspended` if trashed,
    /// or `failed`). A server that loses its lease changes nothing and reports no status.
    async fn execute_job(self: Arc<Self>, job: CopyJob, claim_token: Uuid) {
        let tenant = job.tenant_id;
        let target = job.node_id;
        let renew_every = (self.lease / 3)
            .min(COPY_RENEW_EVERY)
            .max(Duration::from_millis(50));
        let renew_store = self.deps.store.clone();
        let renew_lease = self.lease;
        let _heartbeat = AbortOnDrop(tokio::spawn(async move {
            let mut tick = tokio::time::interval(renew_every);
            tick.tick().await;
            loop {
                tick.tick().await;
                match renew_store
                    .renew_copy_lease(tenant, target, claim_token, renew_lease)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => tracing::warn!(
                        %tenant,
                        node = %target,
                        error = %error_text(&e),
                        "copy lease renewal failed"
                    ),
                }
            }
        }));

        // 1. Drop any abandoned half copy from a previous attempt and reopen drained sources (DB-5).
        match self.cleanup_abandoned_attempt(&job, claim_token).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(
                    %tenant,
                    node = %target,
                    error = %error_text(&e),
                    "cleanup of an abandoned copy attempt failed"
                );
                let final_fail = job.attempts >= MAX_COPY_ATTEMPTS;
                self.finish_failed(&job, claim_token, final_fail).await;
                return;
            }
        }

        // 2. A job that already crashed `MAX_COPY_ATTEMPTS` times ends `failed` (never loops forever).
        if job.attempts > MAX_COPY_ATTEMPTS {
            self.finish_failed(&job, claim_token, true).await;
            return;
        }

        #[cfg(test)]
        if self.take_kill(CopyKillPoint::BeforeEngine) {
            return;
        }

        // 3. Perform the engine work and atomic fenced commit.
        let outcome = match job.kind {
            CopyJobKind::Empty => self.make_empty(&job, claim_token).await,
            CopyJobKind::Branch => {
                let source = match job.source_node_id {
                    Some(s) => s,
                    None => {
                        self.finish_failed(&job, claim_token, true).await;
                        return;
                    }
                };
                let data = job.data.unwrap_or(DataCopy::Masked);
                #[cfg(test)]
                let kill = |p| self.take_kill(p);
                super::branches::make_branch(
                    &self.deps,
                    tenant,
                    source,
                    target,
                    job.version_id,
                    data,
                    job.actor,
                    claim_token,
                    self.lease,
                    #[cfg(test)]
                    &kill,
                )
                .await
                .map(|r| match r {
                    super::branches::MadeBranchOutcome::Committed {
                        key,
                        left_out,
                        trashed,
                    } => MadeOutcome::Committed {
                        key,
                        left_out,
                        trashed,
                    },
                    super::branches::MadeBranchOutcome::LeaseLost => MadeOutcome::LeaseLost,
                })
            }
            CopyJobKind::Copy => self.make_copy(&job, claim_token).await,
        };

        match outcome {
            Ok(MadeOutcome::LeaseLost) => {
                // Late server: lost its lease (or simulated kill). Change nothing.
            }
            Ok(MadeOutcome::Committed {
                key,
                left_out,
                trashed,
            }) => {
                #[cfg(test)]
                if self.take_kill(CopyKillPoint::AfterFinishBeforeReport) {
                    return;
                }
                self.report_committed(&job, key, &left_out, trashed).await;
            }
            Err(e) => {
                let final_fail = is_permanent_copy_error(&e) || job.attempts >= MAX_COPY_ATTEMPTS;
                tracing::warn!(
                    %tenant,
                    node = %target,
                    kind = job.kind.as_str(),
                    attempts = job.attempts,
                    final_fail,
                    error = %error_text(&e),
                    "the database could not be made"
                );
                self.finish_failed(&job, claim_token, final_fail).await;
            }
        }
    }

    /// Drops any abandoned staged or unregistered engine database for `(tenant, target)` from a
    /// previous attempt, and reopens the source if an earlier crash left it closed to
    /// connections (`ALLOW_CONNECTIONS false`, DB-5). Returns `false` if this server lost its
    /// lease while clearing the stage.
    async fn cleanup_abandoned_attempt(
        &self,
        job: &CopyJob,
        claim_token: Uuid,
    ) -> Result<bool> {
        let (tenant, target) = (job.tenant_id, job.node_id);
        if let (Some(cluster), Some(engine_name)) = (&job.staged_cluster, &job.staged_engine_name) {
            let db_ref = DatabaseRef {
                tenant_id: tenant.0,
                node_id: target.0,
                cluster: cluster.clone(),
                engine_name: engine_name.clone(),
            };
            self.drop_from_all_engines(&db_ref).await?;
            if !self
                .deps
                .store
                .clear_copy_stage(tenant, target, claim_token)
                .await?
            {
                return Ok(false);
            }
        }
        if self.deps.store.get(tenant, target).await?.is_none() {
            for engine in self.all_engines() {
                for db_ref in engine
                    .list_databases(Some(tenant.0), Some(target.0))
                    .await
                    .map_err(engine_error)?
                {
                    match engine.drop_database(&db_ref).await {
                        Ok(()) | Err(EngineError::NotFound) => {}
                        Err(e) => return Err(engine_error(e)),
                    }
                }
            }
        }
        if job.attempts > 1
            && let Some(source) = job.source_node_id
            && let Some(src) = self.deps.store.get(tenant, source).await?
            && let Ok(engine) = self.engine(src.engine)
        {
            let lock = self
                .deps
                .store
                .lock_migrations(tenant, source, super::migrations::SWEEP_LOCK_WAIT)
                .await?;
            let reopened = engine
                .reopen_after_interrupted_restore(&src.database_ref())
                .await;
            lock.release().await;
            match reopened {
                Ok(()) | Err(EngineError::NotFound) => {}
                Err(e) => return Err(engine_error(e)),
            }
        }
        Ok(true)
    }

    async fn report_committed(
        &self,
        job: &CopyJob,
        key: ruum_dbengine::PseudonymKey,
        left_out: &[String],
        mut trashed: bool,
    ) {
        let (tenant, target) = (job.tenant_id, job.node_id);
        if !trashed {
            let node_trashed = self
                .deps
                .store
                .is_node_trashed(tenant, target)
                .await
                .unwrap_or(false);
            let job_trashed = self
                .deps
                .store
                .get_copy_job(tenant, target)
                .await
                .ok()
                .flatten()
                .is_some_and(|j| j.trashed);
            if node_trashed || job_trashed {
                trashed = true;
                let _ = self.app_roles_follow_trash(tenant, target, true).await;
            }
        }
        let (generation, desired) = match (
            self.next_generation(tenant, target).await,
            self.deps.typed.get(tenant, target).await,
        ) {
            (Ok(g), Ok(row)) => (g, row.map(|r| r.desired_version).or(Some(job.version_id))),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(%tenant, node = %target, error = %error_text(&e), "no generation");
                return;
            }
        };
        let status = if trashed {
            let mut s = status(target, ProviderState::Suspended, generation, desired);
            s.reason = Some(REASON_IN_TRASH.into());
            self.lock().insert(
                (tenant, target),
                Live {
                    status: s.clone(),
                    key: Some(key),
                },
            );
            s
        } else {
            let mut s = status(target, ProviderState::Ready, generation, desired);
            s.message = super::branches::left_out_message(left_out);
            self.lock().insert(
                (tenant, target),
                Live {
                    status: s.clone(),
                    key: Some(key),
                },
            );
            s
        };
        if let Err(e) = self
            .deps
            .platform
            .report_status(StatusReport {
                status,
                tenant_id: tenant,
                delivery_id: job.delivery_id,
            })
            .await
        {
            tracing::info!(%tenant, node = %target, error = %error_text(&e), "a status report was not stored");
        }
    }

    async fn finish_failed(&self, job: &CopyJob, claim_token: Uuid, final_fail: bool) {
        let (tenant, target) = (job.tenant_id, job.node_id);
        let reason = reason_for_kind(job.kind);
        let updated = match self
            .deps
            .store
            .fail_copy_job(tenant, target, claim_token, reason, final_fail)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(%tenant, node = %target, error = %error_text(&e), "could not record copy job failure");
                return;
            }
        };
        if !updated || !final_fail {
            return;
        }
        #[cfg(test)]
        if self.take_kill(CopyKillPoint::AfterFailBeforeReport) {
            return;
        }
        let generation = match self.next_generation(tenant, target).await {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!(%tenant, node = %target, error = %error_text(&e), "no generation");
                return;
            }
        };
        let mut s = status(target, ProviderState::Failed, generation, None);
        s.reason = Some(reason.into());
        s.message = Some(message_for_kind(job.kind).into());
        self.set(tenant, &s);
        if let Err(e) = self
            .deps
            .platform
            .report_status(StatusReport {
                status: s,
                tenant_id: tenant,
                delivery_id: job.delivery_id,
            })
            .await
        {
            tracing::info!(%tenant, node = %target, error = %error_text(&e), "a status report was not stored");
        }
    }

    /// The engine work of an empty create under the job's lease: key, database, stage, atomic
    /// commit.
    async fn make_empty(&self, job: &CopyJob, claim_token: Uuid) -> Result<MadeOutcome> {
        let (tenant, node) = (job.tenant_id, job.node_id);
        let manifest = self
            .deps
            .store
            .manifest(tenant, job.version_id)
            .await?
            .ok_or_else(|| Error::Internal("the manifest of a database is missing".into()))?;
        let spec = EngineSpec::of(&manifest)?;
        let engine = self.engine(spec.engine)?;
        // Decision 0004-30: the tenant key (key_node_id NULL), through Q-4, into the engine.
        let key = self.deps.keys.engine_key(tenant, None).await?;
        if !self
            .deps
            .store
            .renew_copy_lease(tenant, node, claim_token, self.lease)
            .await?
        {
            return Ok(MadeOutcome::LeaseLost);
        }
        let created = engine
            .create_database(
                &NewDatabase {
                    tenant_id: tenant.0,
                    node_id: node.0,
                    engine_version: spec.version.clone(),
                    extensions: spec.extensions.clone(),
                },
                &key,
            )
            .await
            .map_err(engine_error)?;
        #[cfg(test)]
        if self.take_kill(CopyKillPoint::AfterEngineBeforeStage) {
            return Ok(MadeOutcome::LeaseLost);
        }
        if !self
            .deps
            .store
            .record_copy_stage(
                tenant,
                node,
                claim_token,
                &created.database.cluster,
                &created.database.engine_name,
            )
            .await?
        {
            let _ = engine.drop_database(&created.database).await;
            return Ok(MadeOutcome::LeaseLost);
        }
        #[cfg(test)]
        if self.take_kill(CopyKillPoint::AfterStageBeforeFinish) {
            return Ok(MadeOutcome::LeaseLost);
        }
        let size_bytes = engine
            .size_bytes(&created.database)
            .await
            .map(|n| i64::try_from(n).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let row = DatabaseRow {
            tenant_id: tenant,
            node_id: node,
            engine: spec.engine,
            engine_version: spec.version.clone(),
            cluster: created.database.cluster.clone(),
            engine_name: created.database.engine_name.clone(),
            branch_of: None,
            branch_data: None,
            key_node_id: None,
            extensions: spec.extensions.clone(),
            size_bytes,
        };
        match self
            .deps
            .store
            .finish_copy_job(
                claim_token,
                &row,
                &created.roles,
                &[],
                CopyFinish::Empty,
                None,
            )
            .await
        {
            Ok(FinishOutcome::Committed { trashed }) => {
                if trashed {
                    let _ = engine.suspend_app_access(&created.database).await;
                }
                Ok(MadeOutcome::Committed {
                    key,
                    left_out: Vec::new(),
                    trashed,
                })
            }
            Ok(FinishOutcome::LeaseLost) => {
                let _ = engine.drop_database(&created.database).await;
                Ok(MadeOutcome::LeaseLost)
            }
            Err(e) => {
                let _ = engine.drop_database(&created.database).await;
                let _ = self
                    .deps
                    .store
                    .clear_copy_stage(tenant, node, claim_token)
                    .await;
                Err(e)
            }
        }
    }

    /// The engine work of a copy under the job's lease: the source's key, the engine copy with
    /// `data`, stage, the lens of the copy, atomic fenced commit.
    async fn make_copy(&self, job: &CopyJob, claim_token: Uuid) -> Result<MadeOutcome> {
        let tenant = job.tenant_id;
        let target = job.node_id;
        let source = job
            .source_node_id
            .ok_or_else(|| Error::Internal("a copy job has no source_node_id".into()))?;
        let data = job.data.unwrap_or(DataCopy::Masked);
        let src = self
            .deps
            .store
            .get(tenant, source)
            .await?
            .ok_or_else(|| node_not_found(source))?;
        let engine = self.engine(src.engine)?;
        // Decisions 0004-25 and 0004-30: the copy keeps the source's key_node_id, so the key
        // follows the data (a copy of a draft branch keeps the branch's key); the key comes
        // through Q-4 and the engine installs it in the copy.
        let key_node_id = src.key_node_id;
        let key = self.deps.keys.engine_key(tenant, key_node_id).await?;
        // The source's migration lock from before the engine copy until the rows are written, as
        // for a branch (DB-2): the copied history names exactly the migrations whose schema is
        // in the copy (card MAIL-1, DATABASES-5).
        let _migrations = self
            .deps
            .store
            .lock_migrations(tenant, source, super::migrations::BRANCH_LOCK_WAIT)
            .await?;
        let mut masked_from = None;
        let copy = match data {
            DataCopy::Full => CopyData::Full,
            DataCopy::SchemaOnly => {
                let catalog = engine
                    .catalog(&src.database_ref())
                    .await
                    .map_err(engine_error)?;
                let plan = current_mask_plan(
                    &self.deps,
                    tenant,
                    source,
                    src.engine,
                    engine.kind(),
                    &catalog,
                )
                .await?;
                masked_from = Some((catalog, plan.columns.clone()));
                CopyData::SchemaOnly(plan)
            }
            DataCopy::Masked => {
                let catalog = engine
                    .catalog(&src.database_ref())
                    .await
                    .map_err(engine_error)?;
                let plan = current_mask_plan(
                    &self.deps,
                    tenant,
                    source,
                    src.engine,
                    engine.kind(),
                    &catalog,
                )
                .await?;
                masked_from = Some((catalog, plan.columns.clone()));
                CopyData::Masked(plan)
            }
        };
        if !self
            .deps
            .store
            .renew_copy_lease(tenant, target, claim_token, self.lease)
            .await?
        {
            return Ok(MadeOutcome::LeaseLost);
        }
        let created = engine
            .copy_database(
                &src.database_ref(),
                &key,
                &NewDatabase {
                    tenant_id: tenant.0,
                    node_id: target.0,
                    engine_version: src.engine_version.clone(),
                    extensions: src.extensions.clone(),
                },
                &copy,
                &key,
            )
            .await
            .map_err(engine_error)?;
        #[cfg(test)]
        if self.take_kill(CopyKillPoint::AfterEngineBeforeStage) {
            return Ok(MadeOutcome::LeaseLost);
        }
        if !self
            .deps
            .store
            .record_copy_stage(
                tenant,
                target,
                claim_token,
                &created.database.cluster,
                &created.database.engine_name,
            )
            .await?
        {
            let _ = engine.drop_database(&created.database).await;
            return Ok(MadeOutcome::LeaseLost);
        }
        #[cfg(test)]
        if self.take_kill(CopyKillPoint::AfterStageBeforeFinish) {
            return Ok(MadeOutcome::LeaseLost);
        }
        let ready_message = super::branches::left_out_message(&created.left_out);
        let rest = async {
            if let Some((catalog, columns)) = &masked_from {
                require_same_mask_plan(
                    &self.deps,
                    tenant,
                    source,
                    src.engine,
                    engine.kind(),
                    catalog,
                    columns,
                )
                .await?;
            }
            let manifest = self.head_manifest(tenant, target).await?;
            let source_rows = self.deps.columns.list(tenant, source).await?;
            let mut sync = super::query::interim_catalog_sync(src.engine, &manifest);
            let data_classes = sync.classes.clone();
            sync.classes = super::classes::starting_classes(&source_rows, &sync.classes);
            let catalog = engine
                .sync_lens(&created.database, &key, &sync)
                .await
                .map_err(engine_error)?;
            let size_bytes = engine
                .size_bytes(&created.database)
                .await
                .map(|n| i64::try_from(n).unwrap_or(i64::MAX))
                .unwrap_or(0);
            let row = DatabaseRow {
                tenant_id: tenant,
                node_id: target,
                engine: src.engine,
                engine_version: src.engine_version.clone(),
                cluster: created.database.cluster.clone(),
                engine_name: created.database.engine_name.clone(),
                branch_of: None,
                branch_data: None,
                key_node_id,
                extensions: src.extensions.clone(),
                size_bytes,
            };
            let live =
                super::classes::live_columns(&catalog, super::classes::user_schema(src.engine));
            let columns =
                super::classes::first_rows(&source_rows, Some(&data_classes), &live, crate::now());
            self.deps
                .store
                .finish_copy_job(
                    claim_token,
                    &row,
                    &created.roles,
                    &columns,
                    CopyFinish::Copy(super::CopiedHistory::Of(source)),
                    ready_message.as_deref(),
                )
                .await
        }
        .await;
        match rest {
            Ok(FinishOutcome::Committed { trashed }) => {
                if trashed {
                    let _ = engine.suspend_app_access(&created.database).await;
                }
                Ok(MadeOutcome::Committed {
                    key,
                    left_out: created.left_out,
                    trashed,
                })
            }
            Ok(FinishOutcome::LeaseLost) => {
                let _ = engine.drop_database(&created.database).await;
                Ok(MadeOutcome::LeaseLost)
            }
            Err(e) => {
                let _ = engine.drop_database(&created.database).await;
                let _ = self
                    .deps
                    .store
                    .clear_copy_stage(tenant, target, claim_token)
                    .await;
                Err(e)
            }
        }
    }

    /// The manifest of the newest version of a node.
    async fn head_manifest(&self, tenant: TenantId, node: NodeId) -> Result<serde_json::Value> {
        let row = self
            .deps
            .typed
            .get(tenant, node)
            .await?
            .ok_or_else(|| node_not_found(node))?;
        self.deps
            .store
            .manifest(tenant, row.desired_version)
            .await?
            .ok_or_else(|| Error::Internal("the manifest of a database is missing".into()))
    }

    /// `suspended` on `trashed`, `ready` again on `restored`, as a report one generation newer;
    /// the observed version stays. A node that is still being made keeps `provisioning` until its
    /// job commits (its `trashed` flag on `database_copy_jobs` ensures it ends `suspended`, P-20),
    /// unless its `databases` row already committed.
    async fn trash_state(&self, tenant: TenantId, node: NodeId, trashed: bool) -> Result<()> {
        let Some(row) = self.deps.typed.get(tenant, node).await? else {
            return Ok(());
        };
        let has_db = self.deps.store.get(tenant, node).await?.is_some();
        let next = match (trashed, row.state) {
            (true, s) if s.serves() => ProviderState::Suspended,
            (true, ProviderState::Provisioning) if has_db => ProviderState::Suspended,
            (false, ProviderState::Suspended) => ProviderState::Ready,
            _ => return Ok(()),
        };
        let generation = self.next_generation(tenant, node).await?;
        let observed = if has_db {
            row.observed_version.or(Some(row.desired_version))
        } else {
            row.observed_version
        };
        let mut s = status(node, next, generation, observed);
        if trashed {
            s.reason = Some(REASON_IN_TRASH.into());
        }
        self.set(tenant, &s);
        self.deps
            .platform
            .report_status(StatusReport {
                status: s,
                tenant_id: tenant,
                delivery_id: None,
            })
            .await
    }

    /// Suspends (`trashed`) or resumes (`restored`) the apps of the database of a node (card
    /// D-5). The engine keeps the state with the database, so an app role made while it is in
    /// the trash is made suspended and gets no password. A node without a database is no error.
    async fn app_roles_follow_trash(
        &self,
        tenant: TenantId,
        node: NodeId,
        trashed: bool,
    ) -> Result<()> {
        let Some(row) = self.deps.store.get(tenant, node).await? else {
            return Ok(());
        };
        let engine = self.engine(row.engine)?;
        let db = row.database_ref();
        let done = if trashed {
            engine.suspend_app_access(&db).await
        } else {
            engine.resume_app_access(&db).await
        };
        match done {
            Ok(()) | Err(EngineError::NotFound) => Ok(()),
            Err(e) => Err(engine_error(e)),
        }
    }

    /// Drops the database of a node: the engine database first, any staged copy-job engine
    /// database and unregistered engine copies of `(tenant, node)` (Rule 4: no copy of personal
    /// data lives longer than its row), then the rows and the key.
    async fn drop_node(&self, tenant: TenantId, node: NodeId) -> Result<()> {
        if let Some(row) = self.deps.store.get(tenant, node).await? {
            let engine = self.engine(row.engine)?;
            match engine.drop_database(&row.database_ref()).await {
                Ok(()) | Err(EngineError::NotFound) => {}
                Err(e) => return Err(engine_error(e)),
            }
            self.deps.store.delete(tenant, node).await?;
        }
        if let Some(job) = self.deps.store.get_copy_job(tenant, node).await? {
            if let (Some(cluster), Some(engine_name)) =
                (&job.staged_cluster, &job.staged_engine_name)
            {
                let db_ref = DatabaseRef {
                    tenant_id: tenant.0,
                    node_id: node.0,
                    cluster: cluster.clone(),
                    engine_name: engine_name.clone(),
                };
                self.drop_from_all_engines(&db_ref).await?;
            }
            self.deps.store.delete_copy_job(tenant, node).await?;
        }
        for engine in self.all_engines() {
            for db_ref in engine
                .list_databases(Some(tenant.0), Some(node.0))
                .await
                .map_err(engine_error)?
            {
                match engine.drop_database(&db_ref).await {
                    Ok(()) | Err(EngineError::NotFound) => {}
                    Err(e) => return Err(engine_error(e)),
                }
            }
        }
        self.lock().remove(&(tenant, node));
        Ok(())
    }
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

/// An engine error as a platform error: `500` with the kind only (the text can hold engine
/// text; it goes to the log of the caller, never into a status).
fn engine_error(e: EngineError) -> Error {
    match e {
        EngineError::NotReady => Error::api(
            crate::error::ErrorCode::Unavailable,
            "the database engine is busy; try again",
        ),
        other => Error::Internal(format!("database engine: {other}")),
    }
}

/// What a masked copy changes (decision 0004-25), the same columns as the lens masks: each
/// column of a table of the database's own schema by the class the lens gives it (`classes`:
/// the stricter of the column store and the manifest's `data_classes`, backlog 2026-11-09
/// S-18), `personal` when it has none. `personal` becomes a pseudonym, `secret` becomes `NULL`.
/// The plan also lists every column of those tables with its identity (`planned_from`), so the
/// engine refuses a copy whose source got, lost, renamed or swapped a column or a table after
/// this catalog was read (review FU-1-3 of Kimi, FU1-R10-2 of its run 10 review).
pub fn mask_plan(
    catalog: &Catalog,
    engine: EngineKind,
    classes: &super::query::postgres_mask::ClassMap,
) -> MaskPlan {
    let schema = super::query::own_schema(engine);
    let mut columns = Vec::new();
    let mut planned_from = Vec::new();
    for t in catalog
        .tables
        .iter()
        .filter(|t| t.schema == schema && t.kind == RelationKind::Table)
    {
        for c in &t.columns {
            planned_from.push(PlannedColumn {
                column: ColumnRef {
                    schema: t.schema.clone(),
                    table: t.name.clone(),
                    column: c.name.clone(),
                },
                identity: c.identity,
            });
            let how = match classes
                .class(&t.name, &c.name)
                .unwrap_or(DataClass::Personal)
            {
                DataClass::Personal => MaskAs::Pseudonym,
                DataClass::Secret => MaskAs::Null,
                DataClass::Normal => continue,
            };
            columns.push((
                ColumnRef {
                    schema: t.schema.clone(),
                    table: t.name.clone(),
                    column: c.name.clone(),
                },
                how,
            ));
        }
    }
    MaskPlan {
        columns,
        planned_from: Some(planned_from),
    }
}

/// The mask plan of `source` (a database of the engine `src_engine`, held by an engine of the
/// kind `engine_kind`) from `catalog` and the classes its lens has now: its head manifest and
/// its column rows ([`mask_plan`]).
pub(super) async fn current_mask_plan(
    deps: &ProviderDeps,
    tenant: TenantId,
    source: NodeId,
    src_engine: EngineKind,
    engine_kind: EngineKind,
    catalog: &Catalog,
) -> Result<MaskPlan> {
    let row = deps
        .typed
        .get(tenant, source)
        .await?
        .ok_or_else(|| node_not_found(source))?;
    let manifest = deps
        .store
        .manifest(tenant, row.desired_version)
        .await?
        .ok_or_else(|| Error::Internal("the manifest of a database is missing".into()))?;
    let classes =
        super::query::class_map_from(&*deps.columns, tenant, source, src_engine, &manifest).await?;
    Ok(mask_plan(catalog, engine_kind, &classes))
}

/// Fails (`503`, retry) when the classes of `source` now give another mask plan for `catalog`
/// than `columns`, the plan a masked copy was made with: a class changed during the copy, so
/// the copy may hold a value in clear that is restricted now (Kimi review of D-3b, finding 2).
/// Called after the engine's copy; a change after the copy's snapshot reaches the copy's lens
/// through the copy's own manifest and rows.
pub(super) async fn require_same_mask_plan(
    deps: &ProviderDeps,
    tenant: TenantId,
    source: NodeId,
    src_engine: EngineKind,
    engine_kind: EngineKind,
    catalog: &Catalog,
    columns: &[(ColumnRef, MaskAs)],
) -> Result<()> {
    let now = current_mask_plan(deps, tenant, source, src_engine, engine_kind, catalog).await?;
    if now.columns != columns {
        return Err(Error::api(
            crate::error::ErrorCode::Unavailable,
            "the classes of the source changed while it was copied; copy it again",
        ));
    }
    Ok(())
}

fn copies_not_available() -> Error {
    invalid(
        "copies of a database are not available yet",
        "copies_not_available",
    )
}

#[async_trait]
impl Provider for DatabaseProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        Self::descriptor_of()
    }

    async fn validate_manifest(
        &self,
        _delivery: DeliveryId,
        req: ValidateRequest,
    ) -> Result<ValidationResult> {
        if req.type_name != NODE_TYPE {
            return Err(bad_request(format!("unknown type {}", req.type_name)));
        }
        let by_agent = req.by.is_some_and(|b| b.is_agent());
        Ok(manifest::validate(
            &req.manifest,
            req.current.as_ref(),
            by_agent,
        ))
    }

    async fn create_typed_node(
        &self,
        delivery: DeliveryId,
        req: CreateTypedNodeRequest,
    ) -> Result<Reply<ProviderStatus>> {
        if req.type_name != NODE_TYPE {
            return Err(bad_request(format!("unknown type {}", req.type_name)));
        }
        // Only an empty database and a branch (cards D-3a, D-3b): refuse the rest, so no data
        // goes anywhere except through the hook and a branch.
        let branch_of = match &req.source {
            Source::Empty => {
                if req.manifest.get("template").is_some() {
                    return Err(super::branches::branch_source_lost());
                }
                None
            }
            Source::Branch { node_id, data } => Some((*node_id, *data)),
            _ => return Err(copies_not_available()),
        };
        let spec = EngineSpec::of(&req.manifest)?;
        let (tenant, node) = (req.tenant_id, req.node_id);
        if self.inner.deps.store.get(tenant, node).await?.is_some() {
            // Made before (another process, or before a restart).
            let trashed = self.inner.deps.store.is_node_trashed(tenant, node).await?
                || self
                    .inner
                    .deps
                    .store
                    .get_copy_job(tenant, node)
                    .await?
                    .is_some_and(|j| j.trashed);
            let generation = self.inner.next_generation(tenant, node).await?;
            let s = if trashed {
                let mut s = status(
                    node,
                    ProviderState::Suspended,
                    generation,
                    Some(req.version_id),
                );
                s.reason = Some(REASON_IN_TRASH.into());
                s
            } else {
                status(node, ProviderState::Ready, generation, Some(req.version_id))
            };
            self.inner.set(tenant, &s);
            return Ok(Reply::Done(s));
        }
        self.inner.engine(spec.engine)?;
        let new_job = match branch_of {
            Some((source, data)) => NewCopyJob {
                tenant_id: tenant,
                node_id: node,
                kind: CopyJobKind::Branch,
                source_node_id: Some(source),
                data: Some(data),
                version_id: req.version_id,
                delivery_id: Some(delivery),
                actor: super::branches::actor_of(req.by),
            },
            None => NewCopyJob {
                tenant_id: tenant,
                node_id: node,
                kind: CopyJobKind::Empty,
                source_node_id: None,
                data: None,
                version_id: req.version_id,
                delivery_id: Some(delivery),
                actor: super::branches::actor_of(req.by),
            },
        };
        match self
            .inner
            .deps
            .store
            .start_or_claim_copy_job(&new_job, self.inner.lease)
            .await?
        {
            ClaimOutcome::Claimed { job, claim_token } => {
                let generation = self.inner.next_generation(tenant, node).await?;
                let s = status(node, ProviderState::Provisioning, generation, None);
                self.inner.set(tenant, &s);
                tokio::spawn(self.inner.clone().run_job(job, claim_token));
                Ok(Reply::Started(s))
            }
            ClaimOutcome::Busy(_) => {
                // Another server already holds a live lease for this node (DB-8).
                let generation = self
                    .inner
                    .deps
                    .typed
                    .get(tenant, node)
                    .await?
                    .map(|r| r.generation)
                    .unwrap_or(0);
                Ok(Reply::Started(status(
                    node,
                    ProviderState::Provisioning,
                    generation,
                    None,
                )))
            }
            ClaimOutcome::Finished(job) => {
                let generation = self.inner.next_generation(tenant, node).await?;
                let s = match job.state {
                    CopyJobState::Ready => {
                        let trashed = job.trashed
                            || self.inner.deps.store.is_node_trashed(tenant, node).await?;
                        if trashed {
                            let mut s = status(
                                node,
                                ProviderState::Suspended,
                                generation,
                                Some(req.version_id),
                            );
                            s.reason = Some(REASON_IN_TRASH.into());
                            s
                        } else {
                            let mut s =
                                status(node, ProviderState::Ready, generation, Some(req.version_id));
                            s.message = job.ready_message;
                            s
                        }
                    }
                    CopyJobState::Failed => {
                        let mut s = status(node, ProviderState::Failed, generation, None);
                        s.reason = job
                            .error_reason
                            .or_else(|| Some(reason_for_kind(job.kind).into()));
                        s.message = Some(message_for_kind(job.kind).into());
                        s
                    }
                    CopyJobState::Running => status(node, ProviderState::Provisioning, generation, None),
                };
                self.inner.set(tenant, &s);
                Ok(Reply::Done(s))
            }
            ClaimOutcome::Missing => Err(node_not_found(node)),
        }
    }

    async fn apply_manifest(
        &self,
        _delivery: DeliveryId,
        node: NodeId,
        req: ApplyManifestRequest,
    ) -> Result<Reply<ProviderStatus>> {
        let tenant = req.tenant_id;
        let Some(row) = self.inner.deps.store.get(tenant, node).await? else {
            if let Some(job) = self.inner.deps.store.get_copy_job(tenant, node).await?
                && job.state == CopyJobState::Running
            {
                let generation = self
                    .inner
                    .deps
                    .typed
                    .get(tenant, node)
                    .await?
                    .map(|r| r.generation)
                    .unwrap_or(0);
                return Ok(Reply::Started(status(
                    node,
                    ProviderState::Provisioning,
                    generation,
                    None,
                )));
            }
            return match self.inner.lock().get(&(tenant, node)) {
                // Still being made: the reconciler applies the version after `ready`.
                Some(l) if l.status.state == ProviderState::Provisioning => {
                    Ok(Reply::Started(l.status.clone()))
                }
                _ => Err(node_not_found(node)),
            };
        };
        let spec = EngineSpec::of(&req.manifest)?;
        if spec.engine != row.engine || spec.version != row.engine_version {
            return Err(invalid(
                "the engine and its major version cannot change",
                "/engine",
            ));
        }
        let mut have = row.extensions.clone();
        let mut want = spec.extensions.clone();
        have.sort();
        want.sort();
        if have != want {
            return Err(invalid(
                "the extensions of a database are fixed when it is made",
                "/extensions",
            ));
        }
        // A change of `data_classes` (a class taken back or made stricter) rebuilds the lens
        // now, not at the next confirmation or schema change (review-Q-2-1 F-2). A failure
        // fails the delivery, so the reconciler tries again. A write of the column classes
        // themselves (a confirmation, a reset of the catalog sync) is left out: that code calls
        // `classes_changed` after it changed the store, and a reset is written from inside a
        // lens rebuild, which already uses it.
        let by_sync = super::classes::OWN_CLASSES_WRITE.try_with(|_| ()).is_ok();
        let before = self
            .inner
            .deps
            .store
            .manifest(tenant, req.previous_version_id)
            .await?
            .map(|m| super::query::manifest_classes(&m));
        if !by_sync && before.as_ref() != Some(&super::query::manifest_classes(&req.manifest)) {
            self.inner
                .deps
                .masking
                .manifest_changed(tenant, node)
                .await?;
        }
        let generation = self.inner.next_generation(tenant, node).await?;
        let s = status(node, ProviderState::Ready, generation, Some(req.version_id));
        self.inner.set(tenant, &s);
        Ok(Reply::Done(s))
    }

    async fn get_typed_node_status(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<ProviderStatus> {
        let typed = self.inner.deps.typed.get(tenant, node).await?;
        if self.inner.deps.store.restoring(tenant, node).await? {
            let row = typed.ok_or_else(|| node_not_found(node))?;
            let state = if row.observed_version.is_some() {
                ProviderState::Updating
            } else {
                ProviderState::Provisioning
            };
            let mut s = status(node, state, row.generation, row.observed_version);
            s.reason = Some("restoring".into());
            return Ok(s);
        }
        // A database row can survive a failed swap or lens rebuild. A restarted
        // provider must preserve that failure until the database is repaired.
        if let Some(row) = &typed
            && row.state == ProviderState::Failed
            && row.reason.as_deref() == Some("restore_failed")
        {
            let mut s = status(node, row.state, row.generation, row.observed_version);
            s.reason = row.reason.clone();
            return Ok(s);
        }
        // Made before a restart or on another replica: check the durable `databases` row first.
        if self.inner.deps.store.get(tenant, node).await?.is_some() {
            let trashed = self.inner.deps.store.is_node_trashed(tenant, node).await?
                || self
                    .inner
                    .deps
                    .store
                    .get_copy_job(tenant, node)
                    .await?
                    .is_some_and(|j| j.trashed);
            if trashed {
                let _ = self.inner.app_roles_follow_trash(tenant, node, true).await;
                if let Some(row) = &typed
                    && row.state == ProviderState::Suspended
                {
                    let mut s = status(node, row.state, row.generation, row.observed_version);
                    s.reason = row.reason.clone().or_else(|| Some(REASON_IN_TRASH.into()));
                    return Ok(s);
                }
                let desired = typed.map(|r| r.desired_version);
                let generation = self.inner.next_generation(tenant, node).await?;
                let mut s = status(node, ProviderState::Suspended, generation, desired);
                s.reason = Some(REASON_IN_TRASH.into());
                self.inner.set(tenant, &s);
                return Ok(s);
            }
            if let Some(l) = self.inner.lock().get(&(tenant, node))
                && l.status.state != ProviderState::Provisioning
            {
                return Ok(l.status.clone());
            }
            let desired = typed.map(|r| r.desired_version);
            let generation = self.inner.next_generation(tenant, node).await?;
            let mut s = status(node, ProviderState::Ready, generation, desired);
            if let Some(job) = self.inner.deps.store.get_copy_job(tenant, node).await? {
                s.message = job.ready_message;
            }
            self.inner.set(tenant, &s);
            return Ok(s);
        }
        // Durable copy/provisioning job (DB-8, P-18): another replica sees `provisioning` instead
        // of `404` (so its reconciler never sends a duplicate create or fails a running branch),
        // and a failed job whose status report was lost before a crash heals to `failed`.
        if let Some(job) = self.inner.deps.store.get_copy_job(tenant, node).await? {
            match job.state {
                CopyJobState::Running => {
                    let generation = typed.as_ref().map(|r| r.generation).unwrap_or(0);
                    let observed = typed.as_ref().and_then(|r| r.observed_version);
                    return Ok(status(
                        node,
                        ProviderState::Provisioning,
                        generation,
                        observed,
                    ));
                }
                CopyJobState::Failed => {
                    let generation = self.inner.next_generation(tenant, node).await?;
                    let mut s = status(node, ProviderState::Failed, generation, None);
                    s.reason = job
                        .error_reason
                        .or_else(|| Some(reason_for_kind(job.kind).into()));
                    s.message = Some(message_for_kind(job.kind).into());
                    self.inner.set(tenant, &s);
                    return Ok(s);
                }
                CopyJobState::Ready => {}
            }
        }
        if let Some(l) = self.inner.lock().get(&(tenant, node)) {
            return Ok(l.status.clone());
        }
        Err(node_not_found(node))
    }

    async fn deliver_hook(
        &self,
        delivery: DeliveryId,
        hook: HookDelivery,
    ) -> Result<Reply<HookResult>> {
        let tenant = hook.tenant_id;
        match hook.hook {
            HookKind::Copied => {
                let (Some(source), Some(target)) = (hook.node_id, hook.target_node_id) else {
                    return Err(bad_request("copied needs node_id and target_node_id"));
                };
                // The same delivery again, or a copy that is made: the work is done once.
                if self.inner.deps.store.get(tenant, target).await?.is_some() {
                    return Ok(Reply::Done(HookResult { done: true }));
                }
                let Some(typed) = self.inner.deps.typed.get(tenant, target).await? else {
                    return Ok(Reply::Done(HookResult { done: true }));
                };
                let data = crate::nodes::typed::data_of(&hook);
                let new_job = NewCopyJob {
                    tenant_id: tenant,
                    node_id: target,
                    kind: CopyJobKind::Copy,
                    source_node_id: Some(source),
                    data: Some(data),
                    version_id: typed.desired_version,
                    delivery_id: Some(delivery),
                    actor: super::branches::actor_of(hook.by),
                };
                return match self
                    .inner
                    .deps
                    .store
                    .start_or_claim_copy_job(&new_job, self.inner.lease)
                    .await?
                {
                    ClaimOutcome::Claimed { job, claim_token } => {
                        let generation = self.inner.next_generation(tenant, target).await?;
                        self.inner.set(
                            tenant,
                            &status(target, ProviderState::Provisioning, generation, None),
                        );
                        tokio::spawn(self.inner.clone().run_job(job, claim_token));
                        Ok(Reply::Started(HookResult { done: false }))
                    }
                    ClaimOutcome::Busy(_) => Ok(Reply::Started(HookResult { done: false })),
                    ClaimOutcome::Finished(_) | ClaimOutcome::Missing => {
                        Ok(Reply::Done(HookResult { done: true }))
                    }
                };
            }
            HookKind::Trashed | HookKind::Restored => {
                if let Some(node) = hook.node_id {
                    let trashed = hook.hook == HookKind::Trashed;
                    let _ = self
                        .inner
                        .deps
                        .store
                        .mark_copy_job_trashed(tenant, node, trashed)
                        .await?;
                    self.inner
                        .app_roles_follow_trash(tenant, node, trashed)
                        .await?;
                    self.inner.trash_state(tenant, node, trashed).await?;
                }
            }
            HookKind::Purged => {
                if let Some(node) = hook.node_id {
                    self.inner.drop_node(tenant, node).await?;
                }
            }
            HookKind::TenantDeleted => {
                for row in self.inner.deps.store.list_tenant(tenant).await? {
                    self.inner.drop_node(tenant, row.node_id).await?;
                }
                for job in self.inner.deps.store.list_copy_jobs_tenant(tenant).await? {
                    self.inner.drop_node(tenant, job.node_id).await?;
                }
                for engine in self.inner.all_engines() {
                    for db_ref in engine
                        .list_databases(Some(tenant.0), None)
                        .await
                        .map_err(engine_error)?
                    {
                        match engine.drop_database(&db_ref).await {
                            Ok(()) | Err(EngineError::NotFound) => {}
                            Err(e) => return Err(engine_error(e)),
                        }
                    }
                }
                self.inner.lock().retain(|(t, _), _| *t != tenant);
            }
            _ => {}
        }
        Ok(Reply::Done(HookResult { done: true }))
    }

    async fn list_provider_versions(
        &self,
        _tenant: TenantId,
        _node: NodeId,
        _page: PageRequest,
    ) -> Result<ProviderVersionPage> {
        Ok(ProviderVersionPage {
            items: Vec::new(),
            next_cursor: None,
            window: None,
        })
    }

    async fn restore_provider_version(
        &self,
        _delivery: DeliveryId,
        _node: NodeId,
        _req: RestoreRequest,
    ) -> Result<ProviderStatus> {
        Err(invalid(
            "restores of a database are not available yet",
            "restore_not_available",
        ))
    }

    async fn export_typed_node(
        &self,
        _delivery: DeliveryId,
        _node: NodeId,
        _req: ExportRequest,
    ) -> Result<ProviderStatus> {
        Err(invalid(
            "exports of a database are not available yet",
            "export_not_available",
        ))
    }
}

/// The check API and the upload API of an in-process provider that uses neither (card D-1):
/// both fail. Status reports go through [`crate::providers::store::StoreReports`].
pub struct NoPlatformCalls;

#[async_trait]
impl PlatformApi for NoPlatformCalls {
    async fn report_status(&self, _report: StatusReport) -> Result<()> {
        Err(Error::Internal("no status store".into()))
    }

    async fn check_access(&self, _req: CheckRequest) -> Result<CheckResult> {
        Err(Error::Internal("the check API is not wired".into()))
    }

    async fn write_upload(
        &self,
        _tenant: TenantId,
        _upload: &UploadTarget,
        _bytes: Vec<u8>,
    ) -> Result<NodeId> {
        Err(Error::Internal("the upload API is not wired".into()))
    }
}

/// Runs [`super::DatabaseService::sweep_copy_jobs`] and
/// [`super::DatabaseService::sweep_orphan_databases`] every [`COPY_SWEEP_EVERY`], as a task of
/// the server (card DB-COPY; P-18, DB-5, T-192 part 2). One failed or panicked round does not
/// stop the task.
pub async fn run_copy_sweeper(service: Arc<super::DatabaseService>) {
    let mut tick = tokio::time::interval(COPY_SWEEP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let s = service.clone();
        match tokio::spawn(async move {
            let jobs = s.sweep_copy_jobs().await?;
            let orphans = s.sweep_orphan_databases().await?;
            Ok::<_, Error>((jobs, orphans))
        })
        .await
        {
            Ok(Ok((0, 0))) => {}
            Ok(Ok((jobs, orphans))) => tracing::info!(
                jobs,
                orphans,
                "recovered database copy jobs and swept orphan engine databases"
            ),
            Ok(Err(e)) => tracing::warn!(error = %e, "the database copy sweep failed a round"),
            Err(e) => tracing::warn!(error = %e, "the database copy sweep round panicked"),
        }
    }
}

#[cfg(test)]
mod tests {
    //! Card P-3 on the in-memory services (memory engine): `copyNode` of a database through the
    //! node store, the delivery worker and this provider; `trashed`, `restored` and `purged`.

    use super::super::tests::{ctx, settled, world};
    use super::*;
    use crate::nodes::{CopyRequest, OnConflict, RestoreRequest};
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    use crate::tenants::TenantPolicyChange;
    use ruum_dbengine::{MigrationRequest, RoleKind, RoleRef, StatementMode, StatementRequest};
    use serde_json::json;
    use std::time::Duration;

    fn worker(s: &crate::Services) -> DeliveryWorker {
        DeliveryWorker::new(
            s.typed_nodes.clone(),
            s.providers.clone(),
            Backoff::default(),
        )
    }

    /// Runs the worker until nothing is due.
    async fn deliver(s: &crate::Services) {
        worker(s).run_once(100).await.unwrap();
    }

    /// A ready SQLite database in `parent` with the table `people (email text)` and one row.
    async fn garden(w: &super::super::tests::World, parent: NodeId, name: &str) -> NodeId {
        let a = ctx(w.team.id, w.alice);
        let id = w
            .s
            .databases
            .create(
                &a,
                super::super::CreateDatabase {
                    parent_id: parent,
                    name: name.into(),
                    manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        assert_eq!(
            settled(&w.s, &a, id).await.status.state,
            ProviderState::Ready
        );
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        let key = w.s.tenant_keys.engine_key(w.team.id, None).await.unwrap();
        let manifest = json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" });
        engine
            .apply_migration(
                &row.database_ref(),
                &key,
                &MigrationRequest {
                    up: "CREATE TABLE people (email text); \
                         INSERT INTO people VALUES ('alice@example.com');"
                        .into(),
                    timeout: Duration::from_secs(30),
                    dry_run: false,
                },
                &super::super::query::interim_catalog_sync(EngineKind::Sqlite, &manifest),
            )
            .await
            .unwrap();
        id
    }

    /// The emails of `people` in a database, read as the owner kind.
    async fn emails(w: &super::super::tests::World, id: NodeId) -> Vec<String> {
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        let key =
            w.s.tenant_keys
                .engine_key(w.team.id, row.key_node_id)
                .await
                .unwrap();
        let out = engine
            .execute(
                &RoleRef::new(row.database_ref(), RoleKind::SecretRead).unwrap(),
                &key,
                &StatementRequest {
                    sql: "SELECT email FROM people".into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(30),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        out.rows
            .iter()
            .map(|r| match &r[0] {
                ruum_dbengine::Value::Text(t) => t.clone(),
                other => panic!("not text: {other:?}"),
            })
            .collect()
    }

    fn copy_to(parent: NodeId) -> CopyRequest {
        CopyRequest {
            parent_id: parent,
            name: None,
            on_conflict: OnConflict::Rename,
        }
    }

    /// Decision 0004-7: a manager's copy holds the real data, keeps the source's key_node_id
    /// and becomes ready through the `copied` hook; a guest editor's copy is masked: the memory
    /// engine masks the stored rows (card D-3b), so the copy holds the pseudonym of the email
    /// under the source's key, never the email.
    #[tokio::test]
    async fn copies_follow_the_callers_rights() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = garden(&w, w.folder, "Source").await;
        // A migration of the source: its row goes with the copy (card MAIL-1, DATABASES-5).
        w.s.databases
            .apply_migration(
                &a,
                src,
                super::super::migrations::ApplyMigration {
                    name: "0001_notes".into(),
                    up: "create table notes (body text)".into(),
                    approval_id: None,
                    data_classes: None,
                    dry_run: None,
                },
                "",
            )
            .await
            .unwrap();
        let copy =
            w.s.nodes
                .copy(&a, src, copy_to(w.folder))
                .await
                .unwrap()
                .value;
        assert_eq!(
            w.s.databases.get(&a, copy.id).await.unwrap().status.state,
            ProviderState::Provisioning
        );
        deliver(&w.s).await;
        let db = settled(&w.s, &a, copy.id).await;
        assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
        assert_eq!(db.manifest_version_id, copy.head_version.unwrap());
        assert_eq!(emails(&w, copy.id).await, vec!["alice@example.com"]);
        let (s_row, c_row) = (
            w.handles
                .databases
                .get(w.team.id, src)
                .await
                .unwrap()
                .unwrap(),
            w.handles
                .databases
                .get(w.team.id, copy.id)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_eq!(c_row.key_node_id, s_row.key_node_id);
        assert_eq!(c_row.branch_of, None);
        assert_ne!(c_row.engine_name, s_row.engine_name);
        let store = w.handles.databases.clone();
        let applied = store
            .applied_migration(w.team.id, copy.id, "0001_notes")
            .await
            .unwrap();
        assert!(applied.is_some(), "the copy has the schema and its history");
        // The copy is its own database: a write to the source does not reach it.
        assert_eq!(emails(&w, src).await, vec!["alice@example.com"]);

        // Bob is a guest with edit: refused while the policy is off, masked after.
        let b = ctx(w.team.id, w.bob);
        let refused = w.s.nodes.copy(&b, src, copy_to(w.folder)).await;
        assert_eq!(
            refused.err().map(|e| e.to_api().hint.unwrap_or_default()),
            Some("guests_create_resources".to_string())
        );
        w.s.tenants
            .update(
                &a,
                None,
                Some(TenantPolicyChange {
                    guests_create_resources: Some(true),
                    ..TenantPolicyChange::default()
                }),
            )
            .await
            .unwrap();
        let masked =
            w.s.nodes
                .copy(&b, src, copy_to(w.folder))
                .await
                .unwrap()
                .value;
        deliver(&w.s).await;
        let db = settled(&w.s, &a, masked.id).await;
        assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
        let source_key = w.s.tenant_keys.database_key(w.team.id, None).await.unwrap();
        let expected = crate::privacy::HmacPseudonymizer::new(source_key)
            .pseudonym_of_canonical("alice@example.com")
            .id()
            .to_string();
        assert_eq!(
            emails(&w, masked.id).await,
            vec![expected],
            "a masked copy holds the pseudonym, never the email"
        );
        assert_eq!(emails(&w, src).await, vec!["alice@example.com"]);
    }

    /// The same `copied` delivery twice makes one database.
    #[tokio::test]
    async fn a_copied_hook_does_its_work_once() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = garden(&w, w.folder, "Once").await;
        let target =
            w.s.nodes
                .copy(&a, src, copy_to(w.folder))
                .await
                .unwrap()
                .value
                .id;
        let provider = w.s.databases.deps().provider.clone();
        let mut data = serde_json::Map::new();
        data.insert("data".into(), json!("full"));
        let hook = HookDelivery {
            hook: HookKind::Copied,
            tenant_id: w.team.id,
            node_id: Some(src),
            seq: Some(1),
            target_node_id: Some(target),
            data: Some(data),
            by: crate::actor::Actor::user(w.alice).into(),
            at: crate::now(),
        };
        let d = DeliveryId::new();
        let first = provider.deliver_hook(d, hook.clone()).await.unwrap();
        assert!(!first.is_done());
        settled(&w.s, &a, target).await;
        let again = provider.deliver_hook(d, hook).await.unwrap();
        assert!(again.is_done());
        assert_eq!(
            w.handles
                .databases
                .list_tenant(w.team.id)
                .await
                .unwrap()
                .iter()
                .filter(|r| r.node_id == target)
                .count(),
            1
        );
        // The worker's delivery of the same copy finds it made.
        deliver(&w.s).await;
        assert_eq!(emails(&w, target).await, vec!["alice@example.com"]);
    }

    /// A mask plan names every column of a table of the own schema, by its class (personal
    /// when it has none); normal columns and views are left out.
    #[test]
    fn a_mask_plan_follows_the_classes() {
        use ruum_dbengine::{CatalogColumn, CatalogTable, ColumnIdentity};
        let col = |name: &str| CatalogColumn {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            identity: Some(ColumnIdentity {
                rel_oid: 16400,
                attnum: name.len() as i16,
                type_oid: 25,
                definition: None,
            }),
        };
        let table = |schema: &str, name: &str, kind| CatalogTable {
            schema: schema.into(),
            name: name.into(),
            kind,
            columns: vec![col("email"), col("token"), col("latin"), col("note")],
            primary_key: vec![],
            foreign_keys: vec![],
            parents: vec![],
        };
        let catalog = Catalog {
            tables: vec![
                table("public", "people", RelationKind::Table),
                table("public", "people_v", RelationKind::View),
                table("other", "people", RelationKind::Table),
            ],
        };
        let manifest = super::super::query::manifest_classes(&json!({ "data_classes": {
            "public.people.token": "secret",
            "public.people.latin": "normal",
            "public.people.note": "normal",
        }}));
        // The column store: `latin` confirmed `normal`, `email` and `token` unconfirmed, and
        // `note` held `personal` by the store while the manifest calls it `normal` (a drift,
        // backlog 2026-11-09 S-18): the stricter class wins, as in the lens.
        let row = |c: &str, class| {
            (
                "public".to_string(),
                "people".to_string(),
                c.to_string(),
                class,
            )
        };
        let store = vec![
            row("email", DataClass::Personal),
            row("token", DataClass::Personal),
            row("latin", DataClass::Normal),
            row("note", DataClass::Personal),
        ];
        let classes =
            super::super::query::postgres_mask::class_map(EngineKind::Postgres, &store, &manifest);
        let plan = mask_plan(&catalog, EngineKind::Postgres, &classes);
        let got: Vec<(String, MaskAs)> = plan
            .columns
            .iter()
            .map(|(c, m)| (format!("{}.{}.{}", c.schema, c.table, c.column), *m))
            .collect();
        assert_eq!(
            got,
            vec![
                ("public.people.email".to_string(), MaskAs::Pseudonym),
                ("public.people.token".to_string(), MaskAs::Null),
                ("public.people.note".to_string(), MaskAs::Pseudonym),
            ]
        );
        // Every column of the own tables, also the normal ones, so the engine can refuse a
        // copy whose source got a column after this catalog (review FU-1-3 of Kimi).
        let from: Vec<String> = plan
            .planned_from
            .as_deref()
            .expect("the plan names the catalog it was made from")
            .iter()
            .map(|p| {
                let id = p.identity.expect("the identity of the column is pinned");
                format!(
                    "{}.{}.{}@{}.{}.{}",
                    p.column.schema,
                    p.column.table,
                    p.column.column,
                    id.rel_oid,
                    id.attnum,
                    id.type_oid
                )
            })
            .collect();
        assert_eq!(
            from,
            vec![
                "public.people.email@16400.5.25",
                "public.people.token@16400.5.25",
                "public.people.latin@16400.5.25",
                "public.people.note@16400.4.25",
            ]
        );
    }

    /// `restoreVersion` of a database (decision 0004-6): `manage` only; a new manifest version
    /// with the old content, which the provider applies; a version of another node is `404`.
    #[tokio::test]
    async fn restore_version_goes_through_the_manifest_rules() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let id = garden(&w, w.folder, "Versions").await;
        let other = garden(&w, w.folder, "Other").await;
        let first = w.s.databases.get(&a, id).await.unwrap();
        let mut m = first.manifest.clone();
        m["data_classes"] = json!({ "main.people.email": "personal" });
        let second =
            w.s.databases
                .update_manifest(
                    &a,
                    id,
                    super::super::UpdateManifest {
                        manifest: m.clone(),
                        label: None,
                    },
                    None,
                )
                .await
                .unwrap()
                .value;
        settled(&w.s, &a, id).await;
        m["data_classes"] = json!({ "main.people.email": "normal" });
        w.s.databases
            .update_manifest(
                &a,
                id,
                super::super::UpdateManifest {
                    manifest: m,
                    label: None,
                },
                None,
            )
            .await
            .unwrap();
        // Bob has edit: 403.
        let b = ctx(w.team.id, w.bob);
        let refused =
            w.s.databases
                .restore_version(&b, id, second.manifest_version_id)
                .await;
        assert_eq!(refused.err().map(|e| e.http_status()), Some(403));
        // A version of another database: 404.
        let foreign =
            w.s.databases
                .get(&a, other)
                .await
                .unwrap()
                .manifest_version_id;
        let missing = w.s.databases.restore_version(&a, id, foreign).await;
        assert_eq!(missing.err().map(|e| e.http_status()), Some(404));
        let restored =
            w.s.databases
                .restore_version(&a, id, second.manifest_version_id)
                .await
                .unwrap();
        assert_ne!(restored.value.id, second.manifest_version_id);
        let db = settled(&w.s, &a, id).await;
        assert_eq!(db.manifest_version_id, restored.value.id);
        assert_eq!(db.manifest["data_classes"]["main.people.email"], "personal");
        assert_eq!(db.status.state, ProviderState::Ready);
    }

    /// App roles (card D-5): `trashed` suspends them, `restored` resumes them, a copy gets none,
    /// `purged` drops them with the database.
    #[tokio::test]
    async fn app_roles_follow_trash_restore_copy_and_purge() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let id = garden(&w, w.folder, "With an app").await;
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        let db = row.database_ref();
        let role = engine
            .create_app_role(&db, RoleKind::AppWrite, uuid::Uuid::now_v7())
            .await
            .unwrap();
        let suspended = |roles: Vec<ruum_dbengine::AppRole>| roles.iter().all(|r| r.suspended);
        w.s.nodes.trash(&a, w.folder, None).await.unwrap();
        deliver(&w.s).await;
        assert!(suspended(engine.app_roles(&db).await.unwrap()));
        // A role made while the database is in the trash is suspended too (review D-5 3).
        let late = engine
            .create_app_role(&db, RoleKind::AppRead, uuid::Uuid::now_v7())
            .await
            .unwrap();
        assert!(late.suspended);
        assert!(suspended(engine.app_roles(&db).await.unwrap()));
        w.s.nodes
            .restore(&a, w.folder, RestoreRequest::default())
            .await
            .unwrap();
        deliver(&w.s).await;
        assert!(
            engine
                .app_roles(&db)
                .await
                .unwrap()
                .iter()
                .all(|r| !r.suspended)
        );
        engine
            .drop_app_role(&late.role_ref().unwrap())
            .await
            .unwrap();
        // A copy gets no app role.
        let copy =
            w.s.nodes
                .copy(&a, id, copy_to(w.folder))
                .await
                .unwrap()
                .value;
        deliver(&w.s).await;
        assert_eq!(
            settled(&w.s, &a, copy.id).await.status.state,
            ProviderState::Ready
        );
        let copy_row = w
            .handles
            .databases
            .get(w.team.id, copy.id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            engine
                .app_roles(&copy_row.database_ref())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            engine.app_roles(&db).await.unwrap()[0].role_name,
            role.role_name
        );
        // Purge: the engine database goes with its app roles.
        w.s.nodes.trash(&a, id, None).await.unwrap();
        w.s.nodes.purge(&a, id).await.unwrap();
        deliver(&w.s).await;
        assert!(matches!(
            engine.app_roles(&db).await,
            Err(EngineError::NotFound)
        ));
    }

    /// `trashed` suspends, `restored` serves again, `purged` drops the database, its key and
    /// (after the delivery) the typed node's row.
    #[tokio::test]
    async fn trash_restore_and_purge_reach_the_provider() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let id = garden(&w, w.folder, "Lifecycle").await;
        let typed = w.s.typed_nodes.clone();
        w.s.nodes.trash(&a, w.folder, None).await.unwrap();
        deliver(&w.s).await;
        let row = typed.get(w.team.id, id).await.unwrap().unwrap();
        assert_eq!(row.state, ProviderState::Suspended);
        assert_eq!(row.reason.as_deref(), Some(REASON_IN_TRASH));
        w.s.nodes
            .restore(&a, w.folder, RestoreRequest::default())
            .await
            .unwrap();
        deliver(&w.s).await;
        let row = typed.get(w.team.id, id).await.unwrap().unwrap();
        assert_eq!(row.state, ProviderState::Ready);
        assert_eq!(
            w.s.databases.get(&a, id).await.unwrap().status.state,
            ProviderState::Ready
        );
        let provider = w.s.databases.deps().provider.clone();
        assert!(provider.holds_key(w.team.id, id));
        w.s.nodes.trash(&a, id, None).await.unwrap();
        w.s.nodes.purge(&a, id).await.unwrap();
        deliver(&w.s).await;
        assert!(!provider.holds_key(w.team.id, id));
        assert!(
            w.handles
                .databases
                .get(w.team.id, id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(typed.get(w.team.id, id).await.unwrap().is_none());
    }
}

#[cfg(test)]
mod postgres_tests {
    //! Card P-3 on the Postgres engine (`RUUM_DBHOST_URL`; skipped without it, except in CI
    //! and with `RUUM_DBENGINE_REQUIRE_POSTGRES`): a manager's copy holds the real data; a
    //! masked copy holds pseudonyms (under the source's key: the same as the source's lens
    //! shows) and `NULL` for a secret column.

    use super::super::tests::{ctx, world};
    use super::super::{DatabaseParts, Engines, install};
    use super::*;
    use crate::nodes::{CopyRequest, OnConflict};
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    use crate::tenants::TenantPolicyChange;
    use ruum_dbengine::{MigrationRequest, RoleKind, RoleRef, StatementMode, StatementRequest};
    use serde_json::json;
    use std::time::Duration;

    async fn engine() -> Option<Arc<dyn DatabaseEngine>> {
        let required = std::env::var_os("CI").is_some()
            || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some();
        let Some(config) = ruum_dbengine::postgres::PostgresConfig::from_env() else {
            assert!(
                !required,
                "RUUM_DBHOST_URL is not set: this test needs the data cluster"
            );
            eprintln!("skipped: RUUM_DBHOST_URL is not set");
            return None;
        };
        match ruum_dbengine::postgres::PostgresEngine::connect(config).await {
            Ok(e) => Some(Arc::new(e) as Arc<dyn DatabaseEngine>),
            Err(e) => {
                assert!(!required, "the data cluster: {e}");
                eprintln!("skipped: the data cluster does not answer: {e}");
                None
            }
        }
    }

    async fn read(
        w: &super::super::tests::World,
        id: NodeId,
        kind: RoleKind,
        sql: &str,
    ) -> Vec<Vec<ruum_dbengine::Value>> {
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        let key =
            w.s.tenant_keys
                .engine_key(w.team.id, row.key_node_id)
                .await
                .unwrap();
        engine
            .execute(
                &RoleRef::new(row.database_ref(), kind).unwrap(),
                &key,
                &StatementRequest {
                    sql: sql.into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(30),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap()
            .rows
    }

    fn text(v: &ruum_dbengine::Value) -> Option<String> {
        match v {
            ruum_dbengine::Value::Text(t) => Some(t.clone()),
            ruum_dbengine::Value::Null => None,
            other => panic!("not text: {other:?}"),
        }
    }

    /// Polls `getDatabase` until the state is not `provisioning`: the data cluster can be slow
    /// while other tests run (a masked copy drops and builds keys again), at most 60 s.
    async fn settled_slow(
        s: &crate::Services,
        c: &crate::actor::Context,
        id: NodeId,
    ) -> super::super::Database {
        for _ in 0..600 {
            let db = s.databases.get(c, id).await.unwrap();
            if db.status.state != ProviderState::Provisioning {
                return db;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("database {id} is still provisioning after 60 s");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn postgres_copies_are_full_or_masked() {
        let Some(engine) = engine().await else {
            return;
        };
        let mut w = world().await;
        let parts = DatabaseParts {
            engines: Engines {
                postgres: Some(engine.clone()),
                sqlite: None,
            },
            keys: w.s.tenant_keys.clone(),
            store: w.handles.databases.clone(),
            typed: w.handles.typed.clone(),
            columns: w.s.databases.deps().columns.clone(),
            masking: w.s.databases.deps().masking.clone(),
            grants: w.s.databases.deps().grants.clone(),
            queries: Arc::new(super::super::query::MemoryQueryLog::new()),
        };
        install(&mut w.s, parts).unwrap();
        let a = ctx(w.team.id, w.alice);
        // The token columns are secret, the email column has no class (personal). The masking
        // breaks the `UNIQUE NULLS NOT DISTINCT` key on `badges.token` (two NULLs collide), so a
        // masked copy leaves it out and names it (review-d3b required change 3).
        let manifest = json!({
            "engine": "postgres", "version": "17", "plan": "shared-small",
            "data_classes": {
                "public.people.token": "secret",
                "public.badges.token": "secret",
            },
        });
        let src =
            w.s.databases
                .create(
                    &a,
                    super::super::CreateDatabase {
                        parent_id: w.folder,
                        name: "Copied on Postgres".into(),
                        manifest: manifest.clone(),
                        source: None,
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value
                .node
                .id;
        assert_eq!(
            settled_slow(&w.s, &a, src).await.status.state,
            ProviderState::Ready
        );
        let row = w
            .handles
            .databases
            .get(w.team.id, src)
            .await
            .unwrap()
            .unwrap();
        let key = w.s.tenant_keys.engine_key(w.team.id, None).await.unwrap();
        engine
            .apply_migration(
                &row.database_ref(),
                &key,
                &MigrationRequest {
                    up: "CREATE TABLE people (id int primary key, email text not null, \
                         token text not null); \
                         INSERT INTO people VALUES (1, 'alice@example.com', 's3cret'); \
                         CREATE TABLE badges (id int primary key, token text not null \
                           CONSTRAINT badges_token_key UNIQUE NULLS NOT DISTINCT); \
                         INSERT INTO badges VALUES (1, 'badge-a'), (2, 'badge-b');"
                        .into(),
                    timeout: Duration::from_secs(30),
                    dry_run: false,
                },
                &super::super::query::interim_catalog_sync(EngineKind::Postgres, &manifest),
            )
            .await
            .unwrap();
        let lens = read(&w, src, RoleKind::MaskedRead, "SELECT email FROM people").await;
        let lens_email = text(&lens[0][0]).unwrap();
        assert_ne!(lens_email, "alice@example.com");

        let worker = DeliveryWorker::new(
            w.s.typed_nodes.clone(),
            w.s.providers.clone(),
            Backoff::default(),
        );
        let copy_to = CopyRequest {
            parent_id: w.folder,
            name: None,
            on_conflict: OnConflict::Rename,
        };
        // Alice manages the source: a full copy.
        let full =
            w.s.nodes
                .copy(&a, src, copy_to.clone())
                .await
                .unwrap()
                .value;
        worker.run_once(100).await.unwrap();
        let db = settled_slow(&w.s, &a, full.id).await;
        assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
        assert_eq!(db.status.message, None, "a full copy leaves out no key");
        let rows = read(
            &w,
            full.id,
            RoleKind::SecretRead,
            "SELECT email, token FROM people",
        )
        .await;
        assert_eq!(text(&rows[0][0]).as_deref(), Some("alice@example.com"));
        assert_eq!(text(&rows[0][1]).as_deref(), Some("s3cret"));

        // Bob is a guest editor: a masked copy (policy on).
        w.s.tenants
            .update(
                &a,
                None,
                Some(TenantPolicyChange {
                    guests_create_resources: Some(true),
                    ..TenantPolicyChange::default()
                }),
            )
            .await
            .unwrap();
        let b = ctx(w.team.id, w.bob);
        let masked = w.s.nodes.copy(&b, src, copy_to).await.unwrap().value;
        worker.run_once(100).await.unwrap();
        let db = settled_slow(&w.s, &a, masked.id).await;
        assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
        let message = db.status.message.clone().unwrap_or_default();
        assert!(
            message.contains("1 key") && message.contains("badges.badges_token_key"),
            "the masked copy names the key it left out: {:?}",
            db.status
        );
        let m_row = w
            .handles
            .databases
            .get(w.team.id, masked.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            m_row.key_node_id, row.key_node_id,
            "the copy keeps the source's key"
        );
        let rows = read(
            &w,
            masked.id,
            RoleKind::SecretRead,
            "SELECT email, token FROM people",
        )
        .await;
        let email = text(&rows[0][0]).unwrap();
        assert_ne!(email, "alice@example.com");
        assert_eq!(
            email, lens_email,
            "a masked copy holds the pseudonym of the source's key"
        );
        assert_eq!(
            text(&rows[0][1]),
            None,
            "a secret column is NULL in a masked copy"
        );
        for id in [src, full.id, masked.id] {
            if let Some(r) = w.handles.databases.get(w.team.id, id).await.unwrap() {
                let _ = engine.drop_database(&r.database_ref()).await;
            }
        }
    }
}
