//! The shared rows of scheduled jobs (`app_jobs` and `app_job_records`, migration 0052): the queue
//! of due times, the lease that makes a due time start one run across all replicas, and the
//! outcomes on their way to the logs. [`JobStore`] is the module border, with an in-memory store
//! for tests and the Postgres store; one conformance suite tests both.
//!
//! The database clock decides every lease. A call for one app names its tenant and filters by
//! it. The scheduler's own reads over all tenants ([`JobStore::due`], [`JobStore::due_running`],
//! [`JobStore::expired`], [`JobStore::synced`], [`JobStore::take_records`]) run as the system and
//! read by an index of just the rows they look for. Their cost is bounded however many rows are
//! due: the queue and the records are walked tenant by tenant, at most [`TENANTS_PER_READ`] from
//! where the last read stopped, and a few rows of each.
//!
//! Lock order: the `apps` row (a key share lock), then the job's row. The purge of an app takes
//! them in the same order.

use super::cron::Cron;
use crate::db_pool::begin_tenant_with_timeout;
use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// The longest statement.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest wait for a lock: less than Postgres waits (1 s) before it looks for a deadlock and
/// ends one of the two transactions, so it is never a release, a purge or a move to the trash
/// that fails. Every caller here tries again.
const LOCK_TIMEOUT: Duration = Duration::from_millis(900);
/// The most tenants that one read of the queue or of the records looks at.
pub const TENANTS_PER_READ: u32 = 500;
/// The old records deleted at a time.
const RECORD_DROPS: i64 = 500;
/// How long a record waits for its next try after `tries` failed ones, at most an hour.
const RECORD_RETRY_SECS: f64 = 60.0;
/// A record that could not be written for this long is given up.
const RECORD_KEEP: Duration = Duration::from_secs(24 * 3600);

/// One job of an app.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobKey {
    pub tenant: TenantId,
    pub app: NodeId,
    pub job: String,
}

/// A claimed run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenRun {
    pub id: Uuid,
    /// The due time it runs for.
    pub slot: OffsetDateTime,
    pub deployment: Uuid,
    /// Whether it was allowed to call the app.
    pub started: bool,
    /// Whether its lease ran out.
    pub expired: bool,
    /// Which lease it has: another number after [`JobStore::renew`] moved its end.
    pub lease: i64,
    /// From the start of the run to the end of its lease: at least the lease of
    /// [`JobStore::mark_started`]. Zero for a run that did not start.
    pub lasts: Duration,
}

/// A job of a live deployment ([`JobStore::sync`]).
#[derive(Clone, Debug)]
pub struct SyncJob {
    pub job: String,
    pub schedule: String,
    /// The first due time of a new or changed schedule.
    pub first_due: OffsetDateTime,
}

/// A job with a due time that nobody handled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueJob {
    pub key: JobKey,
    pub deployment: Uuid,
    pub schedule: String,
    pub next_due: OffsetDateTime,
}

/// The outcome of a due time, for the app's logs.
#[derive(Clone, Debug, PartialEq)]
pub struct JobRecord {
    pub deployment: Uuid,
    pub job: String,
    pub run: Option<Uuid>,
    /// The due time.
    pub slot: OffsetDateTime,
    /// `succeeded`, `failed`, `timed_out`, `no_answer`, `not_started`, `lost`, `skipped` or
    /// `missed`.
    pub outcome: String,
    pub reason: Option<String>,
    pub status: Option<u16>,
    pub duration_ms: Option<u64>,
}

/// A record to write into the logs ([`JobStore::take_records`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PendingRecord {
    pub id: Uuid,
    pub tenant: TenantId,
    pub app: NodeId,
    /// When the due time ended.
    pub at: OffsetDateTime,
    pub record: JobRecord,
}

/// A due time to claim.
#[derive(Clone, Debug)]
pub struct NewRun {
    /// The job as [`JobStore::due`] gave it.
    pub due: DueJob,
    /// The due time the run is for (`due.next_due` or a later one).
    pub slot: OffsetDateTime,
    /// The due time after it.
    pub next: OffsetDateTime,
    pub run: Uuid,
    /// How long the claim lasts until [`JobStore::mark_started`].
    pub lease: Duration,
    /// The most runs of the tenant at a time.
    pub tenant_runs: u32,
    /// Written with the claim (older due times that were missed).
    pub record: Option<JobRecord>,
}

/// The answer of [`JobStore::mark_started`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marked {
    /// The run may call the app: told once per run.
    Yes,
    /// Not claimed (any more), or it started before.
    NotClaimed,
    /// Its deployment is no longer live, or the app is in the trash or suspended.
    Gone,
}

#[async_trait]
pub trait JobStore: Send + Sync {
    /// The clock that decides what is due.
    async fn now(&self) -> Result<OffsetDateTime>;

    /// Which of these live deployments have their rows.
    async fn synced(&self, live: &[(TenantId, NodeId, Uuid)]) -> Result<HashSet<Uuid>>;

    /// Makes the rows of the app those of its live deployment. A job whose schedule did not
    /// change keeps its due time. A job that is gone keeps its row until its run ends. Nothing
    /// changes when `deployment` is not the live one.
    async fn sync(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        jobs: &[SyncJob],
    ) -> Result<()>;

