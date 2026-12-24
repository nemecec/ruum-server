//! Durable provisioning and copy jobs (`database_copy_jobs`, migration 0089; card DB-COPY:
//! P-18, DB-5, DB-8, P-20).
//!
//! One row per database node being created (`empty`), branched (`branch`) or copied (`copy`).
//! A lease with the database's clock (`claim_token`, `lease_until`, checked with
//! `clock_timestamp()` on Postgres) decides which server does the work. Every state change and
//! the final commit (`finish_copy_job`) verify the lease, so a late server that lost its lease
//! changes nothing. A staged engine database (`staged_cluster`, `staged_engine_name`) from an
//! abandoned attempt is dropped before any retry, on failure and on purge, and is never given out.

use super::{
    BranchCreated, CopiedHistory, DatabaseRow, MemoryDatabaseStore, PgDatabaseStore, backups,
    classes, copy_applied_migrations, data_copy_from, data_copy_name, insert_database_row,
    migrations,
};
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::error::{Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::providers::{DataCopy, DeliveryId};
use ruum_dbengine::EngineRole;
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
    pub trashed: bool,
    pub attempts: i32,
    pub claim_token: Option<Uuid>,
    /// True when the job's lease has not expired according to the database's clock.
    pub lease_live: bool,
    pub staged_cluster: Option<String>,
    pub staged_engine_name: Option<String>,
    pub error_reason: Option<String>,
    pub ready_message: Option<String>,
}

/// Outcome of starting or claiming a copy job.
#[derive(Clone, Debug)]
pub enum ClaimOutcome {
    /// This server holds the lease (`claim_token`) and owns the job now.
    Claimed { job: CopyJob, claim_token: Uuid },
    /// Another server currently holds a live lease on this job.
    Busy(CopyJob),
    /// The job already ended (`ready` or `failed`).
    Finished(CopyJob),
    /// No job row exists for this node.
    Missing,
}

/// What a leased copy job writes alongside the `databases` row when it commits.
#[derive(Clone, Debug)]
pub enum CopyFinish<'a> {
    Empty,
    Branch(&'a BranchCreated),
    Copy(CopiedHistory),
}

/// Outcome of [`super::DatabaseStore::finish_copy_job`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishOutcome {
    /// The `databases` row and related metadata committed atomically. `trashed` is true when the
    /// target node was trashed before or during provisioning (P-20).
    Committed { trashed: bool },
    /// This server lost its lease (expired, taken over, finished, or target purged). Nothing was
    /// written; the caller must drop its engine database and report no status.
    LeaseLost,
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
    trashed: bool,
    attempts: i32,
    claim_token: Option<Uuid>,
    lease_until: Option<OffsetDateTime>,
    staged_cluster: Option<String>,
    staged_engine_name: Option<String>,
    error_reason: Option<String>,
    ready_message: Option<String>,
    updated_at: OffsetDateTime,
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
            trashed: self.trashed,
            attempts: self.attempts,
            claim_token: self.claim_token,
            lease_live: self.state == CopyJobState::Running
                && self.lease_until.is_some_and(|t| t > now),
            staged_cluster: self.staged_cluster.clone(),
            staged_engine_name: self.staged_engine_name.clone(),
            error_reason: self.error_reason.clone(),
            ready_message: self.ready_message.clone(),
        }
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
}

pub(super) fn mem_start_or_claim_copy_job(
    s: &MemoryDatabaseStore,
    new: &NewCopyJob,
    lease: Duration,
) -> ClaimOutcome {
    let now = crate::now();
    let until = now + time_duration(lease);
    let node_trashed = s
        .nodes
        .peek(new.node_id)
        .filter(|n| n.tenant_id == new.tenant_id)
        .is_some_and(|n| n.trashed_at.is_some());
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
        existing.updated_at = now;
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
        trashed: node_trashed,
        attempts: 1,
        claim_token: Some(token),
        lease_until: Some(until),
        staged_cluster: None,
        staged_engine_name: None,
        error_reason: None,
        ready_message: None,
        updated_at: now,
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
    job.updated_at = now;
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
    job.updated_at = now;
    true
}

pub(super) fn mem_record_copy_stage(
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
    job.staged_cluster = Some(cluster.to_string());
    job.staged_engine_name = Some(engine_name.to_string());
    job.updated_at = now;
    true
}

pub(super) fn mem_clear_copy_stage(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
) -> bool {
    let now = crate::now();
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get_mut(&(tenant, node)) else {
        return false;
    };
    if !job.holds_lease(claim_token, now) {
        return false;
    }
    job.staged_cluster = None;
    job.staged_engine_name = None;
    job.updated_at = now;
    true
}

