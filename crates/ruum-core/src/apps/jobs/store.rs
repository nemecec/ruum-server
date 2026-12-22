//! The shared rows of scheduled jobs (`app_jobs`, migration 0047): the lease that makes a due
//! time start one run across all replicas. [`JobStore`] is the module border, with an in-memory
//! store for tests and the Postgres store; one conformance suite tests both.
//!
//! The database clock decides every lease. Every call names its tenant and filters by it.

use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use crate::journal::postgres::begin_tenant;
use async_trait::async_trait;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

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
}

/// The row of a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobState {
    pub job: String,
    pub schedule: String,
    pub last_slot: OffsetDateTime,
    pub run: Option<OpenRun>,
}

/// A due time to claim.
#[derive(Clone, Debug)]
pub struct NewRun {
    pub key: JobKey,
    pub schedule: String,
    pub slot: OffsetDateTime,
    pub run: Uuid,
    pub deployment: Uuid,
    /// How long the claim lasts until [`JobStore::mark_started`].
    pub lease: Duration,
    /// The most runs of the tenant at a time.
    pub tenant_runs: u32,
}

/// The answer of [`JobStore::claim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// The due time is the caller's: exactly one claim of a due time gets this, except after a
    /// claim that ran out before its run started.
    Yes,
    /// A run of the job goes on: the due time is skipped (told once per due time).
    Skipped,
    /// The due time was handled before.
    Handled,
    /// The tenant has its most runs: nothing changed, the due time can be claimed later.
    TenantBusy,
}

#[async_trait]
pub trait JobStore: Send + Sync {
    /// The rows of the jobs of an app.
    async fn states(&self, tenant: TenantId, app: NodeId) -> Result<Vec<JobState>>;

    /// Claims a due time (see [`Claimed`]).
    async fn claim(&self, r: &NewRun) -> Result<Claimed>;

    /// Marks a due time as handled without a run (missed, or the app is suspended). Whether it
    /// was new: false when it was handled before, and while a run goes on.
    async fn pass(&self, key: &JobKey, schedule: &str, slot: OffsetDateTime) -> Result<bool>;

