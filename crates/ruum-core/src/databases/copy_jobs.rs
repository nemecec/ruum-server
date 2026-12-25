//! Durable provisioning and copy jobs (`database_copy_jobs`, migration 0094; card DB-COPY:
//! P-18, DB-5, DB-8, P-20).
//!
//! One row per database node being created (`empty`), branched (`branch`) or copied (`copy`).
//! A lease with the database's clock (`claim_token`, `lease_until`, checked with
//! `clock_timestamp()` on Postgres) decides which server does the work. Every state change and
//! the final commit (`finish_copy_job`) verify the lease, so a late server that lost its lease
//! changes nothing.
//!
//! Every attempt writes a fresh name for its engine database into `engine_names` before the
//! engine makes anything. So the names of a job are all that the job ever made, and nothing else
//! has one of them: a later holder drops them and only them, except the one that the `databases`
//! row has. A database of the same node that is in no job is never dropped here: a restore in
//! place, a snapshot, or a database that a server of an earlier release made.
//!
//! Between two attempts the job has no holder, and its lease is the time of the next one.

use super::migrations::MigrationLock;
use super::{
    BranchCreated, CopiedHistory, DatabaseRow, MemoryDatabaseStore, PgDatabaseStore, classes,
    data_copy_from, data_copy_name, insert_branch_rows, insert_copy_rows, insert_database_row,
};
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::providers::{DataCopy, DeliveryId};
use ruum_dbengine::{DatabaseRef, EngineRole};
use sqlx::Row;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// What kind of durable provisioning or copy job this is (`database_copy_jobs.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyJobKind {
    Empty,
    Branch,
    Copy,
}

impl CopyJobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CopyJobKind::Empty => "empty",
            CopyJobKind::Branch => "branch",
            CopyJobKind::Copy => "copy",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "empty" => CopyJobKind::Empty,
            "branch" => CopyJobKind::Branch,
            "copy" => CopyJobKind::Copy,
            other => return Err(Error::Internal(format!("unknown copy job kind {other}"))),
        })
    }
}

/// The state of a durable provisioning or copy job (`database_copy_jobs.state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyJobState {
    Running,
    Ready,
    Failed,
}

impl CopyJobState {
    pub fn as_str(self) -> &'static str {
        match self {
            CopyJobState::Running => "running",
            CopyJobState::Ready => "ready",
            CopyJobState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "running" => CopyJobState::Running,
            "ready" => CopyJobState::Ready,
            "failed" => CopyJobState::Failed,
            other => return Err(Error::Internal(format!("unknown copy job state {other}"))),
        })
    }
}

/// Input to create or claim a durable provisioning or copy job.
#[derive(Clone, Debug)]
pub struct NewCopyJob {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub kind: CopyJobKind,
    pub source_node_id: Option<NodeId>,
    pub data: Option<DataCopy>,
    pub version_id: VersionId,
    pub delivery_id: Option<DeliveryId>,
    pub actor: Actor,
}

/// A durable provisioning or copy job row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyJob {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub kind: CopyJobKind,
    pub source_node_id: Option<NodeId>,
    pub data: Option<DataCopy>,
    pub version_id: VersionId,
    pub delivery_id: Option<DeliveryId>,
    pub actor: Actor,
    pub state: CopyJobState,
    pub attempts: i32,
    pub claim_token: Option<Uuid>,
    /// True while a server holds the job, or while it waits for its next try, according to the
    /// database's clock.
    pub lease_live: bool,
    /// Where `engine_names` are.
    pub cluster: Option<String>,
    /// The name of the engine database of every attempt, oldest first.
    pub engine_names: Vec<String>,
    /// The manifest version that the database was made from (`ready`).
    pub made_version: Option<VersionId>,
    pub error_reason: Option<String>,
    pub message: Option<String>,
}

/// Outcome of starting or claiming a copy job.
#[derive(Clone, Debug)]
pub enum ClaimOutcome {
    /// This server holds the lease (`claim_token`) and owns the job now.
    Claimed { job: CopyJob, claim_token: Uuid },
    /// Another server holds the job, or the job waits for its next try.
    Busy(CopyJob),
    /// The job already ended (`ready` or `failed`).
    Finished(CopyJob),
    /// No job row exists for this node.
    Missing,
}