pub(super) fn mem_finish_copy_job(
    s: &MemoryDatabaseStore,
    claim_token: Uuid,
    row: &DatabaseRow,
    roles: &[EngineRole],
    columns: &[classes::ColumnRow],
    finish: CopyFinish<'_>,
    ready_message: Option<&str>,
) -> Result<FinishOutcome> {
    let now = crate::now();
    let tenant = row.tenant_id;
    let node = row.node_id;
    let Some(target_node) = s.nodes.peek(node).filter(|n| n.tenant_id == tenant) else {
        return Ok(FinishOutcome::LeaseLost);
    };
    let node_trashed = target_node.trashed_at.is_some();
    let source_revision = match finish {
        CopyFinish::Branch(_) => {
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
    let job_trashed = job.trashed;
    if inner.rows.contains_key(&key) {
        return Err(Error::api(
            ErrorCode::Conflict,
            format!("database {node} has a row"),
        ));
    }
    match finish {
        CopyFinish::Empty => {
            if !columns.is_empty() {
                s.columns.put_new(tenant, node, columns)?;
            }
            inner.rows.insert(key, (row.clone(), roles.to_vec()));
            inner.nodes.entry(key).or_insert(row.engine);
        }
        CopyFinish::Branch(created) => {
            s.columns.put_new(tenant, node, columns)?;
            if let Some(source) = row.branch_of {
                migrations::store::mem_copy_applied(
                    &mut inner.migrations,
                    tenant,
                    source,
                    node,
                    None,
                );
            }
            inner.rows.insert(key, (row.clone(), roles.to_vec()));
            inner.nodes.entry(key).or_insert(row.engine);
            inner.branches.insert(key);
            if let Some(m) = &created.masked_as {
                inner.masked_as.insert(key, m.clone());
            }
            s.journal.append(
                &created.context(tenant),
                created.entry(row, source_revision.unwrap_or(1), now),
            )?;
        }
        CopyFinish::Copy(history) => {
            if !columns.is_empty() {
                s.columns.put_new(tenant, node, columns)?;
            }
            inner.rows.insert(key, (row.clone(), roles.to_vec()));
            inner.nodes.entry(key).or_insert(row.engine);
            let (source, ids) = match history {
                CopiedHistory::Of(source) => (Some(source), None),
                CopiedHistory::At { source, point } => {
                    let known = inner.point_facts.get(&point).and_then(|f| f.applied.clone());
                    match known {
                        Some(ids) => (Some(source), Some(ids)),
                        None => (None, None),
                    }
                }
            };
            if let Some(source) = source {
                migrations::store::mem_copy_applied(
                    &mut inner.migrations,
                    tenant,
                    source,
                    node,
                    ids.as_deref(),
                );
            }
        }
    }
    if let Some(job) = inner.copy_jobs.get_mut(&key) {
        job.state = CopyJobState::Ready;
        job.claim_token = None;
        job.lease_until = None;
        job.staged_cluster = None;
        job.staged_engine_name = None;
        job.ready_message = ready_message.map(str::to_owned);
        job.updated_at = now;
    }
    Ok(FinishOutcome::Committed {
        trashed: job_trashed || node_trashed,
    })
}

pub(super) fn mem_fail_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    reason: &str,
    final_fail: bool,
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
    job.staged_cluster = None;
    job.staged_engine_name = None;
    if final_fail {
        job.state = CopyJobState::Failed;
        job.error_reason = Some(reason.to_string());
    }
    job.updated_at = now;
    true
}

pub(super) fn mem_mark_copy_job_trashed(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    trashed: bool,
) -> bool {
    let mut inner = s.lock();
    let Some(job) = inner.copy_jobs.get_mut(&(tenant, node)) else {
        return false;
    };
    job.trashed = trashed;
    job.updated_at = crate::now();
    true
}

pub(super) fn mem_get_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Option<CopyJob> {
    let now = crate::now();
    s.lock()
        .copy_jobs
        .get(&(tenant, node))
        .map(|j| j.view(now))
}

pub(super) fn mem_expired_copy_jobs(
    s: &MemoryDatabaseStore,
    limit: usize,
) -> Vec<(TenantId, NodeId)> {
    let now = crate::now();
    let inner = s.lock();
    let mut due: Vec<(&MemCopyJob, (Option<OffsetDateTime>, OffsetDateTime))> = inner
        .copy_jobs
        .values()
        .filter(|j| j.state == CopyJobState::Running && j.lease_until.is_none_or(|t| t <= now))
        .map(|j| (j, (j.lease_until, j.updated_at)))
        .collect();
    due.sort_by_key(|(_, k)| *k);
    due.into_iter()
        .take(limit)
        .map(|(j, _)| (j.tenant_id, j.node_id))
        .collect()
}

pub(super) fn mem_delete_copy_job(
    s: &MemoryDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Option<CopyJob> {
    let now = crate::now();
    s.lock()
        .copy_jobs
        .remove(&(tenant, node))
        .map(|j| j.view(now))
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

// ---------------------------------------------------------------------------- postgres

const JOB_COLUMNS: &str = "tenant_id, node_id, kind, source_node_id, data::text as data, \
    version_id, delivery_id, actor_kind, actor, on_behalf_of, state, trashed, attempts, \
    claim_token, coalesce(state = 'running' and lease_until > clock_timestamp(), false) as lease_live, \
    staged_cluster, staged_engine_name, error_reason, ready_message";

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
        trashed: r.try_get("trashed")?,
        attempts: r.try_get("attempts")?,
        claim_token: r.try_get("claim_token")?,
        lease_live: r.try_get("lease_live")?,
        staged_cluster: r.try_get("staged_cluster")?,
        staged_engine_name: r.try_get("staged_engine_name")?,
        error_reason: r.try_get("error_reason")?,
        ready_message: r.try_get("ready_message")?,
    })
}