    /// The open run `run` of the job.
    async fn run(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>>;

    /// Marks a claimed run as started and gives it the lease `lease`. True at most once per run,
    /// and only while its claim lasts.
    async fn mark_started(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<bool>;

    /// Ends the open run `run` and returns it (once).
    async fn finish(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>>;

    /// Ends the open run `run` when its lease ran out, and returns it (once).
    async fn expire(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>>;

    /// Deletes the rows of the app's jobs that are not in `keep` and have no open run.
    async fn forget(&self, tenant: TenantId, app: NodeId, keep: &[String]) -> Result<()>;
}

/// The decision of a claim on the locked row (both stores use it).
fn decide(
    last_slot: Option<OffsetDateTime>,
    run: Option<&OpenRun>,
    slot: OffsetDateTime,
) -> Claimed {
    let newer = last_slot.is_none_or(|l| slot > l);
    match run {
        Some(r) if !r.expired => {
            if newer {
                Claimed::Skipped
            } else {
                Claimed::Handled
            }
        }
        // A started run that ran out is ended first (`expire`), so its loss is recorded.
        Some(r) if r.started => Claimed::Handled,
        // A claim that ran out before its run started: its due time may be claimed again.
        Some(r) if slot >= r.slot => Claimed::Yes,
        Some(_) => Claimed::Handled,
        None if newer => Claimed::Yes,
        None => Claimed::Handled,
    }
}

// ----------------------------------------------------------------------------- in-memory store

struct MemRun {
    id: Uuid,
    slot: OffsetDateTime,
    deployment: Uuid,
    started: bool,
    until: tokio::time::Instant,
}

impl MemRun {
    fn open(&self) -> OpenRun {
        OpenRun {
            id: self.id,
            slot: self.slot,
            deployment: self.deployment,
            started: self.started,
            expired: self.until <= tokio::time::Instant::now(),
        }
    }
}

struct MemJob {
    schedule: String,
    last_slot: OffsetDateTime,
    run: Option<MemRun>,
}

/// The in-memory [`JobStore`] (one process).
#[derive(Default)]
pub struct MemoryJobStore {
    rows: Mutex<HashMap<(TenantId, NodeId), BTreeMap<String, MemJob>>>,
}

type MemRows = HashMap<(TenantId, NodeId), BTreeMap<String, MemJob>>;

impl MemoryJobStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, MemRows> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn end(&self, key: &JobKey, run: Uuid, only_expired: bool) -> Option<OpenRun> {
        let mut rows = self.lock();
        let job = rows.get_mut(&(key.tenant, key.app))?.get_mut(&key.job)?;
        let open = job.run.as_ref()?.open();
        if open.id != run || (only_expired && !open.expired) {
            return None;
        }
        job.run = None;
        Some(open)
    }
}

#[async_trait]
impl JobStore for MemoryJobStore {
    async fn states(&self, tenant: TenantId, app: NodeId) -> Result<Vec<JobState>> {
        Ok(self
            .lock()
            .get(&(tenant, app))
            .into_iter()
            .flatten()
            .map(|(job, j)| JobState {
                job: job.clone(),
                schedule: j.schedule.clone(),
                last_slot: j.last_slot,
                run: j.run.as_ref().map(MemRun::open),
            })
            .collect())
    }

    async fn claim(&self, r: &NewRun) -> Result<Claimed> {
        let mut rows = self.lock();
        let running = rows
            .iter()
            .filter(|((t, _), _)| *t == r.key.tenant)
            .flat_map(|(_, jobs)| jobs.values())
            .filter(|j| j.run.as_ref().is_some_and(|x| !x.open().expired))
            .count();
        let jobs = rows.entry((r.key.tenant, r.key.app)).or_default();
        let old = jobs.get(&r.key.job);
        let open = old.and_then(|j| j.run.as_ref()).map(MemRun::open);
        let answer = decide(old.map(|j| j.last_slot), open.as_ref(), r.slot);
        if answer == Claimed::Yes && running >= r.tenant_runs as usize {
            return Ok(Claimed::TenantBusy);
        }
        match answer {
            Claimed::Yes => {
                jobs.insert(
                    r.key.job.clone(),
                    MemJob {
                        schedule: r.schedule.clone(),
                        last_slot: r.slot,
                        run: Some(MemRun {
                            id: r.run,
                            slot: r.slot,
                            deployment: r.deployment,
                            started: false,
                            until: tokio::time::Instant::now() + r.lease,
                        }),
                    },
                );
            }
            Claimed::Skipped => {
                if let Some(j) = jobs.get_mut(&r.key.job) {
                    j.last_slot = r.slot;
                    j.schedule = r.schedule.clone();
                }
            }
            Claimed::Handled | Claimed::TenantBusy => {}
        }
        Ok(answer)
    }

    async fn pass(&self, key: &JobKey, schedule: &str, slot: OffsetDateTime) -> Result<bool> {
        let mut rows = self.lock();
        let jobs = rows.entry((key.tenant, key.app)).or_default();
        if let Some(j) = jobs.get_mut(&key.job) {
            if j.run.is_some() || slot <= j.last_slot {
                return Ok(false);
            }
            j.last_slot = slot;
            j.schedule = schedule.to_owned();
        } else {
            jobs.insert(
                key.job.clone(),
                MemJob {
                    schedule: schedule.to_owned(),
                    last_slot: slot,
                    run: None,
                },
            );
        }
        Ok(true)
    }

    async fn run(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        Ok(self
            .lock()
            .get(&(key.tenant, key.app))
            .and_then(|jobs| jobs.get(&key.job))
            .and_then(|j| j.run.as_ref())
            .map(MemRun::open)
            .filter(|r| r.id == run))
    }

    async fn mark_started(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<bool> {
        let mut rows = self.lock();
        let Some(r) = rows
            .get_mut(&(key.tenant, key.app))
            .and_then(|jobs| jobs.get_mut(&key.job))
            .and_then(|j| j.run.as_mut())
            .filter(|r| r.id == run)
        else {
            return Ok(false);
        };
        let open = r.open();
        if open.started || open.expired {
            return Ok(false);
        }
        r.started = true;
        r.until = tokio::time::Instant::now() + lease;
        Ok(true)
    }

    async fn finish(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        Ok(self.end(key, run, false))
    }

    async fn expire(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        Ok(self.end(key, run, true))
    }

    async fn forget(&self, tenant: TenantId, app: NodeId, keep: &[String]) -> Result<()> {
        if let Some(jobs) = self.lock().get_mut(&(tenant, app)) {
            jobs.retain(|name, j| keep.contains(name) || j.run.is_some());
        }
        Ok(())
    }
}

// ----------------------------------------------------------------------------- Postgres store

const RUN_COLUMNS: &str = "run_id, run_slot, run_deployment, started_at is not null as started, \
                           lease_until <= clock_timestamp() as expired";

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
    }))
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