/// What a leased copy job writes alongside the `databases` row when it commits. `lock`: the
/// migration lock of the source, held since before the engine's copy.
#[derive(Debug)]
pub enum CopyFinish<'a> {
    Empty,
    Branch {
        created: &'a BranchCreated,
        lock: &'a mut MigrationLock,
    },
    Copy {
        history: CopiedHistory,
        lock: &'a mut MigrationLock,
    },
}

impl CopyFinish<'_> {
    /// Asked after the applied migrations of the source were read for the new database, and
    /// before the commit: a lock that is still held now was held during that read, so they are
    /// exactly the ones whose schema is in the copy. An error: nothing is committed.
    async fn source_was_locked(&mut self) -> Result<()> {
        let held = match self {
            CopyFinish::Empty => true,
            CopyFinish::Branch { lock, .. } | CopyFinish::Copy { lock, .. } => lock.held().await,
        };
        if held {
            Ok(())
        } else {
            Err(super::provider::source_lock_lost())
        }
    }
}

/// Outcome of [`super::DatabaseStore::finish_copy_job`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishOutcome {
    /// The `databases` row and related metadata committed atomically.
    Committed,
    /// This server lost its lease (expired, taken over, finished, or target purged). Nothing was
    /// written; the caller must drop its engine database and report no status.
    LeaseLost,
}

/// How a holder gives a job back without a database ([`super::DatabaseStore::stop_copy_job`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyStop<'a> {
    /// The job ends as `failed`, with the reason and the text of the status.
    Failed { reason: &'a str, message: &'a str },
    /// Another try after this time.
    Again(Duration),
    /// The node has its database: a server of an earlier release, which writes no job, made it.
    MadeElsewhere,
}

/// What a finished job keeps for the status report: the version that the database was made from
/// and the message of a `ready` that left something out.
#[derive(Clone, Copy, Debug)]
pub struct CopyMade<'a> {
    pub version: VersionId,
    pub message: Option<&'a str>,
}

// ---------------------------------------------------------------------------- memory

#[derive(Clone, Debug)]
pub(super) struct MemCopyJob {
    tenant_id: TenantId,
    node_id: NodeId,
    kind: CopyJobKind,
    source_node_id: Option<NodeId>,
    data: Option<DataCopy>,
    version_id: VersionId,
    delivery_id: Option<DeliveryId>,
    actor: Actor,
    state: CopyJobState,
    attempts: i32,
    claim_token: Option<Uuid>,
    lease_until: Option<OffsetDateTime>,
    cluster: Option<String>,
    engine_names: Vec<String>,
    made_version: Option<VersionId>,
    error_reason: Option<String>,
    message: Option<String>,
}

impl MemCopyJob {
    fn view(&self, now: OffsetDateTime) -> CopyJob {
        CopyJob {
            tenant_id: self.tenant_id,
            node_id: self.node_id,
            kind: self.kind,
            source_node_id: self.source_node_id,
            data: self.data,
            version_id: self.version_id,
            delivery_id: self.delivery_id,
            actor: self.actor,
            state: self.state,
            attempts: self.attempts,
            claim_token: self.claim_token,
            lease_live: self.state == CopyJobState::Running
                && self.lease_until.is_some_and(|t| t > now),
            cluster: self.cluster.clone(),
            engine_names: self.engine_names.clone(),
            made_version: self.made_version,
            error_reason: self.error_reason.clone(),
            message: self.message.clone(),
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.state == CopyJobState::Running
    }

    fn holds_lease(&self, token: Uuid, now: OffsetDateTime) -> bool {
        self.state == CopyJobState::Running
            && self.claim_token == Some(token)
            && self.lease_until.is_some_and(|t| t > now)
    }
}

fn time_duration(d: Duration) -> time::Duration {
    time::Duration::try_from(d).unwrap_or(time::Duration::seconds(60))
}

impl MemoryDatabaseStore {
    /// Forces a copy job's lease to have expired in the past (tests).
    #[cfg(test)]
    pub(crate) fn expire_copy_lease(&self, tenant: TenantId, node: NodeId) {
        if let Some(j) = self.lock().copy_jobs.get_mut(&(tenant, node)) {
            j.lease_until = Some(crate::now() - time::Duration::seconds(1));
        }
    }