pub(super) async fn pg_start_or_claim_copy_job(
    s: &PgDatabaseStore,
    new: &NewCopyJob,
    lease: Duration,
) -> Result<ClaimOutcome> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, new.tenant_id).await?;
    let node_trashed: Option<bool> = sqlx::query_scalar(
        "select trashed_at is not null from nodes where tenant_id = $1 and id = $2",
    )
    .bind(new.tenant_id)
    .bind(new.node_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(node_trashed) = node_trashed else {
        tx.commit().await?;
        return Ok(ClaimOutcome::Missing);
    };
    let token = Uuid::now_v7();
    let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
        "insert into database_copy_jobs \
         (tenant_id, node_id, kind, source_node_id, data, version_id, delivery_id, \
          actor_kind, actor, on_behalf_of, state, trashed, attempts, claim_token, lease_until) \
         values ($1, $2, $3, $4, $5::data_copy, $6, $7, $8, $9, $10, 'running', $11, 1, $12, \
                 clock_timestamp() + make_interval(secs => $13)) \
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
    .bind(node_trashed)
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
    // Row already exists: claim it only if it is still running and its lease has expired
    // according to the database's clock.
    let claimed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "update database_copy_jobs \
         set claim_token = $3, \
             lease_until = clock_timestamp() + make_interval(secs => $4), \
             attempts = attempts + 1, \
             updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' \
           and (lease_until is null or lease_until <= clock_timestamp()) \
         returning {JOB_COLUMNS}"
    )))
    .bind(new.tenant_id)
    .bind(new.node_id)
    .bind(token)
    .bind(lease.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(r) = claimed {
        tx.commit().await?;
        return Ok(ClaimOutcome::Claimed {
            job: job_row(&r)?,
            claim_token: token,
        });
    }
    let existing = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {JOB_COLUMNS} from database_copy_jobs where tenant_id = $1 and node_id = $2"
    )))
    .bind(new.tenant_id)
    .bind(new.node_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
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
    let token = Uuid::now_v7();
    let claimed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "update database_copy_jobs \
         set claim_token = $3, \
             lease_until = clock_timestamp() + make_interval(secs => $4), \
             attempts = attempts + 1, \
             updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' \
           and (lease_until is null or lease_until <= clock_timestamp()) \
         returning {JOB_COLUMNS}"
    )))
    .bind(tenant)
    .bind(node)
    .bind(token)
    .bind(lease.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(r) = claimed {
        tx.commit().await?;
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
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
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

pub(super) async fn pg_record_copy_stage(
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
         set staged_cluster = $4, staged_engine_name = $5, updated_at = now() \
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

pub(super) async fn pg_clear_copy_stage(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let done = sqlx::query(
        "update database_copy_jobs \
         set staged_cluster = null, staged_engine_name = null, updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and claim_token = $3 \
           and lease_until > clock_timestamp()",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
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
    finish: CopyFinish<'_>,
    ready_message: Option<&str>,
) -> Result<FinishOutcome> {
    let tenant = row.tenant_id;
    let node = row.node_id;
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let job_trashed: Option<bool> = sqlx::query_scalar(
        "update database_copy_jobs \
         set state = 'ready', claim_token = null, lease_until = null, \
             staged_cluster = null, staged_engine_name = null, \
             ready_message = $4, updated_at = now() \
         where tenant_id = $1 and node_id = $2 \
           and state = 'running' and claim_token = $3 \
           and lease_until > clock_timestamp() \
         returning trashed",
    )
    .bind(tenant)
    .bind(node)
    .bind(claim_token)
    .bind(ready_message)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(job_trashed) = job_trashed else {
        tx.rollback().await?;
        return Ok(FinishOutcome::LeaseLost);
    };
    let node_trashed: Option<bool> = sqlx::query_scalar(
        "select trashed_at is not null from nodes where tenant_id = $1 and id = $2 for share",
    )
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(node_trashed) = node_trashed else {
        tx.rollback().await?;
        return Ok(FinishOutcome::LeaseLost);
    };
    insert_database_row(&mut tx, row, roles).await?;
    match finish {
        CopyFinish::Empty => {
            for c in columns {
                classes::postgres::insert_row(&mut tx, tenant, node, c).await?;
            }
        }
        CopyFinish::Branch(created) => {
            let Some(source) = row.branch_of else {
                return Err(Error::Internal(
                    "finish_copy_job(Branch) of a row without branch_of".into(),
                ));
            };
            copy_applied_migrations(&mut tx, tenant, source, node, None).await?;
            if let Some(m) = &created.masked_as {
                sqlx::query(
                    "update databases set mask_plan = $3 where tenant_id = $1 and node_id = $2",
                )
                .bind(tenant)
                .bind(node)
                .bind(sqlx::types::Json(m))
                .execute(&mut *tx)
                .await?;
            }
            for c in columns {
                classes::postgres::insert_row(&mut tx, tenant, node, c).await?;
            }
            let revision: i64 =
                sqlx::query_scalar("select revision from nodes where tenant_id = $1 and id = $2")
                    .bind(tenant)
                    .bind(source)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| Error::not_found("database"))?;
            let branch_at: OffsetDateTime = sqlx::query_scalar(
                "select branch_at from databases where tenant_id = $1 and node_id = $2",
            )
            .bind(tenant)
            .bind(node)
            .fetch_one(&mut *tx)
            .await?;
            crate::journal::postgres::append(
                &mut tx,
                &created.context(tenant),
                created.entry(row, revision, branch_at),
            )
            .await?;
        }
        CopyFinish::Copy(history) => {
            for c in columns {
                classes::postgres::insert_row(&mut tx, tenant, node, c).await?;
            }
            match history {
                CopiedHistory::Of(source) => {
                    copy_applied_migrations(&mut tx, tenant, source, node, None).await?;
                }
                CopiedHistory::At { source, point } => {
                    let facts = backups::pg_point_facts(&mut tx, tenant, source, point).await?;
                    if let Some(ids) = facts.applied {
                        copy_applied_migrations(&mut tx, tenant, source, node, Some(&ids)).await?;
                    }
                }
            }
        }
    }
    tx.commit().await?;
    Ok(FinishOutcome::Committed {
        trashed: job_trashed || node_trashed,
    })
}

pub(super) async fn pg_fail_copy_job(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    claim_token: Uuid,
    reason: &str,
    final_fail: bool,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let done = if final_fail {
        sqlx::query(
            "update database_copy_jobs \
             set state = 'failed', claim_token = null, lease_until = null, \
                 staged_cluster = null, staged_engine_name = null, \
                 error_reason = $4, updated_at = now() \
             where tenant_id = $1 and node_id = $2 \
               and state = 'running' and claim_token = $3 \
               and lease_until > clock_timestamp()",
        )
        .bind(tenant)
        .bind(node)
        .bind(claim_token)
        .bind(reason)
        .execute(&mut *tx)
        .await?
    } else {
        sqlx::query(
            "update database_copy_jobs \
             set claim_token = null, lease_until = null, \
                 staged_cluster = null, staged_engine_name = null, \
                 updated_at = now() \
             where tenant_id = $1 and node_id = $2 \
               and state = 'running' and claim_token = $3 \
               and lease_until > clock_timestamp()",
        )
        .bind(tenant)
        .bind(node)
        .bind(claim_token)
        .execute(&mut *tx)
        .await?
    };
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn pg_mark_copy_job_trashed(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
    trashed: bool,
) -> Result<bool> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let done = sqlx::query(
        "update database_copy_jobs set trashed = $3, updated_at = now() \
         where tenant_id = $1 and node_id = $2",
    )
    .bind(tenant)
    .bind(node)
    .bind(trashed)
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

pub(super) async fn pg_expired_copy_jobs(
    s: &PgDatabaseStore,
    limit: usize,
) -> Result<Vec<(TenantId, NodeId)>> {
    let mut tx = s.pool.begin().await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select tenant_id, node_id from database_copy_jobs \
         where state = 'running' and (lease_until is null or lease_until <= clock_timestamp()) \
         order by lease_until nulls first, updated_at \
         limit $1",
    )
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(|(t, n)| (TenantId(t), NodeId(n)))
        .collect())
}

pub(super) async fn pg_delete_copy_job(
    s: &PgDatabaseStore,
    tenant: TenantId,
    node: NodeId,
) -> Result<Option<CopyJob>> {
    let mut tx = crate::journal::postgres::begin_tenant(&s.pool, tenant).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "delete from database_copy_jobs where tenant_id = $1 and node_id = $2 \
         returning {JOB_COLUMNS}"
    )))
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    row.as_ref().map(job_row).transpose()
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

#[cfg(test)]
mod tests {
    //! Card DB-COPY: durable copy/provisioning jobs on both stores (memory and Postgres),
    //! kills at every step, trash while provisioning (P-20), two servers making one copy (DB-8),
    //! late-server lease fencing, abandoned half-copy cleanup, personal-data purge & orphan
    //! sweep (T-192 part 2), DB-4 size recheck under lock, and DB-10 clear branch failure text.

    use super::*;
    use crate::databases::branches::CreateBranch;
    use crate::databases::provider::{
        CopyKillPoint, DatabaseProvider, MESSAGE_BRANCH_FAILED, MESSAGE_COPY_FAILED,
        MAX_COPY_ATTEMPTS, NoPlatformCalls, ProviderDeps, REASON_BRANCH_FAILED, REASON_COPY_FAILED,
        REASON_IN_TRASH,
    };
    use crate::databases::tests::{World, ctx, settled, world};
    use crate::databases::{CreateDatabase, DatabaseStore, NODE_TYPE, PROVIDER_ID};
    use crate::nodes::{CopyRequest, NewTyped, OnConflict, RestoreRequest};
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    use crate::providers::reconciler::Reconciler;
    use crate::providers::store::StoreReports;
    use crate::providers::{Provider, ProviderRegistry, ProviderState};
    use ruum_dbengine::{
        EngineKind, MigrationRequest, NewDatabase, RoleKind, RoleRef, StatementMode,
        StatementRequest,
    };
    use serde_json::json;
    use std::sync::Arc;