    async fn end(&self, key: &JobKey, run: Uuid, only_expired: bool) -> Result<Option<OpenRun>> {
        let mut tx = begin_tenant(&self.pool, key.tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {RUN_COLUMNS} from app_jobs \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4 for update"
        )))
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
        let open = match &row {
            Some(r) => run_of(r)?,
            None => None,
        };
        let Some(open) = open.filter(|r| r.expired || !only_expired) else {
            return Ok(None);
        };
        sqlx::query(
            "update app_jobs set run_id = null, run_slot = null, run_deployment = null, \
                    started_at = null, lease_until = null, updated_at = now() \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(run)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(open))
    }
}

#[async_trait]
impl JobStore for PgJobStore {
    async fn states(&self, tenant: TenantId, app: NodeId) -> Result<Vec<JobState>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select job, schedule, last_slot, {RUN_COLUMNS} from app_jobs \
             where tenant_id = $1 and app_node_id = $2 order by job"
        )))
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(JobState {
                    job: r.try_get("job")?,
                    schedule: r.try_get("schedule")?,
                    last_slot: r.try_get("last_slot")?,
                    run: run_of(r)?,
                })
            })
            .collect()
    }

    async fn claim(&self, r: &NewRun) -> Result<Claimed> {
        let mut tx = begin_tenant(&self.pool, r.key.tenant).await?;
        // The claims of one tenant take turns, so the count of its runs below is exact.
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('app-jobs:' || $1::text, 0))")
            .bind(r.key.tenant)
            .execute(&mut *tx)
            .await?;
        // A first claim makes the row; its last due time is one that no schedule has.
        sqlx::query(
            "insert into app_jobs (tenant_id, app_node_id, job, schedule, last_slot) \
             values ($1, $2, $3, $4, to_timestamp(0)) \
             on conflict (tenant_id, app_node_id, job) do nothing",
        )
        .bind(r.key.tenant)
        .bind(r.key.app)
        .bind(&r.key.job)
        .bind(&r.schedule)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select last_slot, {RUN_COLUMNS} from app_jobs \
             where tenant_id = $1 and app_node_id = $2 and job = $3 for update"
        )))
        .bind(r.key.tenant)
        .bind(r.key.app)
        .bind(&r.key.job)
        .fetch_one(&mut *tx)
        .await?;
        let answer = decide(
            Some(row.try_get("last_slot")?),
            run_of(&row)?.as_ref(),
            r.slot,
        );
        match answer {
            Claimed::Yes => {
                let running: i64 = sqlx::query_scalar(
                    "select count(*) from app_jobs where tenant_id = $1 and run_id is not null \
                     and lease_until > clock_timestamp()",
                )
                .bind(r.key.tenant)
                .fetch_one(&mut *tx)
                .await?;
                if running >= i64::from(r.tenant_runs) {
                    return Ok(Claimed::TenantBusy); // rolls back
                }
                sqlx::query(
                    "update app_jobs set schedule = $4, last_slot = $5, run_id = $6, \
                            run_slot = $5, run_deployment = $7, started_at = null, \
                            lease_until = clock_timestamp() + make_interval(secs => $8), \
                            updated_at = now() \
                     where tenant_id = $1 and app_node_id = $2 and job = $3",
                )
                .bind(r.key.tenant)
                .bind(r.key.app)
                .bind(&r.key.job)
                .bind(&r.schedule)
                .bind(r.slot)
                .bind(r.run)
                .bind(r.deployment)
                .bind(r.lease.as_secs_f64())
                .execute(&mut *tx)
                .await?;
            }
            Claimed::Skipped => {
                sqlx::query(
                    "update app_jobs set schedule = $4, last_slot = $5, updated_at = now() \
                     where tenant_id = $1 and app_node_id = $2 and job = $3",
                )
                .bind(r.key.tenant)
                .bind(r.key.app)
                .bind(&r.key.job)
                .bind(&r.schedule)
                .bind(r.slot)
                .execute(&mut *tx)
                .await?;
            }
            Claimed::Handled | Claimed::TenantBusy => return Ok(answer),
        }
        tx.commit().await?;
        Ok(answer)
    }

    async fn pass(&self, key: &JobKey, schedule: &str, slot: OffsetDateTime) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, key.tenant).await?;
        let done = sqlx::query(
            "insert into app_jobs (tenant_id, app_node_id, job, schedule, last_slot) \
             values ($1, $2, $3, $4, $5) \
             on conflict (tenant_id, app_node_id, job) do update \
             set schedule = excluded.schedule, last_slot = excluded.last_slot, updated_at = now() \
             where app_jobs.run_id is null and app_jobs.last_slot < excluded.last_slot",
        )
        .bind(key.tenant)
        .bind(key.app)
        .bind(&key.job)
        .bind(schedule)
        .bind(slot)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() == 1)
    }

    async fn run(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        let mut tx = begin_tenant(&self.pool, key.tenant).await?;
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

    async fn mark_started(&self, key: &JobKey, run: Uuid, lease: Duration) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, key.tenant).await?;
        let done = sqlx::query(
            "update app_jobs set started_at = clock_timestamp(), \
                    lease_until = clock_timestamp() + make_interval(secs => $5), \
                    updated_at = now() \
             where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id = $4 \
               and started_at is null and lease_until > clock_timestamp()",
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

    async fn finish(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        self.end(key, run, false).await
    }

    async fn expire(&self, key: &JobKey, run: Uuid) -> Result<Option<OpenRun>> {
        self.end(key, run, true).await
    }

    async fn forget(&self, tenant: TenantId, app: NodeId, keep: &[String]) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "delete from app_jobs where tenant_id = $1 and app_node_id = $2 \
             and not (job = any($3)) and run_id is null",
        )
        .bind(tenant)
        .bind(app)
        .bind(keep)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use time::macros::datetime;

    const S: &str = "*/5 * * * *";
    const T0: OffsetDateTime = datetime!(2026-12-22 10:00 UTC);
    const T1: OffsetDateTime = datetime!(2026-12-22 10:05 UTC);
    const T2: OffsetDateTime = datetime!(2026-12-22 10:10 UTC);
    const LONG: Duration = Duration::from_secs(600);
    const SHORT: Duration = Duration::from_millis(50);

    fn new_run(key: &JobKey, slot: OffsetDateTime, lease: Duration) -> NewRun {
        NewRun {
            key: key.clone(),
            schedule: S.into(),
            slot,
            run: Uuid::now_v7(),
            deployment: Uuid::now_v7(),
            lease,
            tenant_runs: 2,
        }
    }

    async fn ran_out() {
        tokio::time::sleep(SHORT * 3).await;
    }

    /// `a` and `b`: two replicas over the same rows. `apps`: three apps of one tenant.
    /// `other`: a tenant that does not have these apps.
    async fn conforms(
        a: Arc<dyn JobStore>,
        b: Arc<dyn JobStore>,
        t: TenantId,
        apps: [NodeId; 3],
        other: TenantId,
    ) {
        let key = |app: usize, job: &str| JobKey {
            tenant: t,
            app: apps[app],
            job: job.into(),
        };
        let k = key(0, "nightly");
        assert_eq!(a.states(t, k.app).await.unwrap(), vec![]);

        // Many claims of one due time by two replicas: one gets it.
        let mut tasks = Vec::new();
        for i in 0..16 {
            let (s, r) = (
                if i % 2 == 0 { a.clone() } else { b.clone() },
                new_run(&k, T0, LONG),
            );
            tasks.push(tokio::spawn(
                async move { (r.run, s.claim(&r).await.unwrap()) },
            ));
        }
        let mut won = Vec::new();
        for x in tasks {
            match x.await.unwrap() {
                (id, Claimed::Yes) => won.push(id),
                (_, answer) => assert_eq!(answer, Claimed::Handled),
            }
        }
        assert_eq!(won.len(), 1);
        let run = won[0];

        // Another tenant sees and changes nothing of it.
        let foreign = JobKey {
            tenant: other,
            ..k.clone()
        };
        assert_eq!(b.states(other, k.app).await.unwrap(), vec![]);
        assert_eq!(b.run(&foreign, run).await.unwrap(), None);
        assert!(!b.mark_started(&foreign, run, LONG).await.unwrap());
        assert_eq!(b.finish(&foreign, run).await.unwrap(), None);

        // It starts once.
        assert!(!b.mark_started(&k, Uuid::now_v7(), LONG).await.unwrap());
        assert!(a.mark_started(&k, run, LONG).await.unwrap());
        assert!(!b.mark_started(&k, run, LONG).await.unwrap());

        // While it goes on, the next due time is skipped, once.
        assert_eq!(
            b.claim(&new_run(&k, T1, LONG)).await.unwrap(),
            Claimed::Skipped
        );
        assert_eq!(
            a.claim(&new_run(&k, T1, LONG)).await.unwrap(),
            Claimed::Handled
        );
        assert!(!a.pass(&k, S, T2).await.unwrap());
        assert_eq!(a.expire(&k, run).await.unwrap(), None);

        // It ends once; the skipped due time does not come back, the next one starts.
        let ended = b.finish(&k, run).await.unwrap().unwrap();
        assert!(ended.started && !ended.expired && ended.slot == T0 && ended.id == run);
        assert_eq!(a.finish(&k, run).await.unwrap(), None);
        assert_eq!(
            a.claim(&new_run(&k, T1, LONG)).await.unwrap(),
            Claimed::Handled
        );
        let r = new_run(&k, T2, SHORT);
        assert_eq!(a.claim(&r).await.unwrap(), Claimed::Yes);

        // The claim runs out before the start: no start any more, and the due time is free.
        ran_out().await;
        assert!(!a.mark_started(&k, r.run, LONG).await.unwrap());
        assert_eq!(
            b.claim(&new_run(&k, T1, LONG)).await.unwrap(),
            Claimed::Handled
        );
        let again = new_run(&k, T2, LONG);
        assert_eq!(b.claim(&again).await.unwrap(), Claimed::Yes);
        assert_eq!(
            a.finish(&k, r.run).await.unwrap(),
            None,
            "the old claim ends nothing"
        );

        // A started run that runs out is never started again: it is ended, then the job goes on.
        assert!(b.mark_started(&k, again.run, SHORT).await.unwrap());
        ran_out().await;
        assert!(!b.mark_started(&k, again.run, LONG).await.unwrap());
        let next = T2 + time::Duration::minutes(5);
        assert_eq!(
            a.claim(&new_run(&k, next, LONG)).await.unwrap(),
            Claimed::Handled
        );
        let state = a.states(t, k.app).await.unwrap().remove(0);
        assert_eq!((state.job.as_str(), state.last_slot), ("nightly", T2));
        assert!(state.run.is_some_and(|r| r.expired && r.started));
        let lost = a.expire(&k, again.run).await.unwrap().unwrap();
        assert!(lost.started && lost.expired);
        assert_eq!(b.expire(&k, again.run).await.unwrap(), None);
        assert_eq!(
            a.claim(&new_run(&k, T2, LONG)).await.unwrap(),
            Claimed::Handled
        );

        // Passed due times are told once.
        assert!(a.pass(&k, S, next).await.unwrap());
        assert!(!b.pass(&k, S, next).await.unwrap());
        assert!(b.pass(&key(1, "first"), S, T0).await.unwrap());
        assert_eq!(
            a.claim(&new_run(&k, next, LONG)).await.unwrap(),
            Claimed::Handled
        );

        // At most two runs of the tenant; a third waits and is not lost.
        let one = new_run(&key(1, "a"), T0, LONG);
        let two = new_run(&key(1, "b"), T0, SHORT);
        let three = new_run(&key(2, "c"), T0, LONG);
        assert_eq!(a.claim(&one).await.unwrap(), Claimed::Yes);
        assert_eq!(b.claim(&two).await.unwrap(), Claimed::Yes);
        assert_eq!(a.claim(&three).await.unwrap(), Claimed::TenantBusy);
        ran_out().await;
        assert_eq!(b.claim(&three).await.unwrap(), Claimed::Yes);

        // Forgotten jobs keep their open runs.
        a.forget(t, apps[1], &["b".into()]).await.unwrap();
        let left: Vec<String> = a
            .states(t, apps[1])
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.job)
            .collect();
        assert_eq!(left, ["a", "b"]);
        a.finish(&one.key, one.run).await.unwrap().unwrap();
        a.forget(t, apps[1], &[]).await.unwrap();
        let left: Vec<String> = a
            .states(t, apps[1])
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.job)
            .collect();
        assert_eq!(left, ["b"]);
    }

    #[tokio::test]
    async fn memory_store_conforms() {
        let s: Arc<dyn JobStore> = Arc::new(MemoryJobStore::default());
        let id = || NodeId(Uuid::now_v7());
        conforms(
            s.clone(),
            s,
            TenantId(Uuid::now_v7()),
            [id(), id(), id()],
            TenantId(Uuid::now_v7()),
        )
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_conforms(pool: sqlx::PgPool) {
        use crate::apps::roles::conformance::tests::{pg_app, pg_tenant};
        let (t, u) = pg_tenant(&pool).await;
        let (other, _) = pg_tenant(&pool).await;
        let apps = [
            pg_app(&pool, t, u).await,
            pg_app(&pool, t, u).await,
            pg_app(&pool, t, u).await,
        ];
        let replica = || Arc::new(PgJobStore::new(pool.clone()));
        conforms(replica(), replica(), t, apps, other).await;
    }
}