    /// The next `n` calls of `start_or_claim_copy_job` fail, as a store that does not answer
    /// (tests).
    #[cfg(test)]
    pub(crate) fn fail_job_starts(&self, n: usize) {
        self.lock().fail_job_starts = n;
    }

    /// The time until the next try of a job (tests).
    #[cfg(test)]
    pub(crate) fn copy_wait(&self, tenant: TenantId, node: NodeId) -> Duration {
        let until = self.lock().copy_jobs[&(tenant, node)].lease_until;
        Duration::try_from(until.expect("a running job") - crate::now()).unwrap_or_default()
    }

    /// Marks a database as being restored in place, or not (tests).
    #[cfg(test)]
    pub(crate) fn set_restoring(&self, tenant: TenantId, node: NodeId, restoring: bool) {
        let mut inner = self.lock();
        if restoring {
            inner.restore_preparing.insert((tenant, node));
        } else {
            inner.restore_preparing.remove(&(tenant, node));
        }
    }

    /// The holder of a migration lock loses it, as when its database connection broke (tests).
    #[cfg(test)]
    pub(crate) fn lose_migration_lock(&self, tenant: TenantId, node: NodeId) {
        self.migration_locks.lose(tenant, node);
    }

    /// True when nobody holds the migration lock of a database at this moment (tests).
    #[cfg(test)]
    pub(crate) async fn migration_lock_free(&self, tenant: TenantId, node: NodeId) -> bool {
        use super::DatabaseStore;
        match self
            .lock_migrations(tenant, node, Duration::from_millis(1))
            .await
        {
            Ok(lock) => {
                lock.release().await;
                true
            }
            Err(_) => false,
        }
    }
}

pub(super) fn mem_start_or_claim_copy_job(
    s: &MemoryDatabaseStore,
    new: &NewCopyJob,
    lease: Duration,
) -> Result<ClaimOutcome> {
    #[cfg(test)]
    {
        let mut inner = s.lock();
        if inner.fail_job_starts > 0 {
            inner.fail_job_starts -= 1;
            return Err(Error::Internal("injected store failure".into()));
        }
    }
    Ok(mem_start_or_claim(s, new, lease))
}

fn mem_start_or_claim(s: &MemoryDatabaseStore, new: &NewCopyJob, lease: Duration) -> ClaimOutcome {
    let now = crate::now();
    let until = now + time_duration(lease);
    if s.nodes
        .peek(new.node_id)
        .is_none_or(|n| n.tenant_id != new.tenant_id)
    {
        return ClaimOutcome::Missing;
    }
    let mut inner = s.lock();
    let key = (new.tenant_id, new.node_id);
    if let Some(existing) = inner.copy_jobs.get_mut(&key) {
        if existing.state != CopyJobState::Running {
            return ClaimOutcome::Finished(existing.view(now));
        }
        if existing.lease_until.is_some_and(|t| t > now) {
            return ClaimOutcome::Busy(existing.view(now));
        }
        let token = Uuid::now_v7();
        existing.claim_token = Some(token);
        existing.lease_until = Some(until);
        existing.attempts += 1;
        return ClaimOutcome::Claimed {
            job: existing.view(now),
            claim_token: token,
        };
    }
    let token = Uuid::now_v7();
    let job = MemCopyJob {
        tenant_id: new.tenant_id,
        node_id: new.node_id,
        kind: new.kind,
        source_node_id: new.source_node_id,
        data: new.data,
        version_id: new.version_id,
        delivery_id: new.delivery_id,
        actor: new.actor,
        state: CopyJobState::Running,
        attempts: 1,
        claim_token: Some(token),
        lease_until: Some(until),
        cluster: None,
        engine_names: Vec::new(),
        made_version: None,
        error_reason: None,
        message: None,
    };
    let view = job.view(now);
    inner.copy_jobs.insert(key, job);
    ClaimOutcome::Claimed {
        job: view,
        claim_token: token,
    }
}

pub(super) fn mem_claim_expired_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    lease: Duration,
) -> ClaimOutcome {
    let now = crate::now();
    let until = now + time_duration(lease);
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get_mut(&(tenant, node)) else {
        return ClaimOutcome::Missing;
    };
    if job.state != CopyJobState::Running {
        return ClaimOutcome::Finished(job.view(now));
    }
    if job.lease_until.is_some_and(|t| t > now) {
        return ClaimOutcome::Busy(job.view(now));
    }
    let token = Uuid::now_v7();
    job.claim_token = Some(token);
    job.lease_until = Some(until);
    job.attempts += 1;
    ClaimOutcome::Claimed {
        job: job.view(now),
        claim_token: token,
    }
}