    /// A ready SQLite source database with one table `people (email text)` and one row.
    async fn source_db(w: &World, name: &str) -> NodeId {
        let a = ctx(w.team.id, w.alice);
        let id = w
            .s
            .databases
            .create(
                &a,
                CreateDatabase {
                    parent_id: w.folder,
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
                &crate::databases::query::interim_catalog_sync(EngineKind::Sqlite, &manifest),
            )
            .await
            .unwrap();
        id
    }

    async fn deliver(w: &World) {
        DeliveryWorker::new(
            w.s.typed_nodes.clone(),
            w.s.providers.clone(),
            Backoff::default(),
        )
        .run_once(100)
        .await
        .unwrap();
    }

    /// Builds a fresh `DatabaseProvider` (simulating a second replica or a restarted server with
    /// empty in-memory state) sharing the same durable store and engine as `w`.
    fn fresh_provider(w: &World, max_branch_source_bytes: i64) -> Arc<DatabaseProvider> {
        let d = w.s.databases.deps();
        let platform: Arc<dyn crate::providers::PlatformApi> = Arc::new(StoreReports::new(
            d.typed.clone(),
            Arc::new(NoPlatformCalls),
        ));
        Arc::new(DatabaseProvider::new(ProviderDeps {
            engines: d.engines.clone(),
            keys: w.s.tenant_keys.clone(),
            store: d.store.clone(),
            typed: d.typed.clone(),
            platform,
            masking: d.masking.clone(),
            columns: d.columns.clone(),
            max_branch_source_bytes,
        }))
    }

    fn reconciler_with(w: &World, provider: Arc<DatabaseProvider>) -> Reconciler {
        let mut reg = ProviderRegistry::new();
        reg.register(provider).unwrap();
        Reconciler::new(w.s.typed_nodes.clone(), Arc::new(reg)).settled(Duration::ZERO)
    }

    async fn wait_for_engine_count(
        engine: &Arc<dyn ruum_dbengine::DatabaseEngine>,
        tenant: TenantId,
        node: NodeId,
        want: usize,
    ) {
        for _ in 0..200 {
            if engine
                .list_databases(Some(tenant.0), Some(node.0))
                .await
                .unwrap()
                .len()
                == want
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("engine count for {node} did not reach {want}");
    }

    async fn wait_for_job_change<F>(check: F)
    where
        F: Fn() -> bool,
    {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition did not settle in time");
    }

    async fn read_emails(w: &World, id: NodeId) -> Vec<String> {
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        let key = w
            .s
            .tenant_keys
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

    /// P-18, DB-5, Rules 1 & 3: a server killed at EVERY step of a copy recovers on a fresh
    /// server (empty in-memory state) to `ready` or `failed`, never stays `provisioning`, and
    /// drops any abandoned half copy before retrying.
    #[tokio::test]
    async fn copy_survives_kill_at_every_step() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = source_db(&w, "Source").await;
        let engine = w.s.database_engines.get(EngineKind::Sqlite).unwrap().clone();

        // 1. Killed right after claim, before engine copy.
        {
            w.s.databases
                .deps()
                .provider
                .kill_next_copy_at(CopyKillPoint::BeforeEngine);
            let target = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
            deliver(&w).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Provisioning
            );
            assert!(
                engine
                    .list_databases(Some(w.team.id.0), Some(target.0))
                    .await
                    .unwrap()
                    .is_empty()
            );
            w.handles.databases.expire_copy_lease(w.team.id, target);
            let restarted = fresh_provider(&w, crate::databases::DatabaseSettings::default().max_branch_source_bytes);
            assert_eq!(restarted.sweep_copy_jobs().await.unwrap(), 1);
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Ready
            );
            assert_eq!(read_emails(&w, target).await, vec!["alice@example.com"]);
            assert_eq!(
                engine
                    .list_databases(Some(w.team.id.0), Some(target.0))
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }

        // 2. Killed right after `engine.copy_database`, BEFORE `record_copy_stage`.
        {
            w.s.databases
                .deps()
                .provider
                .kill_next_copy_at(CopyKillPoint::AfterEngineBeforeStage);
            let target = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
            deliver(&w).await;
            wait_for_engine_count(&engine, w.team.id, target, 1).await;
            let abandoned = engine
                .list_databases(Some(w.team.id.0), Some(target.0))
                .await
                .unwrap();
            assert_eq!(abandoned.len(), 1);
            let abandoned_name = abandoned[0].engine_name.clone();
            let job = w
                .handles
                .databases
                .get_copy_job(w.team.id, target)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.staged_engine_name, None);
            assert!(w.handles.databases.get(w.team.id, target).await.unwrap().is_none());

            w.handles.databases.expire_copy_lease(w.team.id, target);
            let restarted = fresh_provider(&w, crate::databases::DatabaseSettings::default().max_branch_source_bytes);
            assert_eq!(restarted.sweep_copy_jobs().await.unwrap(), 1);
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Ready
            );
            let final_dbs = engine
                .list_databases(Some(w.team.id.0), Some(target.0))
                .await
                .unwrap();
            assert_eq!(final_dbs.len(), 1, "abandoned half copy must be dropped");
            assert_ne!(
                final_dbs[0].engine_name, abandoned_name,
                "abandoned half copy must never be given out"
            );
            assert_eq!(read_emails(&w, target).await, vec!["alice@example.com"]);
        }