    /// Jobs that are due at `now` and have no run, at most `limit`, of the tenants after `after`:
    /// every tenant's oldest first, then its second one, and none of a tenant beyond its
    /// `tenant_runs` runs. Also where the next read goes on (`None`: at the start).
    async fn due(
        &self,
        now: OffsetDateTime,
        tenant_runs: u32,
        limit: u32,
        after: Option<TenantId>,
    ) -> Result<(Vec<DueJob>, Option<TenantId>)>;

    /// Jobs that are due at `now` while they have a run, at most `limit`.
    async fn due_running(&self, now: OffsetDateTime, limit: u32) -> Result<Vec<DueJob>>;

    /// Claims a due time: true for exactly one caller. False when the job changed since
    /// [`JobStore::due`], and when the tenant has its most runs (the job stays due then).
    async fn claim(&self, r: &NewRun) -> Result<bool>;

    /// Moves a due job on to `next` without a run, and keeps `record`, in one transaction. Only
    /// when the job is as `due` says and has a run (`running`) or none. Whether it did.
    async fn advance(
        &self,
        due: &DueJob,
        next: OffsetDateTime,
        running: bool,
        record: Option<&JobRecord>,
    ) -> Result<bool>;

    /// The open run `run` of the job.
    async fn run(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>>;

    /// Marks a claimed run as started and gives it the lease `lease`, in one transaction with the
    /// check that its deployment is live and the app is neither in the trash nor suspended
    /// (Postgres; the in-memory store has no app rows, and the service checks just before).
    async fn mark_started(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<Marked>;

    /// Lets the lease of a started run last at least `lease` from now, also when it ran out but the
    /// run was not ended. Whether the run is open and started.
    async fn renew(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<bool>;

    /// Ends the open run and keeps `record`, in one transaction. Whether it was open.
    async fn finish(&self, key: &JobKey, run: Uuid, record: &JobRecord) -> Result<bool>;

    /// Runs whose lease ran out, at most `limit`, also of apps that have no live jobs any more.
    async fn expired(&self, limit: u32) -> Result<Vec<(JobKey, OpenRun)>>;

    /// Ends a run whose lease ran out: with `record`, or (`None`, only a run that never started)
    /// back into the queue for its due time, when no newer one is there at `now` and the job still
    /// has the run's deployment. Whether it did.
    async fn expire(
        &self,
        key: &JobKey,
        run: &OpenRun,
        now: OffsetDateTime,
        record: Option<&JobRecord>,
    ) -> Result<bool>;

    /// Takes records to write, at most `per_tenant` of each tenant after `after` and about
    /// `limit` in all; one that is not [`JobStore::drop_record`]ped comes back later. Also where
    /// the next read goes on. Gives up records older than a day.
    async fn take_records(
        &self,
        per_tenant: u32,
        limit: u32,
        after: Option<TenantId>,
    ) -> Result<(Vec<PendingRecord>, Option<TenantId>)>;

    /// Deletes a record that is written.
    async fn drop_record(&self, tenant: TenantId, id: Uuid) -> Result<()>;
}

/// Whether the job has no due time in `(slot, now]`.
fn newest(schedule: &str, slot: OffsetDateTime, now: OffsetDateTime) -> bool {
    Cron::parse(schedule).is_ok_and(|c| c.last_due(slot, now).is_none())
}

/// Orders the rows of the tenants that a read visited, every tenant's first before any second one,
/// and cuts them to `limit`. The next read goes on after `visited`; when the cut left tenants
/// without any row, after the last tenant that got one.
fn fair<T>(
    mut rows: Vec<(usize, TenantId, T)>,
    limit: usize,
    visited: Option<TenantId>,
) -> (Vec<T>, Option<TenantId>) {
    rows.sort_by_key(|(rank, tenant, _)| (*rank, *tenant));
    let cut_first = rows.get(limit).is_some_and(|(rank, ..)| *rank == 0);
    rows.truncate(limit);
    let next = match rows.last() {
        Some((_, tenant, _)) if cut_first => Some(*tenant),
        _ => visited,
    };
    (rows.into_iter().map(|(_, _, t)| t).collect(), next)
}

// ----------------------------------------------------------------------------- in-memory store

struct MemRun {
    id: Uuid,
    slot: OffsetDateTime,
    deployment: Uuid,
    started: Option<tokio::time::Instant>,
    until: tokio::time::Instant,
    leases: i64,
}

impl MemRun {
    fn open(&self) -> OpenRun {
        OpenRun {
            id: self.id,
            slot: self.slot,
            deployment: self.deployment,
            started: self.started.is_some(),
            expired: self.until <= tokio::time::Instant::now(),
            lease: self.leases,
            lasts: self.started.map_or(Duration::ZERO, |s| self.until - s),
        }
    }
}

struct MemJob {
    deployment: Uuid,
    schedule: String,
    next_due: Option<OffsetDateTime>,
    run: Option<MemRun>,
}

#[derive(Default)]
struct MemRows {
    jobs: BTreeMap<JobKey, MemJob>,
    records: Vec<(PendingRecord, tokio::time::Instant)>,
}

impl MemRows {
    fn keep(&mut self, key: &JobKey, record: Option<&JobRecord>) {
        if let Some(record) = record {
            let pending = PendingRecord {
                id: Uuid::now_v7(),
                tenant: key.tenant,
                app: key.app,
                at: crate::now(),
                record: record.clone(),
            };
            self.records.push((pending, tokio::time::Instant::now()));
        }
    }

    fn running(&self, tenant: TenantId) -> usize {
        self.jobs
            .iter()
            .filter(|(k, j)| {
                k.tenant == tenant && j.run.as_ref().is_some_and(|r| !r.open().expired)
            })
            .count()
    }

    /// The job as `due` says, with a run or without one.
    fn as_due(&mut self, due: &DueJob, running: bool) -> Option<&mut MemJob> {
        self.jobs.get_mut(&due.key).filter(|j| {
            j.next_due == Some(due.next_due)
                && j.schedule == due.schedule
                && j.deployment == due.deployment
                && j.run.is_some() == running
        })
    }

    fn clear_run(&mut self, key: &JobKey) {
        if let Some(j) = self.jobs.get_mut(key) {
            j.run = None;
            if j.next_due.is_none() {
                self.jobs.remove(key);
            }
        }
    }

    fn due(&self, now: OffsetDateTime, running: bool) -> Vec<DueJob> {
        let mut all: Vec<DueJob> = self
            .jobs
            .iter()
            .filter(|(_, j)| j.run.is_some() == running)
            .filter_map(|(key, j)| {
                Some(DueJob {
                    key: key.clone(),
                    deployment: j.deployment,
                    schedule: j.schedule.clone(),
                    next_due: j.next_due.filter(|d| *d <= now)?,
                })
            })
            .collect();
        all.sort_by(|a, b| (a.next_due, &a.key).cmp(&(b.next_due, &b.key)));
        all
    }
}

/// The in-memory [`JobStore`] (one process).
pub struct MemoryJobStore {
    rows: Mutex<MemRows>,
    /// How long a record waits for its next try (tests set it shorter).
    pub record_retry: Duration,
    /// How long the clock and the queue take to answer (tests).
    pub slow: Duration,
}

impl Default for MemoryJobStore {
    fn default() -> Self {
        Self {
            rows: Mutex::default(),
            record_retry: Duration::from_secs_f64(RECORD_RETRY_SECS),
            slow: Duration::ZERO,
        }
    }
}

impl MemoryJobStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, MemRows> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl JobStore for MemoryJobStore {
    async fn now(&self) -> Result<OffsetDateTime> {
        tokio::time::sleep(self.slow).await;
        Ok(crate::now())
    }

    async fn synced(&self, live: &[(TenantId, NodeId, Uuid)]) -> Result<HashSet<Uuid>> {
        let rows = self.lock();
        Ok(rows
            .jobs
            .iter()
            .filter(|(k, j)| live.contains(&(k.tenant, k.app, j.deployment)))
            .map(|(_, j)| j.deployment)
            .collect())
    }

    async fn sync(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        jobs: &[SyncJob],
    ) -> Result<()> {
        let mut rows = self.lock();
        for j in jobs {
            let key = JobKey {
                tenant,
                app,
                job: j.job.clone(),
            };
            let row = rows.jobs.entry(key).or_insert_with(|| MemJob {
                deployment,
                schedule: j.schedule.clone(),
                next_due: None,
                run: None,
            });
            if row.schedule != j.schedule || row.next_due.is_none() {
                row.schedule = j.schedule.clone();
                row.next_due = Some(j.first_due);
            }
            row.deployment = deployment;
        }
        rows.jobs.retain(|k, row| {
            if (k.tenant, k.app) != (tenant, app) || jobs.iter().any(|j| j.job == k.job) {
                return true;
            }
            row.next_due = None;
            row.run.is_some()
        });
        Ok(())
    }

    async fn due(
        &self,
        now: OffsetDateTime,
        tenant_runs: u32,
        limit: u32,
        after: Option<TenantId>,
    ) -> Result<(Vec<DueJob>, Option<TenantId>)> {
        tokio::time::sleep(self.slow).await;
        let rows = self.lock();
        let mut taken: BTreeMap<TenantId, usize> = BTreeMap::new();
        let mut ranked = Vec::new();
        for d in rows.due(now, false) {
            let tenant = d.key.tenant;
            let n = taken.entry(tenant).or_default();
            let free = (tenant_runs as usize).saturating_sub(rows.running(tenant));
            if after.is_none_or(|a| tenant > a) && *n < free {
                ranked.push((*n, tenant, d));
            }
            *n += 1;
        }
        Ok(fair(ranked, limit as usize, None))
    }

    async fn due_running(&self, now: OffsetDateTime, limit: u32) -> Result<Vec<DueJob>> {
        let mut all = self.lock().due(now, true);
        all.truncate(limit as usize);
        Ok(all)
    }

    async fn claim(&self, r: &NewRun) -> Result<bool> {
        let mut rows = self.lock();
        let running = rows.running(r.due.key.tenant);
        let Some(j) = rows.as_due(&r.due, false) else {
            return Ok(false);
        };
        if running >= r.tenant_runs as usize {
            return Ok(false);
        }
        j.next_due = Some(r.next);
        j.run = Some(MemRun {
            id: r.run,
            slot: r.slot,
            deployment: r.due.deployment,
            started: None,
            until: tokio::time::Instant::now() + r.lease,
            leases: 0,
        });
        rows.keep(&r.due.key, r.record.as_ref());
        Ok(true)
    }

    async fn advance(
        &self,
        due: &DueJob,
        next: OffsetDateTime,
        running: bool,
        record: Option<&JobRecord>,
    ) -> Result<bool> {
        let mut rows = self.lock();
        let Some(j) = rows.as_due(due, running) else {
            return Ok(false);
        };
        j.next_due = Some(next);
        rows.keep(&due.key, record);
        Ok(true)
    }

    async fn run(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        let rows = self.lock();
        let open = rows.jobs.get(key).and_then(|j| j.run.as_ref());
        Ok(open.map(MemRun::open).filter(|r| r.id == run))
    }

    async fn mark_started(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<Marked> {
        let mut rows = self.lock();
        let open = rows.jobs.get_mut(key).and_then(|j| j.run.as_mut());
        let Some(r) = open.filter(|r| r.id == run && r.started.is_none() && !r.open().expired)
        else {
            return Ok(Marked::NotClaimed);
        };
        let now = tokio::time::Instant::now();
        r.started = Some(now);
        r.until = now + lease;
        r.leases += 1;
        Ok(Marked::Yes)
    }

    async fn renew(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<bool> {
        let mut rows = self.lock();
        let open = rows.jobs.get_mut(key).and_then(|j| j.run.as_mut());
        let Some(r) = open.filter(|r| r.id == run && r.started.is_some()) else {
            return Ok(false);
        };
        let until = tokio::time::Instant::now() + lease;
        if until > r.until {
            r.until = until;
            r.leases += 1;
        }
        Ok(true)
    }

    async fn finish(&self, key: &JobKey, run: Uuid, record: &JobRecord) -> Result<bool> {
        let mut rows = self.lock();
        let open = rows.jobs.get(key).and_then(|j| j.run.as_ref());
        if open.is_none_or(|r| r.id != run) {
            return Ok(false);
        }
        rows.clear_run(key);
        rows.keep(key, Some(record));
        Ok(true)
    }

    async fn expired(&self, limit: u32) -> Result<Vec<(JobKey, OpenRun)>> {
        Ok(self
            .lock()
            .jobs
            .iter()
            .filter_map(|(k, j)| Some((k.clone(), j.run.as_ref()?.open())))
            .filter(|(_, r)| r.expired)
            .take(limit as usize)
            .collect())
    }

    async fn expire(
        &self,
        key: &JobKey,
        run: &OpenRun,
        now: OffsetDateTime,
        record: Option<&JobRecord>,
    ) -> Result<bool> {
        let mut rows = self.lock();
        let Some(j) = rows.jobs.get_mut(key) else {
            return Ok(false);
        };
        let open = j.run.as_ref().map(MemRun::open);
        if open.is_none_or(|r| r.id != run.id || !r.expired || r.started != run.started) {
            return Ok(false);
        }
        if record.is_none() {
            let same = j.deployment == run.deployment && j.next_due.is_some();
            if run.started || !same || !newest(&j.schedule, run.slot, now) {
                return Ok(false);
            }
            j.next_due = Some(run.slot);
        }
        rows.clear_run(key);
        rows.keep(key, record);
        Ok(true)
    }

    async fn take_records(
        &self,
        per_tenant: u32,
        limit: u32,
        after: Option<TenantId>,
    ) -> Result<(Vec<PendingRecord>, Option<TenantId>)> {
        let mut rows = self.lock();
        let now = tokio::time::Instant::now();
        let mut taken: BTreeMap<TenantId, usize> = BTreeMap::new();
        let mut ranked = Vec::new();
        for (r, next_try) in &rows.records {
            let n = taken.entry(r.tenant).or_default();
            if *next_try <= now && *n < per_tenant as usize && after.is_none_or(|a| r.tenant > a) {
                ranked.push((*n, r.tenant, r.clone()));
                *n += 1;
            }
        }
        let (out, next) = fair(ranked, limit as usize, None);
        for (r, next_try) in &mut rows.records {
            if out.iter().any(|o| o.id == r.id) {
                *next_try = now + self.record_retry;
            }
        }
        Ok((out, next))
    }

    async fn drop_record(&self, tenant: TenantId, id: Uuid) -> Result<()> {
        self.lock()
            .records
            .retain(|(r, _)| (r.tenant, r.id) != (tenant, id));
        Ok(())
    }
}

// ----------------------------------------------------------------------------- Postgres store

type Tx = sqlx::Transaction<'static, sqlx::Postgres>;

const RUN_COLUMNS: &str = "run_id, run_slot, run_deployment, started_at is not null as started, \
                           lease_until <= clock_timestamp() as expired, \
                           (extract(epoch from lease_until) * 1000000)::bigint as lease, \
                           coalesce(extract(epoch from lease_until - started_at), 0)::float8 as lasts";

const CLEAR_RUN: &str = "run_id = null, run_slot = null, run_deployment = null, \
                         started_at = null, lease_until = null, updated_at = now()";

/// [`JobStore::due`]: `$1` now, `$2` the runs of a tenant, `$3` after this tenant, `$4` the
/// tenants to visit. `t` steps from tenant to tenant by the index. One row per due job, and one
/// without a job for a visited tenant that has none.
const DUE_SQL: &str = "with recursive t (tenant_id, n) as ( \
         (select tenant_id, 1 from app_jobs \
          where next_due is not null and run_id is null and ($3::uuid is null or tenant_id > $3) \
          order by tenant_id limit 1) \
         union all \
         select (select j.tenant_id from app_jobs j \
                 where j.next_due is not null and j.run_id is null and j.tenant_id > t.tenant_id \
                 order by j.tenant_id limit 1), t.n + 1 \
         from t where t.tenant_id is not null and t.n < $4) \
     select t.tenant_id, d.app_node_id, d.job, d.deployment_id, d.schedule, d.next_due \
     from t cross join lateral ( \
         select count(*) as n from app_jobs r where r.tenant_id = t.tenant_id \
           and r.run_id is not null and r.lease_until > clock_timestamp()) u \
     left join lateral ( \
         select * from app_jobs j where j.tenant_id = t.tenant_id and j.next_due is not null \
           and j.next_due <= $1 and j.run_id is null \
         order by j.next_due limit greatest($2 - u.n, 0)) d on true \
     where t.tenant_id is not null order by t.tenant_id, d.next_due";

/// [`JobStore::take_records`]: `$1` of each tenant, `$2` after this tenant, `$3` the tenants to
/// visit (as [`DUE_SQL`]).
const RECORDS_SQL: &str = "with recursive t (tenant_id, n) as ( \
         (select tenant_id, 1 from app_job_records \
          where $2::uuid is null or tenant_id > $2 order by tenant_id limit 1) \
         union all \
         select (select j.tenant_id from app_job_records j where j.tenant_id > t.tenant_id \
                 order by j.tenant_id limit 1), t.n + 1 \
         from t where t.tenant_id is not null and t.n < $3) \
     select t.tenant_id, d.id from t left join lateral ( \
         select id from app_job_records r where r.tenant_id = t.tenant_id \
           and r.next_try <= clock_timestamp() order by r.next_try limit $1) d on true \
     where t.tenant_id is not null order by t.tenant_id";

/// Ranks the rows of a read tenant by tenant (they come in tenant order), without the empty rows
/// of tenants that have nothing. Also the last tenant visited, when there may be more.
type Visited<T> = (Vec<(usize, TenantId, T)>, Option<TenantId>);
fn ranked<T>(rows: Vec<(TenantId, Option<T>)>) -> Visited<T> {
    let mut out = Vec::new();
    let (mut tenant, mut rank, mut tenants) = (None, 0, 0u32);
    for (t, row) in rows {
        if tenant == Some(t) {
            rank += 1;
        } else {
            (tenant, rank) = (Some(t), 0);
            tenants += 1;
        }
        if let Some(row) = row {
            out.push((rank, t, row));
        }
    }
    (out, tenant.filter(|_| tenants >= TENANTS_PER_READ))
}

/// Locks the app's row against its purge, before the job's row. Whether the app is there.
async fn lock_app(tx: &mut Tx, key: &JobKey) -> Result<bool> {
    let found: Option<i32> = sqlx::query_scalar(
        "select 1 from apps where tenant_id = $1 and node_id = $2 for key share",
    )
    .bind(key.tenant)
    .bind(key.app)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}

fn run_of(row: &PgRow) -> Result<Option<OpenRun>> {
    let Some(id) = row.try_get::<Option<Uuid>, _>("run_id")? else {
        return Ok(None);
    };
    Ok(Some(OpenRun {
        id,
        slot: row.try_get("run_slot")?,
        deployment: row.try_get("run_deployment")?,
        started: row.try_get("started")?,
        expired: row.try_get("expired")?,
        lease: row.try_get("lease")?,
        lasts: Duration::try_from_secs_f64(row.try_get("lasts")?).unwrap_or_default(),
    }))
}

fn key_of(row: &PgRow) -> Result<JobKey> {
    Ok(JobKey {
        tenant: row.try_get("tenant_id")?,
        app: row.try_get("app_node_id")?,
        job: row.try_get("job")?,
    })
}

fn due_of(row: &PgRow) -> Result<DueJob> {
    Ok(DueJob {
        key: key_of(row)?,
        deployment: row.try_get("deployment_id")?,
        schedule: row.try_get("schedule")?,
        next_due: row.try_get("next_due")?,
    })
}

/// Keeps a record in the caller's transaction.
async fn keep(tx: &mut Tx, key: &JobKey, record: Option<&JobRecord>) -> Result<()> {
    let Some(r) = record else {
        return Ok(());
    };
    sqlx::query(
        "insert into app_job_records (tenant_id, id, app_node_id, deployment_id, job, run_id, \
                due, outcome, reason, status, duration_ms) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(key.tenant)
    .bind(Uuid::now_v7())
    .bind(key.app)
    .bind(r.deployment)
    .bind(&key.job)
    .bind(r.run)
    .bind(r.slot)
    .bind(&r.outcome)
    .bind(&r.reason)
    .bind(r.status.map(i32::from))
    .bind(r.duration_ms.map(|d| i64::try_from(d).unwrap_or(i64::MAX)))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Ends the run of a locked row; the row of a job that is gone goes too.
async fn clear_run(tx: &mut Tx, key: &JobKey) -> Result<()> {
    sqlx::query(
        "delete from app_jobs where tenant_id = $1 and app_node_id = $2 and job = $3 \
         and next_due is null",
    )
    .bind(key.tenant)
    .bind(key.app)
    .bind(&key.job)
    .execute(&mut **tx)
    .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "update app_jobs set {CLEAR_RUN} where tenant_id = $1 and app_node_id = $2 and job = $3"
    )))
    .bind(key.tenant)
    .bind(key.app)
    .bind(&key.job)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The Postgres [`JobStore`].
#[derive(Clone, Debug)]
pub struct PgJobStore {
    pool: sqlx::PgPool,
}

impl PgJobStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }

    /// A transaction of one tenant, with a bound on each statement and lock.
    async fn tenant(&self, tenant: TenantId) -> Result<Tx> {
        begin_tenant_with_timeout(&self.pool, tenant, STATEMENT_TIMEOUT, LOCK_TIMEOUT).await
    }

    /// A transaction over all tenants, with the same bounds.
    async fn system(&self) -> Result<Tx> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "select set_config('ruum.system', 'on', true), \
                    set_config('statement_timeout', $1, true), \
                    set_config('lock_timeout', $2, true)",
        )
        .bind(format!("{}ms", STATEMENT_TIMEOUT.as_millis()))
        .bind(format!("{}ms", LOCK_TIMEOUT.as_millis()))
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }
}

#[async_trait]
impl JobStore for PgJobStore {
    async fn now(&self) -> Result<OffsetDateTime> {
        let mut tx = self.system().await?;
        let now = sqlx::query_scalar("select clock_timestamp()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(now)
    }

    async fn synced(&self, live: &[(TenantId, NodeId, Uuid)]) -> Result<HashSet<Uuid>> {
        let mut tx = self.system().await?;
        let found: Vec<Uuid> = sqlx::query_scalar(
            "select distinct l.dep from unnest($1::uuid[], $2::uuid[], $3::uuid[]) \
                    as l (tenant, app, dep) \
             join app_jobs j on j.tenant_id = l.tenant and j.app_node_id = l.app \
                  and j.deployment_id = l.dep",
        )
        .bind(live.iter().map(|l| l.0.0).collect::<Vec<_>>())
        .bind(live.iter().map(|l| l.1.0).collect::<Vec<_>>())
        .bind(live.iter().map(|l| l.2).collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found.into_iter().collect())
    }

    async fn sync(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        jobs: &[SyncJob],
    ) -> Result<()> {
        let mut tx = self.tenant(tenant).await?;
        // The lock keeps a release out until the rows are written, so an older deployment never
        // writes over a newer one.
        let live: Option<Uuid> = sqlx::query_scalar(
            "select live_deployment_id from apps where tenant_id = $1 and node_id = $2 for share",
        )
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        if live != Some(deployment) {
            return Ok(());
        }
        let names: Vec<String> = jobs.iter().map(|j| j.job.clone()).collect();
        sqlx::query(
            "delete from app_jobs where tenant_id = $1 and app_node_id = $2 \
             and job <> all($3) and run_id is null",
        )
        .bind(tenant)
        .bind(app)
        .bind(&names)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update app_jobs set next_due = null, updated_at = now() \
             where tenant_id = $1 and app_node_id = $2 and job <> all($3)",
        )
        .bind(tenant)
        .bind(app)
        .bind(&names)
        .execute(&mut *tx)
        .await?;
        for j in jobs {
            sqlx::query(
                "insert into app_jobs (tenant_id, app_node_id, job, deployment_id, schedule, \
                        next_due) values ($1, $2, $3, $4, $5, $6) \
                 on conflict (tenant_id, app_node_id, job) do update \
                 set deployment_id = excluded.deployment_id, schedule = excluded.schedule, \
                     next_due = case when app_jobs.schedule = excluded.schedule \
                         then coalesce(app_jobs.next_due, excluded.next_due) \
                         else excluded.next_due end, \
                     updated_at = now()",
            )
            .bind(tenant)
            .bind(app)
            .bind(&j.job)
            .bind(deployment)
            .bind(&j.schedule)
            .bind(j.first_due)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn due(
        &self,
        now: OffsetDateTime,
        tenant_runs: u32,
        limit: u32,
        after: Option<TenantId>,
    ) -> Result<(Vec<DueJob>, Option<TenantId>)> {
        let mut tx = self.system().await?;
        let rows = sqlx::query(DUE_SQL)
            .bind(now)
            .bind(i64::from(tenant_runs))
            .bind(after)
            .bind(i32::try_from(TENANTS_PER_READ).unwrap_or(i32::MAX))
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let rows: Vec<(TenantId, Option<DueJob>)> = rows
            .iter()
            .map(|r| {
                let found = r.try_get::<Option<String>, _>("job")?.is_some();
                let due = if found { Some(due_of(r)?) } else { None };
                Ok((r.try_get("tenant_id")?, due))
            })
            .collect::<Result<_>>()?;
        let (rows, visited) = ranked(rows);
        Ok(fair(rows, limit as usize, visited))
    }

    async fn due_running(&self, now: OffsetDateTime, limit: u32) -> Result<Vec<DueJob>> {
        let mut tx = self.system().await?;
        let rows = sqlx::query(
            "select tenant_id, app_node_id, job, deployment_id, schedule, next_due \
             from app_jobs where next_due <= $1 and run_id is not null order by next_due limit $2",
        )
        .bind(now)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(due_of).collect()
    }

    async fn claim(&self, r: &NewRun) -> Result<bool> {
        let key = &r.due.key;
        let mut tx = self.tenant(key.tenant).await?;
        // The claims of one tenant take turns, so the count of its runs is exact.
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('app-jobs:' || $1::text, 0))")
            .bind(key.tenant)
            .execute(&mut *tx)
            .await?;
        if !lock_app(&mut tx, key).await? {
            return Ok(false);
        }
        // The update checks the row it locks again, so of many claims of a due time one changes it.
        let done = sqlx::query(
            "update app_jobs set next_due = $7, run_id = $8, run_slot = $9, \
                    run_deployment = deployment_id, started_at = null, \
                    lease_until = clock_timestamp() + make_interval(secs => $10), \
                    updated_at = now() \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and deployment_id = $4 \
               and schedule = $5 and next_due = $6 and run_id is null \
               and (select count(*) from app_jobs r where r.tenant_id = $1 \
                    and r.run_id is not null and r.lease_until > clock_timestamp()) < $11",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(r.due.deployment)
        .bind(&r.due.schedule)
        .bind(r.due.next_due)
        .bind(r.next)
        .bind(r.run)
        .bind(r.slot)
        .bind(r.lease.as_secs_f64())
        .bind(i64::from(r.tenant_runs))
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() != 1 {
            return Ok(false);
        }
        keep(&mut tx, key, r.record.as_ref()).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn advance(
        &self,
        due: &DueJob,
        next: OffsetDateTime,
        running: bool,
        record: Option<&JobRecord>,
    ) -> Result<bool> {
        let mut tx = self.tenant(due.key.tenant).await?;
        if !lock_app(&mut tx, &due.key).await? {
            return Ok(false);
        }
        let done = sqlx::query(
            "update app_jobs set next_due = $7, updated_at = now() \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and deployment_id = $4 \
               and schedule = $5 and next_due = $6 and (run_id is not null) = $8",
        )
        .bind(due.key.tenant)
        .bind(due.key.app)
        .bind(&due.key.job)
        .bind(due.deployment)
        .bind(&due.schedule)
        .bind(due.next_due)
        .bind(next)
        .bind(running)
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() != 1 {
            return Ok(false);
        }
        keep(&mut tx, &due.key, record).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn run(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        let mut tx = self.tenant(key.tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {RUN_COLUMNS} from app_jobs \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4"
        )))
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        match row {
            Some(r) => run_of(&r),
            None => Ok(None),
        }
    }

    async fn mark_started(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<Marked> {
        let mut tx = self.tenant(key.tenant).await?;
        // The locks order this start against a release, a move to the trash and a suspension:
        // after one of them has committed, no run of the old state starts.
        let live: Option<Uuid> = sqlx::query_scalar(
            "select a.live_deployment_id from apps a \
             join nodes n on n.tenant_id = a.tenant_id and n.id = a.node_id \
             join typed_nodes t on t.tenant_id = a.tenant_id and t.node_id = a.node_id \
             where a.tenant_id = $1 and a.node_id = $2 and n.trashed_at is null \
               and t.state not in ('suspended', 'deleted', 'failed') \
             for share of a, n, t",
        )
        .bind(key.tenant)
        .bind(key.app)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        let row: Option<Uuid> = sqlx::query_scalar(
            "select run_deployment from app_jobs \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4 \
               and started_at is null and lease_until > clock_timestamp() for update",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(deployment) = row else {
            return Ok(Marked::NotClaimed);
        };
        if live != Some(deployment) {
            return Ok(Marked::Gone);
        }
        sqlx::query(
            "update app_jobs set started_at = c.now, \
                    lease_until = c.now + make_interval(secs => $5), updated_at = now() \
             from (select clock_timestamp() as now offset 0) c \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .bind(lease.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Marked::Yes)
    }

    async fn renew(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<bool> {
        let mut tx = self.tenant(key.tenant).await?;
        // Locks only the job's row, so it needs no place in the lock order.
        let done = sqlx::query(
            "update app_jobs set updated_at = now(), lease_until = greatest(lease_until, \
                    clock_timestamp() + make_interval(secs => $5)) \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4 \
               and started_at is not null",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .bind(lease.as_secs_f64())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn finish(&self, key: &JobKey, run: Uuid, record: &JobRecord) -> Result<bool> {
        let mut tx = self.tenant(key.tenant).await?;
        if !lock_app(&mut tx, key).await? {
            return Ok(false);
        }
        let open: Option<Uuid> = sqlx::query_scalar(
            "select run_id from app_jobs \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4 for update",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
        if open.is_none() {
            return Ok(false);
        }
        clear_run(&mut tx, key).await?;
        keep(&mut tx, key, Some(record)).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn expired(&self, limit: u32) -> Result<Vec<(JobKey, OpenRun)>> {
        let mut tx = self.system().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select tenant_id, app_node_id, job, {RUN_COLUMNS} from app_jobs \
             where run_id is not null and lease_until <= clock_timestamp() \
             order by lease_until limit $1"
        )))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            if let Some(run) = run_of(r)? {
                out.push((key_of(r)?, run));
            }
        }
        Ok(out)
    }

    async fn expire(
        &self,
        key: &JobKey,
        run: &OpenRun,
        now: OffsetDateTime,
        record: Option<&JobRecord>,
    ) -> Result<bool> {
        let mut tx = self.tenant(key.tenant).await?;
        if !lock_app(&mut tx, key).await? {
            return Ok(false);
        }
        let row = sqlx::query(
            "select schedule, next_due is not null and deployment_id = run_deployment as same \
             from app_jobs \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4 \
               and lease_until <= clock_timestamp() and (started_at is not null) = $5 for update",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run.id)
        .bind(run.started)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        if record.is_none() {
            let same: bool = row.try_get("same")?;
            let schedule: String = row.try_get("schedule")?;
            if run.started || !same || !newest(&schedule, run.slot, now) {
                return Ok(false);
            }
            sqlx::query(
                "update app_jobs set next_due = $4 \
                 where tenant_id = $1 and app_node_id = $2 and job = $3",
            )
            .bind(key.tenant)
            .bind(key.app)
            .bind(&key.job)
            .bind(run.slot)
            .execute(&mut *tx)
            .await?;
        }
        clear_run(&mut tx, key).await?;
        keep(&mut tx, key, record).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn take_records(
        &self,
        per_tenant: u32,
        limit: u32,
        after: Option<TenantId>,
    ) -> Result<(Vec<PendingRecord>, Option<TenantId>)> {
        let mut tx = self.system().await?;
        sqlx::query(
            "delete from app_job_records r using ( \
                 select tenant_id, id from app_job_records \
                 where created_at < clock_timestamp() - make_interval(secs => $1) \
                 order by created_at limit $2 for update skip locked) old \
             where r.tenant_id = old.tenant_id and r.id = old.id",
        )
        .bind(RECORD_KEEP.as_secs_f64())
        .bind(RECORD_DROPS)
        .execute(&mut *tx)
        .await?;
        let found = sqlx::query(RECORDS_SQL)
            .bind(i64::from(per_tenant))
            .bind(after)
            .bind(i32::try_from(TENANTS_PER_READ).unwrap_or(i32::MAX))
            .fetch_all(&mut *tx)
            .await?;
        let found: Vec<(TenantId, Option<Uuid>)> = found
            .iter()
            .map(|r| Ok((r.try_get("tenant_id")?, r.try_get("id")?)))
            .collect::<Result<_>>()?;
        let (found, visited) = ranked(found);
        let found = found.into_iter().map(|(n, t, id)| (n, t, (t, id)));
        let (picked, next) = fair(found.collect(), limit as usize, visited);
        // Another process may have taken some of them meanwhile.
        let rows = sqlx::query(
            "with picked as ( \
                 select r.tenant_id, r.id from app_job_records r \
                 join unnest($1::uuid[], $2::uuid[]) as p (tenant, id) \
                      on r.tenant_id = p.tenant and r.id = p.id \
                 where r.next_try <= clock_timestamp() for update of r skip locked) \
             update app_job_records r set tries = r.tries + 1, \
                    next_try = clock_timestamp() \
                        + make_interval(secs => least(3600, $3 * power(2, least(r.tries, 6)))) \
             from picked p where r.tenant_id = p.tenant_id and r.id = p.id \
             returning r.*",
        )
        .bind(picked.iter().map(|p| p.0.0).collect::<Vec<_>>())
        .bind(picked.iter().map(|p| p.1).collect::<Vec<_>>())
        .bind(RECORD_RETRY_SECS)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let rows: Result<Vec<PendingRecord>> = rows
            .iter()
            .map(|r| {
                Ok(PendingRecord {
                    id: r.try_get("id")?,
                    tenant: r.try_get("tenant_id")?,
                    app: r.try_get("app_node_id")?,
                    at: r.try_get("created_at")?,
                    record: JobRecord {
                        deployment: r.try_get("deployment_id")?,
                        job: r.try_get("job")?,
                        run: r.try_get("run_id")?,
                        slot: r.try_get("due")?,
                        outcome: r.try_get("outcome")?,
                        reason: r.try_get("reason")?,
                        status: r
                            .try_get::<Option<i32>, _>("status")?
                            .and_then(|s| u16::try_from(s).ok()),
                        duration_ms: r
                            .try_get::<Option<i64>, _>("duration_ms")?
                            .and_then(|d| u64::try_from(d).ok()),
                    },
                })
            })
            .collect();
        Ok((rows?, next))
    }

    async fn drop_record(&self, tenant: TenantId, id: Uuid) -> Result<()> {
        let mut tx = self.tenant(tenant).await?;
        sqlx::query("delete from app_job_records where tenant_id = $1 and id = $2")
            .bind(tenant)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
pub(super) mod tests;