pub(super) fn mem_renew_copy_lease(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    lease: Duration,
) -> bool {
    let now = crate::now();
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get_mut(&(tenant, node)) else {
        return false;
    };
    if !job.holds_lease(claim_token, now) {
        return false;
    }
    job.lease_until = Some(now + time_duration(lease));
    true
}

pub(super) fn mem_add_copy_engine_name(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    cluster: &str,
    engine_name: &str,
) -> bool {
    let now = crate::now();
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get_mut(&(tenant, node)) else {
        return false;
    };
    if !job.holds_lease(claim_token, now) {
        return false;
    }
    job.cluster = Some(cluster.to_string());
    job.engine_names.push(engine_name.to_string());
    true
}

pub(super) async fn mem_finish_copy_job(
    s: &MemoryDatabaseStore,
    claim_token: Uuid,
    row: &DatabaseRow,
    roles: &[EngineRole],
    columns: &[classes::ColumnRow],
    mut finish: CopyFinish<'_>,
    made: CopyMade<'_>,
) -> Result<FinishOutcome> {
    finish.source_was_locked().await?;
    let now = crate::now();
    let tenant = row.tenant_id;
    let node = row.node_id;
    if s.nodes.peek(node).is_none_or(|n| n.tenant_id != tenant) {
        return Ok(FinishOutcome::LeaseLost);
    }
    let source_revision = match finish {
        CopyFinish::Branch { .. } => {
            let Some(source) = row.branch_of else {
                return Err(Error::Internal(
                    "finish_copy_job(Branch) of a row without branch_of".into(),
                ));
            };
            Some(
                s.nodes
                    .peek(source)
                    .filter(|n| n.tenant_id == tenant)
                    .map(|n| n.revision)
                    .ok_or_else(|| Error::not_found("database"))?,
            )
        }
        _ => None,
    };
    let mut inner = s.lock();
    let key = (tenant, node);
    let Some(job) = inner.copy_jobs.get(&key) else {
        return Ok(FinishOutcome::LeaseLost);
    };
    if !job.holds_lease(claim_token, now) {
        return Ok(FinishOutcome::LeaseLost);
    }
    match finish {
        CopyFinish::Empty => s.put_rows(&mut inner, row, roles, columns)?,
        CopyFinish::Branch { created, .. } => s.put_branch(
            &mut inner,
            row,
            roles,
            columns,
            created,
            source_revision.unwrap_or(1),
        )?,
        CopyFinish::Copy { history, .. } => s.put_copy(&mut inner, row, roles, columns, history)?,
    }
    if let Some(job) = inner.copy_jobs.get_mut(&key) {
        job.state = CopyJobState::Ready;
        job.claim_token = None;
        job.lease_until = None;
        job.made_version = Some(made.version);
        job.message = made.message.map(str::to_owned);
    }
    Ok(FinishOutcome::Committed)
}

pub(super) fn mem_stop_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    stop: CopyStop<'_>,
) -> bool {
    let now = crate::now();
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get_mut(&(tenant, node)) else {
        return false;
    };
    if !job.holds_lease(claim_token, now) {
        return false;
    }
    job.claim_token = None;
    job.lease_until = None;
    match stop {
        CopyStop::Failed { reason, message } => {
            job.state = CopyJobState::Failed;
            job.error_reason = Some(reason.to_string());
            job.message = Some(message.to_string());
        }
        CopyStop::Again(wait) => job.lease_until = Some(now + time_duration(wait)),
        CopyStop::MadeElsewhere => job.state = CopyJobState::Ready,
    }
    true
}