        // 3. Killed right after `record_copy_stage`, BEFORE `finish_copy_job`.
        {
            w.s.databases
                .deps()
                .provider
                .kill_next_copy_at(CopyKillPoint::AfterStageBeforeFinish);
            let target = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
            deliver(&w).await;
            wait_for_job_change(|| {
                w.handles
                    .databases
                    .lock()
                    .copy_jobs
                    .get(&(w.team.id, target))
                    .is_some_and(|j| j.staged_engine_name.is_some())
            })
            .await;
            let staged_name = w
                .handles
                .databases
                .get_copy_job(w.team.id, target)
                .await
                .unwrap()
                .unwrap()
                .staged_engine_name
                .unwrap();

            w.handles.databases.expire_copy_lease(w.team.id, target);
            let restarted = fresh_provider(&w, crate::databases::DatabaseSettings::default().max_branch_source_bytes);
            assert_eq!(restarted.sweep_copy_jobs().await.unwrap(), 1);
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Ready
            );
            let final_dbs = engine
                .list_databases(Some(w.team.id.0), Some(target.0))
                .await
                .unwrap();
            assert_eq!(final_dbs.len(), 1, "staged abandoned copy must be dropped");
            assert_ne!(
                final_dbs[0].engine_name, staged_name,
                "staged abandoned copy must never be given out"
            );
        }

        // 4. Killed right after `finish_copy_job` committed, BEFORE `report_status`.
        {
            w.s.databases
                .deps()
                .provider
                .kill_next_copy_at(CopyKillPoint::AfterFinishBeforeReport);
            let target = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
            deliver(&w).await;
            wait_for_job_change(|| {
                w.handles
                    .databases
                    .lock()
                    .rows
                    .contains_key(&(w.team.id, target))
            })
            .await;
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Provisioning
            );
            let restarted = fresh_provider(&w, crate::databases::DatabaseSettings::default().max_branch_source_bytes);
            let round = reconciler_with(&w, restarted).run_once().await.unwrap();
            assert_eq!(round.stored, 1);
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Ready
            );
        }

        // 5. Killed right after `fail_copy_job` marked `failed`, BEFORE `report_status`.
        {
            let doomed_src = source_db(&w, "Doomed").await;
            let target = w
                .s
                .nodes
                .copy(&a, doomed_src, copy_to(w.folder))
                .await
                .unwrap()
                .value
                .id;
            // Remove source's databases row before the copy hook runs so the copy fails permanently.
            w.handles
                .databases
                .delete(w.team.id, doomed_src)
                .await
                .unwrap();
            w.s.databases
                .deps()
                .provider
                .kill_next_copy_at(CopyKillPoint::AfterFailBeforeReport);
            deliver(&w).await;
            wait_for_job_change(|| {
                w.handles
                    .databases
                    .lock()
                    .copy_jobs
                    .get(&(w.team.id, target))
                    .is_some_and(|j| j.state == CopyJobState::Failed)
            })
            .await;
            assert_eq!(
                w.s.databases.get(&a, target).await.unwrap().status.state,
                ProviderState::Provisioning
            );
            let restarted = fresh_provider(&w, crate::databases::DatabaseSettings::default().max_branch_source_bytes);
            let round = reconciler_with(&w, restarted).run_once().await.unwrap();
            assert_eq!(round.stored, 1);
            let db = w.s.databases.get(&a, target).await.unwrap();
            assert_eq!(db.status.state, ProviderState::Failed);
            assert_eq!(db.status.reason.as_deref(), Some(REASON_COPY_FAILED));
            assert_eq!(db.status.message.as_deref(), Some(MESSAGE_COPY_FAILED));
        }

        // 6. Repeated crashes cap out at `MAX_COPY_ATTEMPTS` and end `failed`, never stuck.
        {
            let target = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
            w.s.databases
                .deps()
                .provider
                .kill_next_copy_at(CopyKillPoint::BeforeEngine);
            deliver(&w).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let restarted = fresh_provider(&w, crate::databases::DatabaseSettings::default().max_branch_source_bytes);
            for _ in 1..MAX_COPY_ATTEMPTS {
                w.handles.databases.expire_copy_lease(w.team.id, target);
                restarted.kill_next_copy_at(CopyKillPoint::BeforeEngine);
                assert_eq!(restarted.sweep_copy_jobs().await.unwrap(), 1);
            }
            // Attempt MAX_COPY_ATTEMPTS + 1 exceeds the cap and transitions to `failed`.
            w.handles.databases.expire_copy_lease(w.team.id, target);
            assert_eq!(restarted.sweep_copy_jobs().await.unwrap(), 1);
            let db = w.s.databases.get(&a, target).await.unwrap();
            assert_eq!(db.status.state, ProviderState::Failed);
            assert_eq!(db.status.reason.as_deref(), Some(REASON_COPY_FAILED));
        }
    }

    /// P-20: a copy trashed while `provisioning` (either mid-copy or before the `copied` hook
    /// runs) finishes as `suspended` (`in_trash`), never `ready`, and becomes `ready` when
    /// restored from the trash.
    #[tokio::test]
    async fn copy_trashed_on_the_way_ends_suspended() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = source_db(&w, "TrashSrc").await;

        // Case A: trashed mid-copy (killed at stage, trashed, then recovered).
        w.s.databases
            .deps()
            .provider
            .kill_next_copy_at(CopyKillPoint::AfterStageBeforeFinish);
        let target = w
            .s
            .nodes
            .copy(&a, src, copy_to(w.folder))
            .await
            .unwrap()
            .value
            .id;
        deliver(&w).await;
        wait_for_job_change(|| {
            w.handles
                .databases
                .lock()
                .copy_jobs
                .get(&(w.team.id, target))
                .is_some_and(|j| j.staged_engine_name.is_some())
        })
        .await;
        w.s.nodes.trash(&a, target, None).await.unwrap();
        deliver(&w).await;
        assert!(
            w.handles
                .databases
                .get_copy_job(w.team.id, target)
                .await
                .unwrap()
                .unwrap()
                .trashed
        );
        w.handles.databases.expire_copy_lease(w.team.id, target);
        let restarted = fresh_provider(
            &w,
            crate::databases::DatabaseSettings::default().max_branch_source_bytes,
        );
        assert_eq!(restarted.sweep_copy_jobs().await.unwrap(), 1);
        let row = w
            .s
            .typed_nodes
            .get(w.team.id, target)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state, ProviderState::Suspended);
        assert_eq!(row.reason.as_deref(), Some(REASON_IN_TRASH));

        // Restoring from trash makes it `ready`.
        w.s.nodes
            .restore(&a, target, RestoreRequest::default())
            .await
            .unwrap();
        deliver(&w).await;
        let row = w
            .s
            .typed_nodes
            .get(w.team.id, target)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state, ProviderState::Ready);

        // Case B: trashed BEFORE `copied` hook runs.
        let target2 = w
            .s
            .nodes
            .copy(&a, src, copy_to(w.folder))
            .await
            .unwrap()
            .value
            .id;
        w.s.nodes.trash(&a, target2, None).await.unwrap();
        deliver(&w).await;
        let db2 = settled(&w.s, &a, target2).await;
        assert_eq!(db2.status.state, ProviderState::Suspended);
        assert_eq!(db2.status.reason.as_deref(), Some(REASON_IN_TRASH));
        let typed2 = w
            .s
            .typed_nodes
            .get(w.team.id, target2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(typed2.state, ProviderState::Suspended);
    }

    /// DB-8 & Rule 1: two servers make one copy, and a second server's reconciler sees
    /// `provisioning` (not `404`) so it never sends `createTypedNode(Source::Empty)` and never
    /// fails a branch running on another server.
    #[tokio::test]
    async fn two_servers_make_one_copy_and_reconciler_does_not_fail_running_branch() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = source_db(&w, "MultiServer").await;
        let engine = w.s.database_engines.get(EngineKind::Sqlite).unwrap().clone();

        // Server A starts a branch and holds a live lease (simulated pause at stage).
        w.s.databases
            .deps()
            .provider
            .kill_next_copy_at(CopyKillPoint::AfterStageBeforeFinish);
        let branch = w
            .s
            .databases
            .create_branch(
                &a,
                src,
                CreateBranch {
                    name: "dev".into(),
                    data: DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        wait_for_job_change(|| {
            w.handles
                .databases
                .lock()
                .copy_jobs
                .get(&(w.team.id, branch))
                .is_some_and(|j| j.staged_engine_name.is_some())
        })
        .await;

        // Server B (separate provider with empty in-memory map) runs reconciler AND receives a
        // duplicate `create_typed_node` while Server A's lease is live.
        let server_b = fresh_provider(
            &w,
            crate::databases::DatabaseSettings::default().max_branch_source_bytes,
        );
        let round = reconciler_with(&w, server_b.clone())
            .run_once()
            .await
            .unwrap();
        assert_eq!(round.created, 0, "reconciler must not resend create");
        assert_eq!(round.failed, 0, "reconciler must not fail a running branch");
        assert_eq!(
            w.s.databases.get(&a, branch).await.unwrap().status.state,
            ProviderState::Provisioning
        );

        let typed = w
            .s
            .typed_nodes
            .get(w.team.id, branch)
            .await
            .unwrap()
            .unwrap();
        let manifest = w
            .handles
            .databases
            .manifest(w.team.id, typed.desired_version)
            .await
            .unwrap()
            .unwrap();
        let dup = server_b
            .create_typed_node(
                crate::providers::DeliveryId::new(),
                crate::providers::CreateTypedNodeRequest {
                    tenant_id: w.team.id,
                    node_id: branch,
                    parent_id: Some(src),
                    type_name: NODE_TYPE.into(),
                    version_id: typed.desired_version,
                    manifest,
                    source: crate::providers::Source::Branch {
                        node_id: src,
                        data: DataCopy::Full,
                    },
                    by: a.actor.into(),
                },
            )
            .await
            .unwrap();
        assert!(!dup.is_done());
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Still only one engine DB (Server B saw Busy and started nothing).
        assert_eq!(
            engine
                .list_databases(Some(w.team.id.0), Some(branch.0))
                .await
                .unwrap()
                .len(),
            1
        );

        // Once Server A's lease expires, Server B sweeps it cleanly and leaves exactly one DB.
        w.handles.databases.expire_copy_lease(w.team.id, branch);
        assert_eq!(server_b.sweep_copy_jobs().await.unwrap(), 1);
        assert_eq!(
            w.s.databases.get(&a, branch).await.unwrap().status.state,
            ProviderState::Ready
        );
        assert_eq!(
            engine
                .list_databases(Some(w.team.id.0), Some(branch.0))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    /// Rule 2: a late server that lost its lease cannot renew, stage, clear, commit, or fail
    /// the job — it changes nothing.
    #[tokio::test]
    async fn late_server_that_lost_its_lease_changes_nothing() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = source_db(&w, "FenceSrc").await;
        let target = w
            .s
            .nodes
            .copy(&a, src, copy_to(w.folder))
            .await
            .unwrap()
            .value
            .id;
        let typed = w
            .s
            .typed_nodes
            .get(w.team.id, target)
            .await
            .unwrap()
            .unwrap();
        let new_job = NewCopyJob {
            tenant_id: w.team.id,
            node_id: target,
            kind: CopyJobKind::Copy,
            source_node_id: Some(src),
            data: Some(DataCopy::Full),
            version_id: typed.desired_version,
            delivery_id: None,
            actor: a.actor,
        };
        let ClaimOutcome::Claimed {
            claim_token: token_a,
            ..
        } = w
            .handles
            .databases
            .start_or_claim_copy_job(&new_job, Duration::from_secs(60))
            .await
            .unwrap()
        else {
            panic!("server A should claim");
        };

        // Server A stalls and its lease expires; Server B claims the job.
        w.handles.databases.expire_copy_lease(w.team.id, target);
        let ClaimOutcome::Claimed {
            claim_token: token_b,
            ..
        } = w
            .handles
            .databases
            .claim_expired_copy_job(w.team.id, target, Duration::from_secs(60))
            .await
            .unwrap()
        else {
            panic!("server B should claim expired job");
        };
        assert_ne!(token_a, token_b);
        assert!(
            w.handles
                .databases
                .record_copy_stage(w.team.id, target, token_b, "memory", "d_server_b")
                .await
                .unwrap()
        );

        // Late Server A tries every mutation with `token_a`: every single one is refused!
        assert!(
            !w.handles
                .databases
                .renew_copy_lease(w.team.id, target, token_a, Duration::from_secs(60))
                .await
                .unwrap()
        );
        assert!(
            !w.handles
                .databases
                .record_copy_stage(w.team.id, target, token_a, "memory", "d_late_a")
                .await
                .unwrap()
        );
        assert!(
            !w.handles
                .databases
                .clear_copy_stage(w.team.id, target, token_a)
                .await
                .unwrap()
        );
        let late_row = DatabaseRow {
            tenant_id: w.team.id,
            node_id: target,
            engine: EngineKind::Sqlite,
            engine_version: "3".into(),
            cluster: "memory".into(),
            engine_name: "d_late_a".into(),
            branch_of: None,
            branch_data: None,
            key_node_id: None,
            extensions: Vec::new(),
            size_bytes: 0,
        };
        assert_eq!(
            w.handles
                .databases
                .finish_copy_job(
                    token_a,
                    &late_row,
                    &[],
                    &[],
                    CopyFinish::Copy(CopiedHistory::Of(src)),
                    None,
                )
                .await
                .unwrap(),
            FinishOutcome::LeaseLost
        );
        assert!(
            !w.handles
                .databases
                .fail_copy_job(w.team.id, target, token_a, REASON_COPY_FAILED, true)
                .await
                .unwrap()
        );

        // Server B's job, stage, and empty `databases` row are completely untouched.
        let job = w
            .handles
            .databases
            .get_copy_job(w.team.id, target)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.state, CopyJobState::Running);
        assert_eq!(job.claim_token, Some(token_b));
        assert_eq!(job.staged_engine_name.as_deref(), Some("d_server_b"));
        assert!(
            w.handles
                .databases
                .get(w.team.id, target)
                .await
                .unwrap()
                .is_none()
        );

        // Server B commits cleanly.
        let b_row = DatabaseRow {
            engine_name: "d_server_b".into(),
            ..late_row.clone()
        };
        assert_eq!(
            w.handles
                .databases
                .finish_copy_job(
                    token_b,
                    &b_row,
                    &[],
                    &[],
                    CopyFinish::Copy(CopiedHistory::Of(src)),
                    None,
                )
                .await
                .unwrap(),
            FinishOutcome::Committed { trashed: false }
        );
        assert_eq!(
            w.handles
                .databases
                .get(w.team.id, target)
                .await
                .unwrap()
                .unwrap()
                .engine_name,
            "d_server_b"
        );
    }

    /// Rule 4 & T-192 (part 2): no copy of personal data lives longer than its row — purging a
    /// copy while provisioning drops both staged and unregistered engine databases, and the
    /// orphan sweeper drops unregistered engine databases without touching live ones.
    #[tokio::test]
    async fn no_copy_of_personal_data_lives_longer_than_its_row() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = source_db(&w, "PersonalSrc").await;
        let engine = w.s.database_engines.get(EngineKind::Sqlite).unwrap().clone();

        // Case A: purged while staged (AfterStageBeforeFinish).
        w.s.databases
            .deps()
            .provider
            .kill_next_copy_at(CopyKillPoint::AfterStageBeforeFinish);
        let t1 = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
        deliver(&w).await;
        wait_for_job_change(|| {
            w.handles
                .databases
                .lock()
                .copy_jobs
                .get(&(w.team.id, t1))
                .is_some_and(|j| j.staged_engine_name.is_some())
        })
        .await;
        w.s.nodes.trash(&a, t1, None).await.unwrap();
        w.s.nodes.purge(&a, t1).await.unwrap();
        deliver(&w).await;
        assert!(
            engine
                .list_databases(Some(w.team.id.0), Some(t1.0))
                .await
                .unwrap()
                .is_empty(),
            "staged copy with personal data must be dropped on purge"
        );
        assert!(
            w.handles
                .databases
                .get_copy_job(w.team.id, t1)
                .await
                .unwrap()
                .is_none()
        );

        // Case B: purged before stage was even recorded (AfterEngineBeforeStage).
        w.s.databases
            .deps()
            .provider
            .kill_next_copy_at(CopyKillPoint::AfterEngineBeforeStage);
        let t2 = w.s.nodes.copy(&a, src, copy_to(w.folder)).await.unwrap().value.id;
        deliver(&w).await;
        wait_for_engine_count(&engine, w.team.id, t2, 1).await;
        w.s.nodes.trash(&a, t2, None).await.unwrap();
        w.s.nodes.purge(&a, t2).await.unwrap();
        deliver(&w).await;
        assert!(
            engine
                .list_databases(Some(w.team.id.0), Some(t2.0))
                .await
                .unwrap()
                .is_empty(),
            "unregistered copy with personal data must be dropped on purge"
        );

        // Case C (T-192 part 2): an unregistered engine database left after a crash is swept,
        // while the live source stays untouched.
        let orphan_node = NodeId::new();
        let key = w.s.tenant_keys.engine_key(w.team.id, None).await.unwrap();
        engine
            .create_database(
                &NewDatabase {
                    tenant_id: w.team.id.0,
                    node_id: orphan_node.0,
                    engine_version: "3".into(),
                    extensions: Vec::new(),
                },
                &key,
            )
            .await
            .unwrap();
        assert_eq!(
            engine
                .list_databases(Some(w.team.id.0), Some(orphan_node.0))
                .await
                .unwrap()
                .len(),
            1
        );
        let dropped = w.s.databases.sweep_orphan_databases().await.unwrap();
        assert_eq!(dropped, 1);
        assert!(
            engine
                .list_databases(Some(w.team.id.0), Some(orphan_node.0))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            engine
                .list_databases(Some(w.team.id.0), Some(src.0))
                .await
                .unwrap()
                .len(),
            1,
            "live registered database must remain intact"
        );
    }

    /// DB-4 & DB-10: `make_branch` rechecks `max_branch_source_bytes` under the source's
    /// migration lock before copying, and a lost branch create gets `MESSAGE_BRANCH_FAILED`.
    #[tokio::test]
    async fn branch_rechecks_size_under_lock_and_lost_branch_has_clear_message() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let src = source_db(&w, "GrowSrc").await;
        let engine = w.s.database_engines.get(EngineKind::Sqlite).unwrap().clone();

        // DB-4: provider has a 1-byte limit while service admitted the branch (simulates growth
        // between `create_branch` and `make_branch`).
        let small_provider = fresh_provider(&w, 1);
        let small_deps = crate::databases::DatabaseDeps {
            provider: small_provider.clone(),
            ..w.s.databases.deps().clone()
        };
        let svc = crate::databases::DatabaseService::new(small_deps);
        let branch = svc
            .create_branch(
                &a,
                src,
                CreateBranch {
                    name: "too_big".into(),
                    data: DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        let db = settled(&w.s, &a, branch).await;
        assert_eq!(db.status.state, ProviderState::Failed);
        assert_eq!(db.status.reason.as_deref(), Some(REASON_BRANCH_FAILED));
        assert_eq!(db.status.message.as_deref(), Some(MESSAGE_BRANCH_FAILED));
        assert!(
            engine
                .list_databases(Some(w.team.id.0), Some(branch.0))
                .await
                .unwrap()
                .is_empty(),
            "refused branch must leave no engine database"
        );

        // DB-10: a branch node whose create never reached the provider gets `MESSAGE_BRANCH_FAILED`
        // from the reconciler instead of the generic 422 text.
        let src_typed = w.s.typed_nodes.get(w.team.id, src).await.unwrap().unwrap();
        let src_manifest = w
            .handles
            .databases
            .manifest(w.team.id, src_typed.desired_version)
            .await
            .unwrap()
            .unwrap();
        let b_manifest = crate::databases::branches::branch_manifest(
            &src_manifest,
            src,
            src_typed.desired_version,
        );
        let lost = w
            .s
            .nodes
            .create_typed_child(
                &a,
                NewTyped {
                    parent_id: src,
                    name: "lost_branch".into(),
                    node_type: NODE_TYPE.into(),
                    provider: PROVIDER_ID.into(),
                    manifest: b_manifest.clone(),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
        w.handles
            .databases
            .created(&lost, lost.head_version.unwrap(), &b_manifest);
        let round = reconciler_with(&w, w.s.databases.deps().provider.clone())
            .run_once()
            .await
            .unwrap();
        assert_eq!(round.failed, 1);
        let lost_db = w.s.databases.get(&a, lost.id).await.unwrap();
        assert_eq!(lost_db.status.state, ProviderState::Failed);
        assert_eq!(
            lost_db.status.message.as_deref(),
            Some(MESSAGE_BRANCH_FAILED)
        );
    }

    /// Postgres store (`#[sqlx::test]`): lease with the database's clock, two servers making one
    /// copy, late-server fencing on renew/stage/clear/finish/fail, and trash flag carried into
    /// `FinishOutcome::Committed { trashed: true }`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_copy_jobs_lease_fencing_and_trash(pool: sqlx::PgPool) {
        let store = PgDatabaseStore::new(pool.clone());
        let (t, node, v) = crate::databases::tests::seed_pg_database(&pool, "postgres").await;
        let user: Uuid = {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
                .await
                .unwrap();
            sqlx::query_scalar("select owner_id from nodes where tenant_id = $1 and id = $2")
                .bind(t)
                .bind(node)
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        let new_job = NewCopyJob {
            tenant_id: t,
            node_id: node,
            kind: CopyJobKind::Empty,
            source_node_id: None,
            data: None,
            version_id: v,
            delivery_id: None,
            actor: Actor::user(UserId(user)),
        };

        // Server A claims with a 60 s lease on the database clock.
        let ClaimOutcome::Claimed {
            claim_token: token_a,
            job,
        } = store
            .start_or_claim_copy_job(&new_job, Duration::from_secs(60))
            .await
            .unwrap()
        else {
            panic!("server A should claim");
        };
        assert_eq!(job.attempts, 1);
        assert!(job.lease_live);

        // Server B sees `Busy` while Server A's lease is live.
        assert!(matches!(
            store
                .start_or_claim_copy_job(&new_job, Duration::from_secs(60))
                .await
                .unwrap(),
            ClaimOutcome::Busy(_)
        ));
        assert!(store.expired_copy_jobs(10).await.unwrap().is_empty());

        // Expire Server A's lease according to the database's clock (inside tenant tx for RLS).
        {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
                .await
                .unwrap();
            let n = sqlx::query(
                "update database_copy_jobs \
                 set lease_until = clock_timestamp() - interval '1 second' \
                 where tenant_id = $1 and node_id = $2",
            )
            .bind(t)
            .bind(node)
            .execute(&mut *tx)
            .await
            .unwrap()
            .rows_affected();
            assert_eq!(n, 1);
            tx.commit().await.unwrap();
        }
        assert_eq!(store.expired_copy_jobs(10).await.unwrap(), vec![(t, node)]);

        // Late Server A with an expired lease cannot renew, stage, finish, or fail!
        let r = crate::databases::tests::row(t, node, EngineKind::Postgres);
        assert!(
            !store
                .renew_copy_lease(t, node, token_a, Duration::from_secs(60))
                .await
                .unwrap()
        );
        assert!(
            !store
                .record_copy_stage(t, node, token_a, "dev", "d_0123456789abcdef")
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .finish_copy_job(token_a, &r, &[], &[], CopyFinish::Empty, None)
                .await
                .unwrap(),
            FinishOutcome::LeaseLost
        );
        assert!(
            !store
                .fail_copy_job(t, node, token_a, REASON_COPY_FAILED, true)
                .await
                .unwrap()
        );
        assert!(store.get(t, node).await.unwrap().is_none());

        // Server B claims the expired job.
        let ClaimOutcome::Claimed {
            claim_token: token_b,
            job: job_b,
        } = store
            .claim_expired_copy_job(t, node, Duration::from_secs(60))
            .await
            .unwrap()
        else {
            panic!("server B should claim expired job");
        };
        assert_eq!(job_b.attempts, 2);
        assert_ne!(token_a, token_b);
        assert!(
            store
                .record_copy_stage(t, node, token_b, "dev", &r.engine_name)
                .await
                .unwrap()
        );
        // Late Server A STILL cannot finish even while the job is running under Server B.
        assert_eq!(
            store
                .finish_copy_job(token_a, &r, &[], &[], CopyFinish::Empty, None)
                .await
                .unwrap(),
            FinishOutcome::LeaseLost
        );
        // Trashed while provisioning (P-20).
        assert!(store.mark_copy_job_trashed(t, node, true).await.unwrap());
        assert_eq!(
            store
                .finish_copy_job(token_b, &r, &[], &[], CopyFinish::Empty, None)
                .await
                .unwrap(),
            FinishOutcome::Committed { trashed: true }
        );
        assert!(store.get(t, node).await.unwrap().is_some());
        let done = store.get_copy_job(t, node).await.unwrap().unwrap();
        assert_eq!(done.state, CopyJobState::Ready);
        assert_eq!(done.claim_token, None);
        assert_eq!(done.staged_engine_name, None);

        // `delete` cleans up both `databases` and `database_copy_jobs`.
        assert!(store.delete(t, node).await.unwrap().is_some());
        assert!(store.get_copy_job(t, node).await.unwrap().is_none());
    }

    /// Postgres store (`#[sqlx::test]`): tenant filter on `database_copy_jobs` with FORCE RLS
    /// turned off, so only the SQL `tenant_id = $1` filters enforce isolation.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_copy_jobs_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
        for table in [
            "database_copy_jobs",
            "databases",
            "database_roles",
            "typed_nodes",
            "versions",
            "nodes",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "alter table {table} no force row level security"
            )))
            .execute(&pool)
            .await
            .unwrap();
        }
        let store = PgDatabaseStore::new(pool.clone());
        let (a, na, va) = crate::databases::tests::seed_pg_database(&pool, "postgres").await;
        let (b, nb, vb) = crate::databases::tests::seed_pg_database(&pool, "postgres").await;
        let owner = |t: TenantId, n: NodeId| {
            let pool = pool.clone();
            async move {
                let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
                    .await
                    .unwrap();
                let u: Uuid = sqlx::query_scalar(
                    "select owner_id from nodes where tenant_id = $1 and id = $2",
                )
                .bind(t)
                .bind(n)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                UserId(u)
            }
        };
        let ua = owner(a, na).await;
        let ub = owner(b, nb).await;
        let mk = |t, n, v, u| NewCopyJob {
            tenant_id: t,
            node_id: n,
            kind: CopyJobKind::Empty,
            source_node_id: None,
            data: None,
            version_id: v,
            delivery_id: None,
            actor: Actor::user(u),
        };
        let ClaimOutcome::Claimed {
            claim_token: tok_a, ..
        } = store
            .start_or_claim_copy_job(&mk(a, na, va, ua), Duration::from_secs(60))
            .await
            .unwrap()
        else {
            panic!("tenant A should claim");
        };
        store
            .start_or_claim_copy_job(&mk(b, nb, vb, ub), Duration::from_secs(60))
            .await
            .unwrap();

        // Tenant B cannot see, renew, stage, mark trashed, fail, or delete Tenant A's job.
        assert!(store.get_copy_job(b, na).await.unwrap().is_none());
        assert!(
            !store
                .renew_copy_lease(b, na, tok_a, Duration::from_secs(60))
                .await
                .unwrap()
        );
        assert!(
            !store
                .record_copy_stage(b, na, tok_a, "dev", "d_0123456789abcdef")
                .await
                .unwrap()
        );
        assert!(!store.mark_copy_job_trashed(b, na, true).await.unwrap());
        assert!(
            !store
                .fail_copy_job(b, na, tok_a, REASON_COPY_FAILED, true)
                .await
                .unwrap()
        );
        assert!(store.delete_copy_job(b, na).await.unwrap().is_none());
        let list_b = store.list_copy_jobs_tenant(b).await.unwrap();
        assert_eq!(list_b.len(), 1);
        assert_eq!(list_b[0].node_id, nb);
        // Tenant A's job is untouched.
        let job_a = store.get_copy_job(a, na).await.unwrap().unwrap();
        assert_eq!(job_a.state, CopyJobState::Running);
        assert!(!job_a.trashed);
    }
}