pub(super) fn mem_get_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Option<CopyJob> {
    let now = crate::now();
    s.lock().copy_jobs.get(&(tenant, node)).map(|j| j.view(now))
}

pub(super) fn mem_expired_copy_jobs(
    s: &MemoryDatabaseStore,
    limit: usize,
) -> Vec<(TenantId, NodeId)> {
    let now = crate::now();
    let inner = s.lock();
    let mut due: Vec<&MemCopyJob> = inner
        .copy_jobs
        .values()
        .filter(|j| j.state == CopyJobState::Running && j.lease_until.is_none_or(|t| t <= now))
        .collect();
    due.sort_by_key(|j| j.lease_until);
    due.into_iter()
        .take(limit)
        .map(|j| (j.tenant_id, j.node_id))
        .collect()
}

pub(super) fn mem_known_engine_names(s: &MemoryDatabaseStore) -> Vec<String> {
    let inner = s.lock();
    let rows = inner.rows.values().map(|(r, _)| r.engine_name.clone());
    let running = inner
        .copy_jobs
        .values()
        .filter(|j| j.state == CopyJobState::Running)
        .flat_map(|j| j.engine_names.clone());
    rows.chain(running).collect()
}

pub(super) fn mem_database_refs(s: &MemoryDatabaseStore) -> Vec<DatabaseRef> {
    s.lock()
        .rows
        .values()
        .map(|(r, _)| r.database_ref())
        .collect()
}

pub(super) fn mem_delete_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Option<Uuid>,
) -> bool {
    let now = crate::now();
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get(&(tenant, node)) else {
        return true;
    };
    let may = match claim_token {
        Some(token) => job.holds_lease(token, now),
        None => job.state != CopyJobState::Running,
    };
    if may {
        inner.copy_jobs.remove(&(tenant, node));
    }
    may
}

pub(super) fn mem_list_copy_jobs_tenant(s: &MemoryDatabaseStore, tenant: TenantId) -> Vec<CopyJob> {
    let now = crate::now();
    let mut jobs: Vec<CopyJob> = s
        .lock()
        .copy_jobs
        .values()
        .filter(|j| j.tenant_id == tenant)
        .map(|j| j.view(now))
        .collect();
    jobs.sort_by_key(|j| j.node_id);
    jobs
}

pub(super) fn mem_is_node_trashed(s: &MemoryDatabaseStore, tenant: TenantId, node: NodeId) -> bool {
    s.nodes
        .peek(node)
        .filter(|n| n.tenant_id == tenant)
        .is_some_and(|n| n.trashed_at.is_some())
}

pub(super) fn mem_is_node_purged(s: &MemoryDatabaseStore, tenant: TenantId, node: NodeId) -> bool {
    s.nodes.peek(node).is_none_or(|n| n.tenant_id != tenant)
}

// ---------------------------------------------------------------------------- postgres

const JOB_COLUMNS: &str = "tenant_id, node_id, kind, source_node_id, data::text as data, \
    version_id, delivery_id, actor_kind, actor, on_behalf_of, state, attempts, \
    claim_token, coalesce(state = 'running' and lease_until > clock_timestamp(), false) as lease_live, \
    cluster, engine_names, made_version, error_reason, message";

fn job_row(r: &sqlx::postgres::PgRow) -> Result<CopyJob> {
    Ok(CopyJob {
        tenant_id: r.try_get("tenant_id")?,
        node_id: r.try_get("node_id")?,
        kind: CopyJobKind::parse(&r.try_get::<String, _>("kind")?)?,
        source_node_id: r.try_get("source_node_id")?,
        data: data_copy_from(r.try_get("data")?)?,
        version_id: r.try_get("version_id")?,
        delivery_id: r.try_get::<Option<Uuid>, _>("delivery_id")?.map(DeliveryId),
        actor: Actor {
            actor: PrincipalRef {
                kind: r.try_get::<PrincipalKind, _>("actor_kind")?,
                id: r.try_get::<Uuid, _>("actor")?.into(),
            },
            on_behalf_of: r.try_get::<Option<Uuid>, _>("on_behalf_of")?.map(UserId),
        },
        state: CopyJobState::parse(&r.try_get::<String, _>("state")?)?,
        attempts: r.try_get("attempts")?,
        claim_token: r.try_get("claim_token")?,
        lease_live: r.try_get("lease_live")?,
        cluster: r.try_get("cluster")?,
        engine_names: r.try_get("engine_names")?,
        made_version: r.try_get("made_version")?,
        error_reason: r.try_get("error_reason")?,
        message: r.try_get("message")?,
    })
}

pub(super) async fn pg_start_or_claim_copy_job(
    s: &PgDatabaseStore,
    new: &NewCopyJob,
    lease: Duration,
) -> Result<ClaimOutcome> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, new.tenant_id).await?;
    let node: Option<i32> =
        sqlx::query_scalar("select 1 from nodes where tenant_id = $1 and id = $2")
            .bind(new.tenant_id)
            .bind(new.node_id)
            .fetch_optional(&mut *tx)
            .await?;
    if node.is_none() {
        tx.commit().await?;
        return Ok(ClaimOutcome::Missing);
    }
    let token = Uuid::now_v7();
    let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
        "insert into database_copy_jobs \
         (tenant_id, node_id, kind, source_node_id, data, version_id, delivery_id, \
          actor_kind, actor, on_behalf_of, state, attempts, claim_token, lease_until) \
         values ($1, $2, $3, $4, $5::data_copy, $6, $7, $8, $9, $10, 'running', 1, $11, \
                 clock_timestamp() + make_interval(secs => $12)) \
         on conflict (tenant_id, node_id) do nothing \
         returning {JOB_COLUMNS}"
    )))
    .bind(new.tenant_id)
    .bind(new.node_id)
    .bind(new.kind.as_str())
    .bind(new.source_node_id)
    .bind(new.data.map(data_copy_name))
    .bind(new.version_id)
    .bind(new.delivery_id.map(|d| d.0))
    .bind(new.actor.actor.kind)
    .bind(new.actor.actor.id.0)
    .bind(new.actor.on_behalf_of.map(|u| u.0))
    .bind(token)
    .bind(lease.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(r) = inserted {
        tx.commit().await?;
        return Ok(ClaimOutcome::Claimed {
            job: job_row(&r)?,
            claim_token: token,
        });
    }
    // The row exists already: claim it only when its lease expired.
    let out = claim_in_tx(&mut tx, new.tenant_id, new.node_id, lease).await?;
    tx.commit().await?;
    Ok(out)
}

/// Takes a running job whose lease expired by the database's clock, or says how it stands.
async fn claim_in_tx(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    node: NodeId,
    lease: Duration,
) -> Result<ClaimOutcome> {
    let token = Uuid::now_v7();
    let claimed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "update database_copy_jobs \
         set claim_token = $3, \
             lease_until = clock_timestamp() + make_interval(secs => $4), \
             attempts = attempts + 1, \
             updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and lease_until <= clock_timestamp() \
         returning {JOB_COLUMNS}"
    )))
    .bind(tenant)
    .bind(node)
    .bind(token)
    .bind(lease.as_secs_f64())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(r) = claimed {
        return Ok(ClaimOutcome::Claimed {
            job: job_row(&r)?,
            claim_token: token,
        });
    }
    let existing = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {JOB_COLUMNS} from database_copy_jobs where tenant_id = $1 and node_id = $2"
    )))
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(r) = existing else {
        return Ok(ClaimOutcome::Missing);
    };
    let job = job_row(&r)?;
    Ok(if job.state == CopyJobState::Running {
        ClaimOutcome::Busy(job)
    } else {
        ClaimOutcome::Finished(job)
    })
}

pub(super) async fn pg_claim_expired_copy_job(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    lease: Duration,
) -> Result<ClaimOutcome> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let out = claim_in_tx(&mut tx, tenant, node, lease).await?;
    tx.commit().await?;
    Ok(out)
}

pub(super) async fn pg_renew_copy_lease(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    lease: Duration,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let done = sqlx::query(
        "update database_copy_jobs \
         set lease_until = clock_timestamp() + make_interval(secs => $4), updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and claim_token = $3 \
           and lease_until > clock_timestamp()",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
    .bind(lease.as_secs_f64())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn pg_add_copy_engine_name(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    cluster: &str,
    engine_name: &str,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let done = sqlx::query(
        "update database_copy_jobs \
         set cluster = $4, engine_names = engine_names || $5::text, updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and claim_token = $3 \
           and lease_until > clock_timestamp()",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
    .bind(cluster)
    .bind(engine_name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn pg_finish_copy_job(
    s: &PgDatabaseStore,
    claim_token: Uuid,
    row: &DatabaseRow,
    roles: &[EngineRole],
    columns: &[classes::ColumnRow],
    mut finish: CopyFinish<'_>,
    made: CopyMade<'_>,
) -> Result<FinishOutcome> {
    let tenant = row.tenant_id;
    let node = row.node_id;
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let held = sqlx::query(
        "update database_copy_jobs \
         set state = 'ready', claim_token = null, lease_until = null, \
             made_version = $4, message = $5, updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and claim_token = $3 \
           and lease_until > clock_timestamp()",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
    .bind(made.version)
    .bind(made.message)
    .execute(&mut *tx)
    .await?;
    // Not a purged node: its `purged` hook may be answered already, by a server of the previous
    // release. The lock keeps a purge out until the commit.
    let node_there: Option<i32> = sqlx::query_scalar(
        "select 1 from nodes n where n.tenant_id = $1 and n.id = $2 \
         and not exists (select 1 from nodes r where r.tenant_id = $1 and r.id = n.trash_root \
                         and r.id <> n.id and r.parent_id is null) \
         for share of n",
    )
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *tx)
    .await?;
    if held.rows_affected() == 0 || node_there.is_none() {
        tx.rollback().await?;
        return Ok(FinishOutcome::LeaseLost);
    }
    match &finish {
        CopyFinish::Empty => {
            insert_database_row(&mut tx, row, roles).await?;
            for c in columns {
                classes::postgres::insert_row(&mut tx, tenant, node, c).await?;
            }
        }
        CopyFinish::Branch { created, .. } => {
            insert_branch_rows(&mut tx, row, roles, columns, created).await?;
        }
        CopyFinish::Copy { history, .. } => {
            insert_copy_rows(&mut tx, row, roles, columns, *history).await?;
        }
    }
    finish.source_was_locked().await?;
    tx.commit().await?;
    Ok(FinishOutcome::Committed)
}

pub(super) async fn pg_stop_copy_job(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    stop: CopyStop<'_>,
) -> Result<bool> {
    let (state, reason, message, wait) = match stop {
        CopyStop::Failed { reason, message } => {
            (CopyJobState::Failed, Some(reason), Some(message), None)
        }
        CopyStop::Again(wait) => (CopyJobState::Running, None, None, Some(wait)),
        CopyStop::MadeElsewhere => (CopyJobState::Ready, None, None, None),
    };
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let done = sqlx::query(
        "update database_copy_jobs \
         set state = $4, error_reason = $5, claim_token = null, \
             lease_until = clock_timestamp() + make_interval(secs => $6), \
             message = $7, updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and claim_token = $3 \
           and lease_until > clock_timestamp()",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
    .bind(state.as_str())
    .bind(reason)
    .bind(wait.map(|w: Duration| w.as_secs_f64()))
    .bind(message)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn pg_get_copy_job(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Result<Option<CopyJob>> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {JOB_COLUMNS} from database_copy_jobs where tenant_id = $1 and node_id = $2"
    )))
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    row.as_ref().map(job_row).transpose()
}

/// A transaction that reads over all tenants (`ruum_is_system`), for the sweeps.
async fn begin_system(s: &PgDatabaseStore) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = s.pool.begin().await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

const DUE_JOBS: &str = "select tenant_id, node_id from database_copy_jobs \
     where state = 'running' and lease_until <= now() order by lease_until limit $1";

/// The engine names of every tenant's databases and of the running jobs.
pub(super) async fn pg_known_engine_names(s: &PgDatabaseStore) -> Result<Vec<String>> {
    let mut tx = begin_system(s).await?;
    let names = sqlx::query_scalar(
        "select engine_name from databases \
         union all \
         select unnest(engine_names) from database_copy_jobs where state = 'running'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(names)
}

/// The engine database of every `databases` row, of every tenant.
pub(super) async fn pg_database_refs(s: &PgDatabaseStore) -> Result<Vec<DatabaseRef>> {
    let mut tx = begin_system(s).await?;
    let rows: Vec<(Uuid, Uuid, String, String)> =
        sqlx::query_as("select tenant_id, node_id, cluster, engine_name from databases")
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(|(tenant_id, node_id, cluster, engine_name)| DatabaseRef {
            tenant_id,
            node_id,
            cluster,
            engine_name,
        })
        .collect())
}

pub(super) async fn pg_expired_copy_jobs(
    s: &PgDatabaseStore,
    limit: usize,
) -> Result<Vec<(TenantId, NodeId)>> {
    let mut tx = begin_system(s).await?;
    // `now()`, not `clock_timestamp()`: only a stable time can use the index
    // `database_copy_jobs_due_idx`. The claim checks the lease again.
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(DUE_JOBS)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(|(t, n)| (TenantId(t), NodeId(n)))
        .collect())
}

/// With `claim_token` it also ends the purge of the node, when the `purged` hook was delivered
/// already: a server of the previous release answers it while the job runs, and then only this
/// job kept the hidden tombstone. The lock of a hook that waits comes first, as in its delivery.
pub(super) async fn pg_delete_copy_job(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Option<Uuid>,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let hook_waits: Option<i32> = match claim_token {
        None => None,
        Some(_) => {
            sqlx::query_scalar(
                "select 1 from provider_deliveries where tenant_id = $1 and node_id = $2 \
                 and hook = 'purged' and delivered_at is null order by seq limit 1 for update",
            )
            .bind(tenant)
            .bind(node)
            .fetch_optional(&mut *tx)
            .await?
        }
    };
    let done = sqlx::query(
        "delete from database_copy_jobs where tenant_id = $1 and node_id = $2 \
         and ((state <> 'running' and $3::uuid is null) \
              or (state = 'running' and claim_token = $3 and lease_until > clock_timestamp()))",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
    .execute(&mut *tx)
    .await?;
    if claim_token.is_some()
        && done.rows_affected() == 1
        && hook_waits.is_none()
        && !crate::providers::postgres::finish_purge(&mut tx, tenant, node).await?
    {
        // The job stays, and its next holder tries again: a server of the previous release may
        // have written the row of the node a moment ago, and only this job leads to it.
        return Err(Error::Internal("the purge of a node did not end".into()));
    }
    let left: bool = sqlx::query_scalar(
        "select exists (select 1 from database_copy_jobs where tenant_id = $1 and node_id = $2)",
    )
    .bind(tenant)
    .bind(node)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(!left)
}

pub(super) async fn pg_list_copy_jobs_tenant(
    s: &PgDatabaseStore,
    tenant: TenantId,
) -> Result<Vec<CopyJob>> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {JOB_COLUMNS} from database_copy_jobs where tenant_id = $1 order by node_id"
    )))
    .bind(tenant)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.iter().map(job_row).collect()
}

pub(super) async fn pg_is_node_trashed(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let trashed: Option<bool> = sqlx::query_scalar(
        "select trashed_at is not null from nodes where tenant_id = $1 and id = $2",
    )
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(trashed.unwrap_or(false))
}

/// The hidden tombstone of a purged typed node has the root of the tenant as its trash root
/// (`nodes::postgres`).
pub(super) async fn pg_is_node_purged(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let there: bool = sqlx::query_scalar(
        "select exists (select 1 from nodes n where n.tenant_id = $1 and n.id = $2 \
         and not exists (select 1 from nodes r where r.tenant_id = $1 and r.id = n.trash_root \
                         and r.id <> n.id and r.parent_id is null))",
    )
    .bind(tenant)
    .bind(node)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(!there)
}

#[cfg(test)]
mod tests;
