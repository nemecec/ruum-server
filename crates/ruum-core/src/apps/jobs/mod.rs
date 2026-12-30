//! The scheduled jobs of apps (card R-5; `docs/DESIGN.md` section 9.11, decision 21; `jobs` in
//! `contracts/manifests/app.schema.json`): the core side of the scheduler in `ruum-runtime-api`.
//!
//! The runtime API holds no database credential and no signing key, so the core decides what is
//! due and signs the token; the runtime API calls the app. Three steps, each a route of the
//! core's internal listener under `/internal/runtime/v1/jobs` ([`wire`]):
//!
//! 1. `claim`: every replica of the runtime API asks every few seconds. The core claims due times
//!    from the shared queue ([`store::JobStore`]), so one due time goes to one replica. The same
//!    round does the upkeep of the queue ([`JobService::claim`]).
//! 2. `start`: for a claimed run, the core checks again that the deployment is the live one and
//!    that the app is not in the trash or suspended, finds its sandbox (a sleeping app is woken, as
//!    for a call through the internal gateway), signs the `Ruum-User` (`actor: app`, `sub` the
//!    app itself) and marks the run as started, once.
//! 3. `done`: the result. The core ends the run and keeps its record in one transaction.
//!
//! `address` says where to send the request of a started run. The runtime API asks right before
//! every connection, also each time it connects again: a sandbox may end meanwhile, and its
//! address may go to a sandbox of another tenant. The core answers only with the address of an
//! instance whose status names the run's tenant, app and deployment, and not for an app that no
//! longer serves. `alive` keeps the sandbox of a long run awake, renews the run's lease, and says
//! whether the run is still open; when it is not, the runtime API closes the request. No step
//! wakes or keeps a sandbox of a space over its usage cap (`crate::usage::caps`, card I-8).
//!
//! # Who may call
//!
//! These routes act for no app's token: they have a credential of their own ([`AppJobs`],
//! `RUUM_RUNTIME_JOBS_TOKEN_FILE` in both binaries), so the gateway, the edge or a sandbox that
//! reached the listener can neither take runs away nor get a token. Without the credential the
//! routes refuse, and a manifest with `jobs` is refused at the deployment (fail closed).
//!
//! # The rules
//!
//! - **Only the live deployment has a schedule.** Previews run no jobs. A replaced deployment
//!   or a trashed app stops at once: each claim checks that the deployment serves, and the
//!   transaction that starts a run checks it again under locks. A run that started before may
//!   finish (design 9.11).
//! - **One run at a time per job**, across deployments: a due time while a run goes on is
//!   skipped, and so is one while the app is suspended.
//! - **A due time starts at most one run.** A claim whose replica stopped before the start may be
//!   claimed again; a started run never is, whatever happened to it.
//! - **A lost run frees its job only when its request is past its timeout.** The lease of a started
//!   run is longer than the connect limit and the timeout together. When the core sees that it ran
//!   out, it waits as long again by its own monotonic clock ([`OpenRun::lasts`]) before it ends the
//!   run. So the request is past its timeout then, however the database clock jumped and also when
//!   the replica that sent it stands still. A scheduler that lives renews the lease meanwhile.
//!   What no lease can stop is code of the app that works on after the job's timeout: a later run
//!   may overlap with it.
//! - **Missed due times are recorded, not piled up**: a due time older than [`START_WINDOW`]
//!   does not start; the newest one is recorded.
//! - **The timeout** is the job's `timeout_seconds` (default [`DEFAULT_TIMEOUT`]). The runtime API
//!   closes the request then; a run has no retry (the manifest has no retry policy).
//!
//! Every run, skip and miss is one record in the app's logs (`ruum.job`, `ruum.run`,
//! `ruum.outcome`, and `ruum.status` with the app's answer), written by the platform. The record is
//! stored with the change it tells about and goes to the logs after that, again until it is
//! written (for a day): when a core stops between the write and the delete, the logs have it
//! twice, with the same `ruum.run` and `ruum.due`.
//!
//! The clock of the database says what is due, so the cores' clocks do not matter.
//!
//! All numbers here are PROVISIONAL, not measured.

pub mod cron;
pub mod store;

use super::manifest::job_problem;
use super::runtime_api::RuntimeApiService;
use super::runtime_api::wire::Caller;
use crate::Services;
use crate::error::{Error, Result};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
use crate::ids::{NodeId, TenantId};
use crate::providers::Problem;
use crate::runtime::SecretValue;
use crate::telemetry::SourceIdentity;
use cron::Cron;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::{DueJob, JobKey, JobRecord, JobStore, Marked, NewRun, OpenRun, PendingRecord, SyncJob};
use time::OffsetDateTime;
use uuid::Uuid;
use wire::*;

/// The most jobs of one app (also `maxProperties` of the schema).
pub const MAX_JOBS_PER_APP: usize = 10;
/// The shortest time between two due times of a job.
pub const MIN_INTERVAL_MINUTES: u16 = 5;
/// The timeout of a job that names none.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest timeout (also `maximum` of the schema).
pub const MAX_TIMEOUT: Duration = Duration::from_secs(900);
/// How late a run may start; an older due time is missed.
pub const START_WINDOW: Duration = Duration::from_secs(10 * 60);
/// The runs of one tenant at a time; a due time over it waits within [`START_WINDOW`].
pub const TENANT_RUNS: u32 = 5;
/// How long a claim lasts until its run starts: longer than the runtime API tries to wake the app
/// ([`WAKE_LIMIT`]).
pub const CLAIM_LEASE: Duration = Duration::from_secs(150);
/// How long the runtime API tries to wake the app of a claimed run.
pub const WAKE_LIMIT: Duration = Duration::from_secs(90);
/// How long the runtime API connects again to an app that runs but does not listen yet; less
/// than the life of the run's token.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(40);
/// What the lease of a started run has on top of the connect limit and the timeout: the requests
/// that end the run.
pub const LEASE_MARGIN: Duration = Duration::from_secs(60);
/// What `alive` gives a started run at least, from now on.
pub const ALIVE_LEASE: Duration = Duration::from_secs(180);
/// The longest lease of a started run, and so the longest wait before a run is lost.
pub const MAX_LEASE: Duration =
    Duration::from_secs(CONNECT_LIMIT.as_secs() + MAX_TIMEOUT.as_secs() + LEASE_MARGIN.as_secs());
/// The life of the `Ruum-User` of a run.
pub const JOB_USER_TOKEN_SECONDS: i64 = 60;
/// The most runs one `claim` gives.
pub const MAX_CLAIM: u32 = 64;
/// The shortest credential of the scheduler.
pub const MIN_TOKEN_BYTES: usize = 32;
/// The longest schedule (also the check of `app_jobs.schedule`).
pub const MAX_SCHEDULE_CHARS: usize = 200;

// The bounds of one round of upkeep. The next round goes on where this one stopped.
/// The live deployments looked through for new ones.
const DISCOVER: u32 = 1000;
/// The new deployments whose rows are made.
const SYNCS: usize = 50;
/// The runs that ran out, and the due times skipped because a run goes on.
const SETTLES: u32 = 200;
/// The runs that ran out are read up to this many: more than all replicas have at a time, since
/// the started ones stay in the list while they wait.
const EXPIRED: u32 = 5000;
/// How long the upkeep may take.
const UPKEEP_LIMIT: Duration = Duration::from_secs(5);
/// How long each read of a round may take, with its wait for a connection: the clock and the queue.
const READ_LIMIT: Duration = Duration::from_secs(3);
/// How long after its begin a round still begins a claim, and how long one claim may take.
const CLAIMS_LIMIT: Duration = Duration::from_secs(10);
const CLAIM_ONE_LIMIT: Duration = Duration::from_secs(5);
/// How long the runtime API waits for a round. A round that has claimed something answers before.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(20);
const _: () =
    assert!(CLAIMS_LIMIT.as_secs() + CLAIM_ONE_LIMIT.as_secs() + 3 < CLAIM_TIMEOUT.as_secs());

// The writing of records into the logs ([`JobService::publish_forever`]).
/// How many are taken at a time, in all and of one tenant.
const RECORDS: u32 = 64;
const RECORDS_PER_TENANT: u32 = 4;
/// How many are written at the same time, and how long one may take.
const RECORD_WRITES: usize = 16;
const RECORD_LIMIT: Duration = Duration::from_secs(5);
/// How often the records are looked at when nothing tells of a new one.
const PUBLISH_EVERY: Duration = Duration::from_secs(5);

// The run's lease outlives the longest run, and a claim outlives the wake.
const _: () = assert!(CLAIM_LEASE.as_secs() > WAKE_LIMIT.as_secs() + 30);
const _: () = assert!(CONNECT_LIMIT.as_secs() < JOB_USER_TOKEN_SECONDS as u64);

/// The types of the routes `claim`, `start`, `address`, `alive` and `done`.
pub mod wire {
    use super::*;
    use crate::apps::runtime_api::wire::SignedUserToken;
    use serde::{Deserialize, Serialize};

    /// The routes, under `runtime_api::wire::PREFIX`.
    pub const CLAIM: &str = "/jobs/claim";
    pub const START: &str = "/jobs/start";
    pub const ADDRESS: &str = "/jobs/address";
    pub const ALIVE: &str = "/jobs/alive";
    pub const DONE: &str = "/jobs/done";

    /// `POST /jobs/claim`: gives at most `limit` runs.
    #[derive(Clone, Copy, Debug, Serialize, Deserialize)]
    pub struct ClaimQuery {
        pub limit: u32,
    }

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    pub struct ClaimAnswer {
        pub runs: Vec<JobRun>,
    }

    /// Names a claimed run.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RunRef {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub job: String,
        pub run_id: Uuid,
    }

    /// A claimed run.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct JobRun {
        #[serde(flatten)]
        pub run: RunRef,
        /// The path of the app that the run calls.
        pub path: String,
        pub timeout_seconds: u64,
        /// The due time (seconds since 1970), for the runtime API's log. `None` from a core of a
        /// release before card JOBS-1.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub due: Option<i64>,
    }

    /// The answer of `POST /jobs/start` (a [`RunRef`]).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum StartAnswer {
        /// The app is awake and the run counts as started: ask for the address and call it.
        Ready { user_token: SignedUserToken },
        /// The app wakes, or the workspace has its most sandboxes: ask again.
        Wait { reason: NotStarted },
        /// Do not call the app. The runtime API still sends `done`.
        No { reason: NotStarted },
    }

    /// The answer of `POST /jobs/address` (a [`RunRef`]), good for one connection made at once.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum AddressAnswer {
        Ready {
            /// `None`: the core has no sandboxes (the runtime API uses a test upstream).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            upstream_url: Option<String>,
        },
        /// As [`StartAnswer::Wait`].
        Wait { reason: NotStarted },
        /// Do not call the app (any more).
        No { reason: NotStarted },
    }

    /// Why a run did not start.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum NotStarted {
        /// The app did not wake in time.
        Starting,
        /// The workspace has its most running sandboxes.
        OverLimit,
        /// The app's instance does not run (it crashed).
        NotRunning,
        /// The deployment is no longer live, or the app is in the trash or suspended.
        Gone,
        /// The run is not claimed any more, or it started before.
        NotClaimed,
        /// The core could not answer.
        Error,
    }

    /// How a run ended.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "outcome", rename_all = "snake_case")]
    pub enum RunEnd {
        /// The app answered; a `2xx` is a success.
        Answered {
            status: u16,
        },
        /// The app did not end its answer within the job's timeout.
        TimedOut,
        /// No answer, or it broke off.
        NoAnswer,
        NotStarted {
            reason: NotStarted,
        },
    }

    /// `POST /jobs/done`.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct RunDone {
        #[serde(flatten)]
        pub run: RunRef,
        pub end: RunEnd,
        /// From the request to the app to the end of its answer.
        pub duration_ms: u64,
    }

    /// The answer of `POST /jobs/done`: whether the run was open.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DoneAnswer {
        pub recorded: bool,
    }
}

/// What turns jobs on ([`crate::Services::app_jobs`]): the shared rows and the credential of the
/// scheduler.
pub struct AppJobs {
    pub store: Arc<dyn JobStore>,
    token: SecretValue,
    /// Where this process goes on: looking for new deployments, reading the queue, and writing
    /// records.
    discovered: Cursor<(TenantId, NodeId)>,
    claimed: Cursor<TenantId>,
    published: Cursor<TenantId>,
    /// There are new records.
    records: tokio::sync::Notify,
    /// [`MAX_LEASE`]; tests set it shorter.
    pub longest_wait: Duration,
    /// See [`AppJobs::missed_count`].
    missed: AtomicU64,
    /// The started runs whose lease has run out (the run and that lease), and since when this
    /// process knows it.
    lapsed: Mutex<HashMap<(Uuid, i64), tokio::time::Instant>>,
}

/// A place in a list that is walked in rounds.
struct Cursor<T>(Mutex<Option<T>>);

impl<T: Copy + PartialEq> Cursor<T> {
    fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn get(&self) -> Option<T> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Moves on from `from` to `to`; a round that is slower than another one moves nothing.
    fn advance(&self, from: Option<T>, to: Option<T>) {
        let mut at = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *at == from {
            *at = to;
        }
    }
}

impl AppJobs {
    /// `None` when `token` is shorter than [`MIN_TOKEN_BYTES`].
    pub fn new(store: Arc<dyn JobStore>, token: SecretValue) -> Option<Self> {
        (token.expose().len() >= MIN_TOKEN_BYTES).then(|| Self {
            store,
            token,
            discovered: Cursor::new(),
            claimed: Cursor::new(),
            published: Cursor::new(),
            records: tokio::sync::Notify::new(),
            longest_wait: MAX_LEASE,
            missed: AtomicU64::new(0),
            lapsed: Mutex::default(),
        })
    }

    /// How often this process recorded that due times of a job were missed (backlog T-472).
    pub fn missed_count(&self) -> u64 {
        self.missed.load(Ordering::Relaxed)
    }

    /// The scheduler is behind (backlog T-472): `deploy/staging/ops/jobs-check.sh` counts this
    /// line, so keep its text.
    fn missed(&self, key: &JobKey) {
        self.missed.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            target: "ruum::jobs", tenant = %key.tenant, app = %key.app, job = %key.job,
            "a due time of a job was missed"
        );
    }

    /// Which of the started runs in `expired` (all that ran out now) are lost: this process has
    /// known for the length of the lease that it ran out. A renewed lease starts the time again.
    fn lost(&self, expired: &[(JobKey, OpenRun)]) -> HashSet<Uuid> {
        let now = tokio::time::Instant::now();
        let mut lapsed = self.lapsed.lock().unwrap_or_else(|e| e.into_inner());
        let before = std::mem::take(&mut *lapsed);
        let mut lost = HashSet::new();
        for (_, run) in expired.iter().filter(|(_, run)| run.started) {
            let key = (run.id, run.lease);
            let since = before.get(&key).copied().unwrap_or(now);
            lapsed.insert(key, since);
            if now.duration_since(since) >= run.lasts.min(self.longest_wait) {
                lost.insert(run.id);
            }
        }
        lost
    }

    /// Whether `bearer` is the scheduler's credential (compared in constant time).
    pub fn admits(&self, bearer: &str) -> bool {
        crate::identity::secret::constant_time_eq(bearer.as_bytes(), self.token.expose().as_bytes())
    }
}

/// Reads the scheduler's credential from a mounted file (both binaries). The error never holds
/// the value.
pub fn token_from_file(path: &std::path::Path) -> std::result::Result<SecretValue, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("cannot read it: {}", e.kind()))?;
    let token = raw.trim();
    if token.len() < MIN_TOKEN_BYTES {
        return Err(format!("it must hold at least {MIN_TOKEN_BYTES} bytes"));
    }
    Ok(SecretValue::new(token.to_owned()))
}

/// One job of a manifest.
#[derive(Clone, Debug)]
pub struct Job {
    pub name: String,
    pub schedule: String,
    pub cron: Cron,
    pub path: String,
    pub timeout: Duration,
}

/// The jobs of `jobs` in a manifest, in name order. An entry that breaks the rules of today (a
/// deployment from before a bound) is left out.
pub fn jobs_of(jobs: &Value) -> Vec<Job> {
    let Some(all) = jobs.as_object() else {
        return Vec::new();
    };
    let mut out: Vec<Job> = all
        .iter()
        .filter_map(|(name, j)| {
            let schedule = j.get("schedule")?.as_str()?.to_owned();
            if schedule.len() > MAX_SCHEDULE_CHARS {
                return None;
            }
            let cron = Cron::parse(&schedule).ok()?;
            let path = j.get("path")?.as_str().filter(|p| p.starts_with('/'))?;
            let timeout = j
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .map_or(DEFAULT_TIMEOUT, Duration::from_secs);
            (cron.shortest_gap_minutes() >= MIN_INTERVAL_MINUTES).then(|| Job {
                name: name.clone(),
                schedule,
                cron,
                path: path.to_owned(),
                timeout: timeout.clamp(Duration::from_secs(1), MAX_TIMEOUT),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.truncate(MAX_JOBS_PER_APP);
    out
}

/// The rules of `jobs` that the schema cannot say: a schedule that cron can read and that is due
/// at all, and [`MIN_INTERVAL_MINUTES`].
pub(crate) fn manifest_problems(manifest: &Value, problems: &mut Vec<Problem>) {
    let Some(jobs) = manifest.get("jobs").and_then(Value::as_object) else {
        return;
    };
    for (name, job) in jobs {
        let Some(schedule) = job.get("schedule").and_then(Value::as_str) else {
            continue;
        };
        if schedule.len() > MAX_SCHEDULE_CHARS {
            let text = format!("a schedule has at most {MAX_SCHEDULE_CHARS} characters");
            problems.push(job_problem(name, "schedule_invalid", text));
            continue;
        }
        match Cron::parse(schedule) {
            Err(e) => problems.push(job_problem(name, "schedule_invalid", e.to_string())),
            Ok(c) if c.shortest_gap_minutes() < MIN_INTERVAL_MINUTES => problems.push(job_problem(
                name,
                "schedule_too_often",
                format!("a job runs at most every {MIN_INTERVAL_MINUTES} minutes"),
            )),
            Ok(_) => {}
        }
    }
}

/// A record without a run.
fn no_run(due: &DueJob, slot: OffsetDateTime, outcome: &str, reason: Option<&str>) -> JobRecord {
    JobRecord {
        deployment: due.deployment,
        job: due.key.job.clone(),
        run: None,
        slot,
        outcome: outcome.into(),
        reason: reason.map(Into::into),
        status: None,
        duration_ms: None,
    }
}

/// A record of `run`.
fn of_run(job: &str, run: &OpenRun, outcome: &str) -> JobRecord {
    JobRecord {
        deployment: run.deployment,
        job: job.into(),
        run: Some(run.id),
        slot: run.slot,
        outcome: outcome.into(),
        reason: None,
        status: None,
        duration_ms: None,
    }
}

impl NotStarted {
    fn as_str(self) -> &'static str {
        match self {
            NotStarted::Starting => "starting",
            NotStarted::OverLimit => "over_limit",
            NotStarted::NotRunning => "not_running",
            NotStarted::Gone => "gone",
            NotStarted::NotClaimed => "not_claimed",
            NotStarted::Error => "error",
        }
    }
}

/// The service behind the routes.
#[derive(Clone)]
pub struct JobService {
    s: Services,
    runtime: RuntimeApiService,
}

fn live_caller(tenant: TenantId, app: NodeId, deployment: Uuid) -> Caller {
    Caller {
        tenant_id: tenant,
        app_id: app,
        principal: app.0,
        deployment_id: deployment,
        environment: AppEnv::Live,
    }
}

impl JobService {
    pub fn new(s: &Services) -> Self {
        Self {
            s: s.clone(),
            runtime: RuntimeApiService::new(s),
        }
    }

    /// Whether `bearer` is the scheduler's credential. False when jobs are off.
    pub fn admits(&self, bearer: &str) -> bool {
        self.s.app_jobs.as_ref().is_some_and(|j| j.admits(bearer))
    }

    fn store(&self) -> Result<&Arc<dyn JobStore>> {
        Ok(&self.jobs()?.store)
    }

    fn jobs(&self) -> Result<&Arc<AppJobs>> {
        let off = || Error::Internal("scheduled jobs are off".into());
        self.s.app_jobs.as_ref().ok_or_else(off)
    }

    /// `POST /jobs/claim`: one round. The upkeep of the queue first (each part bounded, and one
    /// that fails never stops the others): the rows of new live deployments, the runs that ran
    /// out, the due times to skip. Then at most `limit` claims. It ends in time for the runtime
    /// API to get the claims, however slow the database is.
    pub async fn claim(&self, limit: u32) -> Result<Vec<JobRun>> {
        let begun = tokio::time::Instant::now();
        let now = in_time(self.store()?.now()).await?;
        self.round(limit, now, begun).await
    }

    /// [`Self::claim`] at `now` (tests).
    pub async fn claim_at(&self, limit: u32, now: OffsetDateTime) -> Result<Vec<JobRun>> {
        self.round(limit, now, tokio::time::Instant::now()).await
    }

    async fn round(
        &self,
        limit: u32,
        now: OffsetDateTime,
        begun: tokio::time::Instant,
    ) -> Result<Vec<JobRun>> {
        let jobs = self.jobs()?;
        let upkeep = async {
            warn_on("the runs that ran out", self.settle(now).await);
            warn_on("the due times to skip", self.skip(now).await);
            warn_on("the new deployments with jobs", self.discover().await);
        };
        if tokio::time::timeout(UPKEEP_LIMIT, upkeep).await.is_err() {
            tracing::warn!(target: "ruum::jobs", "the upkeep of the due jobs was cut short");
        }
        let limit = limit.min(MAX_CLAIM);
        let mut runs = Vec::new();
        if limit > 0 {
            let after = jobs.claimed.get();
            let due = jobs.store.due(now, TENANT_RUNS, limit, after);
            let (due, next) = in_time(due).await?;
            jobs.claimed.advance(after, next);
            for due in due {
                if begun.elapsed() > CLAIMS_LIMIT {
                    break;
                }
                let claim = tokio::time::timeout(CLAIM_ONE_LIMIT, self.claim_one(&due, now));
                match claim.await {
                    Ok(Ok(Some(run))) => runs.push(run),
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => warn_job(&due.key, &e, "a due job could not be claimed"),
                    Err(_) => tracing::warn!(
                        target: "ruum::jobs", tenant = %due.key.tenant, app = %due.key.app,
                        "the claim of a due job took too long"
                    ),
                }
            }
        }
        jobs.records.notify_one();
        Ok(runs)
    }

    /// Makes the rows of live deployments that have none, at most [`SYNCS`].
    async fn discover(&self) -> Result<()> {
        let jobs = self.jobs()?;
        let after = jobs.discovered.get();
        let page = self.s.apps.store().live_job_apps(after, DISCOVER).await?;
        let all: Vec<_> = page
            .iter()
            .map(|l| (l.tenant_id, l.app_id, l.deployment_id))
            .collect();
        let synced = jobs.store.synced(&all).await?;
        // At the end of the list the next round starts again.
        let mut next = match page.last() {
            Some(l) if page.len() == DISCOVER as usize => Some((l.tenant_id, l.app_id)),
            _ => None,
        };
        let new = all.iter().filter(|l| !synced.contains(&l.2));
        for (n, (tenant, app, _)) in new.enumerate() {
            if n == SYNCS {
                break;
            }
            if n + 1 == SYNCS {
                next = Some((*tenant, *app));
            }
            if let Err(e) = self.sync(*tenant, *app).await {
                tracing::warn!(
                    target: "ruum::jobs", tenant = %tenant, app = %app, error = %e,
                    "the jobs of a deployment could not be read"
                );
            }
        }
        jobs.discovered.advance(after, next);
        Ok(())
    }

    /// Makes the rows of the app those of its live deployment. A new schedule is due for the first
    /// time after the deployment went live.
    async fn sync(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let apps = self.s.apps.store();
        let live = apps.get_app(tenant, app).await?;
        let Some(id) = live.and_then(|a| a.live_deployment_id) else {
            return Ok(());
        };
        let Some(dep) = apps.get_deployment(tenant, app, id).await? else {
            return Ok(());
        };
        let since = dep.published_at.unwrap_or(dep.created_at);
        let jobs = dep.manifest.as_ref().and_then(|m| m.get("jobs"));
        let jobs: Vec<SyncJob> = jobs
            .map(jobs_of)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|j| {
                Some(SyncJob {
                    first_due: j.cron.next_after(since)?,
                    job: j.name,
                    schedule: j.schedule,
                })
            })
            .collect();
        self.store()?.sync(tenant, app, id, &jobs).await
    }

    /// Ends the runs whose lease ran out: a started one is lost, after its wait
    /// ([`AppJobs::lost`]). One that never started goes back
    /// into the queue while its due time is young enough and still the newest one.
    async fn settle(&self, now: OffsetDateTime) -> Result<()> {
        let store = self.store()?;
        let mut expired = store.expired(EXPIRED).await?;
        let lost = self.jobs()?.lost(&expired);
        expired.retain(|(_, run)| {
            if run.started && !lost.contains(&run.id) {
                return false;
            }
            true
        });
        for (key, run) in expired.into_iter().take(SETTLES as usize) {
            let ended = async {
                let young = now - run.slot <= START_WINDOW;
                if !run.started && young && store.expire(&key, &run, now, None).await? {
                    return Ok(());
                }
                let outcome = if run.started { "lost" } else { "missed" };
                if !run.started {
                    self.jobs()?.missed(&key);
                }
                let record = of_run(&key.job, &run, outcome);
                store.expire(&key, &run, now, Some(&record)).await?;
                Ok::<_, Error>(())
            };
            if let Err(e) = ended.await {
                warn_job(&key, &e, "a run that ran out could not be ended");
            }
        }
        Ok(())
    }

    /// Skips the due times of jobs whose run goes on.
    async fn skip(&self, now: OffsetDateTime) -> Result<()> {
        let store = self.store()?;
        for due in store.due_running(now, SETTLES).await? {
            let Some((slot, next)) = slots(&due, now) else {
                continue;
            };
            let record = no_run(&due, slot, "skipped", Some("still_running"));
            if let Err(e) = store.advance(&due, next, true, Some(&record)).await {
                warn_job(&due.key, &e, "a due time could not be skipped");
            }
        }
        Ok(())
    }

    /// Claims one due time. `None`: handled elsewhere, or there is nothing to run.
    async fn claim_one(&self, due: &DueJob, now: OffsetDateTime) -> Result<Option<JobRun>> {
        let store = self.store()?;
        let key = &due.key;
        let Some((slot, next)) = slots(due, now) else {
            return Ok(None);
        };
        let caller = live_caller(key.tenant, key.app, due.deployment);
        let Some((_, dep)) = self.runtime.serving(&caller).await? else {
            let row = self.s.apps.store().get_app(key.tenant, key.app).await?;
            if row.is_none_or(|r| r.live_deployment_id != Some(due.deployment)) {
                // Replaced: the rows of the new deployment, or none.
                self.sync(key.tenant, key.app).await?;
                return Ok(None);
            }
            // An app in the trash has no schedule: nothing to say. Suspended: a skip.
            let record = (!self.trashed(key).await?)
                .then(|| no_run(due, slot, "skipped", Some("app_suspended")));
            store.advance(due, next, false, record.as_ref()).await?;
            return Ok(None);
        };
        if now - slot > START_WINDOW {
            self.jobs()?.missed(key);
            let record = no_run(due, slot, "missed", None);
            store.advance(due, next, false, Some(&record)).await?;
            return Ok(None);
        }
        let job = dep
            .manifest
            .as_ref()
            .and_then(|m| m.get("jobs"))
            .and_then(|jobs| jobs_of(jobs).into_iter().find(|j| j.name == key.job));
        let Some(job) = job else {
            // The rules of today refuse the job: its row goes.
            self.sync(key.tenant, key.app).await?;
            return Ok(None);
        };
        let run = Uuid::now_v7();
        let claim = NewRun {
            due: due.clone(),
            slot,
            next,
            run,
            lease: CLAIM_LEASE,
            tenant_runs: TENANT_RUNS,
            // Older due times that nobody handled: one record, for the oldest.
            record: (slot != due.next_due).then(|| no_run(due, due.next_due, "missed", None)),
        };
        let run = JobRun {
            run: RunRef {
                tenant_id: key.tenant,
                app_id: key.app,
                job: job.name,
                run_id: run,
            },
            path: job.path,
            timeout_seconds: job.timeout.as_secs(),
            due: Some(slot.unix_timestamp()),
        };
        if !store.claim(&claim).await? {
            return Ok(None);
        }
        if claim.record.is_some() {
            self.jobs()?.missed(key);
        }
        Ok(Some(run))
    }

    async fn trashed(&self, key: &JobKey) -> Result<bool> {
        let ctx = super::bindings::app_ctx(key.tenant, key.app);
        match self.s.nodes.is_trashed(&ctx, key.app).await {
            Ok(trashed) => Ok(trashed),
            Err(Error::Api(a)) if a.code == crate::error::ErrorCode::NotFound => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn upstream_query(r: &RunRef, deployment: Uuid) -> UpstreamQuery {
        UpstreamQuery {
            tenant_id: r.tenant_id,
            app_id: r.app_id,
            deployment_id: deployment,
            environment: AppEnv::Live,
        }
    }

    /// `POST /jobs/start` (see the module docs).
    pub async fn start(&self, r: &RunRef) -> Result<StartAnswer> {
        let no = |reason| Ok(StartAnswer::No { reason });
        let store = self.store()?;
        let key = key_of_ref(r);
        let open = store.run(&key, r.run_id).await?;
        let Some(open) = open.filter(|o| !o.started && !o.expired) else {
            return no(NotStarted::NotClaimed);
        };
        let caller = live_caller(r.tenant_id, r.app_id, open.deployment);
        let Some((_, dep)) = self.runtime.serving(&caller).await? else {
            return no(NotStarted::Gone);
        };
        let timeout = dep
            .manifest
            .as_ref()
            .and_then(|m| m.get("jobs"))
            .and_then(|jobs| jobs_of(jobs).into_iter().find(|j| j.name == r.job))
            .map(|j| j.timeout);
        let Some(timeout) = timeout else {
            return no(NotStarted::Gone);
        };
        match self.locate(r, open.deployment).await? {
            // The address is not kept: `address` gives it when it is used.
            AddressAnswer::Ready { .. } => {}
            AddressAnswer::Wait { reason } => return Ok(StartAnswer::Wait { reason }),
            AddressAnswer::No { reason } => return no(reason),
        }
        let user_token = self.user_token(r).await?;
        // The wake took its time: does the deployment still serve? The Postgres store checks it
        // once more, under locks, in the transaction that starts the run.
        if self.runtime.serving(&caller).await?.is_none() {
            return no(NotStarted::Gone);
        }
        if self.capped(r.tenant_id) {
            return no(NotStarted::OverLimit);
        }
        // The last step: after it the run counts as started, also when the answer gets lost.
        let lease = CONNECT_LIMIT + timeout + LEASE_MARGIN;
        match store.mark_started(&key, r.run_id, lease).await? {
            Marked::Yes => Ok(StartAnswer::Ready { user_token }),
            Marked::NotClaimed => no(NotStarted::NotClaimed),
            Marked::Gone => no(NotStarted::Gone),
        }
    }

    /// `POST /jobs/address`: where the request of a started run goes now (see the module docs).
    pub async fn address(&self, r: &RunRef) -> Result<AddressAnswer> {
        let no = |reason| Ok(AddressAnswer::No { reason });
        let open = self.store()?.run(&key_of_ref(r), r.run_id).await?;
        let Some(open) = open.filter(|o| o.started && !o.expired) else {
            return no(NotStarted::NotClaimed);
        };
        let caller = live_caller(r.tenant_id, r.app_id, open.deployment);
        if self.runtime.serving(&caller).await?.is_none() {
            return no(NotStarted::Gone);
        }
        self.locate(r, open.deployment).await
    }

    /// Whether a usage cap stops the live apps of the space (card I-8). The directory of the
    /// sandboxes does not ask it for a request, so every way to the directory asks it here first. It
    /// asks only for the start after a release (card LR-4), which no request begins.
    fn capped(&self, tenant: TenantId) -> bool {
        self.s.usage.stops(tenant, super::store::Environment::Live)
    }

    /// The address of the deployment's running instance, whose status the directory reads and
    /// checks now; a sleeping one is woken, but not in a space over its usage cap.
    async fn locate(&self, r: &RunRef, deployment: Uuid) -> Result<AddressAnswer> {
        if self.capped(r.tenant_id) {
            let reason = NotStarted::OverLimit;
            return Ok(AddressAnswer::No { reason });
        }
        let Some(dir) = &self.s.sandboxes else {
            return Ok(AddressAnswer::Ready { upstream_url: None });
        };
        let answer = dir.upstream(&Self::upstream_query(r, deployment)).await?;
        Ok(match answer {
            UpstreamAnswer::Ready { url } => AddressAnswer::Ready {
                upstream_url: Some(url),
            },
            UpstreamAnswer::Starting => AddressAnswer::Wait {
                reason: NotStarted::Starting,
            },
            UpstreamAnswer::OverLimit => AddressAnswer::Wait {
                reason: NotStarted::OverLimit,
            },
            UpstreamAnswer::NotRunning | UpstreamAnswer::Crashed => AddressAnswer::No {
                reason: NotStarted::NotRunning,
            },
        })
    }

    /// The `Ruum-User` of a run (`contracts/apps/user-token.schema.json`): the actor is the app
    /// itself. It has no `api` and no `scopes`: the call comes through no binding, which tells
    /// it apart from the call of another app (`sub` names another app then).
    async fn user_token(&self, r: &RunRef) -> Result<super::runtime_api::wire::SignedUserToken> {
        let (Some(key), Some(issuer)) = (&self.s.app_user_tokens, &self.s.workload_tokens) else {
            return Err(Error::Internal("no user token key".into()));
        };
        let settings = self.s.apps.store().tenant_settings(r.tenant_id).await?;
        let slug = settings.map(|t| t.slug).unwrap_or_default();
        let now = crate::now().unix_timestamp();
        let subject = format!("app:{}", r.app_id.0);
        let token = key.sign(&serde_json::json!({
            "iss": issuer.issuer(),
            "aud": subject,
            "typ": "app_user",
            "env": "live",
            "sub": subject,
            "tenant": slug,
            "roles": [],
            "node_roles": {},
            "actor": "app",
            "iat": now,
            "exp": now + JOB_USER_TOKEN_SECONDS,
            "jti": Uuid::now_v7().to_string(),
        }))?;
        Ok(super::runtime_api::wire::SignedUserToken(token))
    }

    /// `POST /jobs/alive`: a request for the sandbox of a started run, so that it does not scale to
    /// zero while the app works on it, and at least [`ALIVE_LEASE`] for the run from now on (also
    /// when its lease ran out by a jump of the database clock). The run of an app that is in the
    /// trash or suspended now, or whose deployment was replaced, may finish, but it no longer keeps
    /// a sandbox awake (backlog T-471; the moment between the look and the wake stays, as for each
    /// request of the app gateway). Whether the run may go on: not
    /// when it is no longer open, and not in a space over its usage cap, whose sandboxes the cap
    /// stopped (the scheduler closes the request then and ends the run).
    pub async fn alive(&self, r: &RunRef) -> Result<bool> {
        if self.capped(r.tenant_id) {
            return Ok(false);
        }
        let (store, key) = (self.store()?, key_of_ref(r));
        let Some(open) = store.run(&key, r.run_id).await? else {
            return Ok(false);
        };
        if !store.renew(&key, r.run_id, ALIVE_LEASE).await? {
            return Ok(false);
        }
        let caller = live_caller(r.tenant_id, r.app_id, open.deployment);
        if let Some(dir) = &self.s.sandboxes
            && self.runtime.serving(&caller).await?.is_some()
        {
            dir.upstream(&Self::upstream_query(r, open.deployment))
                .await?;
        }
        Ok(true)
    }

    /// `POST /jobs/done`: ends the run and keeps its record, once.
    pub async fn done(&self, d: &RunDone) -> Result<DoneAnswer> {
        let store = self.store()?;
        let key = key_of_ref(&d.run);
        let Some(open) = store.run(&key, d.run.run_id).await? else {
            return Ok(DoneAnswer { recorded: false });
        };
        let mut record = of_run(&key.job, &open, "not_started");
        record.duration_ms = open.started.then_some(d.duration_ms);
        match d.end {
            RunEnd::Answered { status } => {
                record.status = Some(status);
                let ok = (200..300).contains(&status);
                record.outcome = if ok { "succeeded" } else { "failed" }.into();
            }
            RunEnd::TimedOut => record.outcome = "timed_out".into(),
            RunEnd::NoAnswer => record.outcome = "no_answer".into(),
            RunEnd::NotStarted { reason } => record.reason = Some(reason.as_str().into()),
        }
        let recorded = store.finish(&key, open.id, &record).await?;
        self.jobs()?.records.notify_one();
        Ok(DoneAnswer { recorded })
    }

    /// Writes records into the logs until the process ends: a task of its own (the server starts
    /// one per process), so slow logs never hold up a claim or the end of a run.
    pub async fn publish_forever(self) {
        loop {
            let me = self.clone();
            let round = in_a_task("the records of jobs", async move { me.publish().await });
            let more = match round.await {
                Some(Ok(n)) => n >= RECORDS as usize,
                Some(Err(e)) => {
                    warn_on("the records of jobs", Err(e));
                    false
                }
                None => false,
            };
            let Ok(jobs) = self.jobs() else { return };
            if !more {
                let _ = tokio::time::timeout(PUBLISH_EVERY, jobs.records.notified()).await;
            }
        }
    }

    /// Writes one batch of pending records into the logs of their apps, a few of each tenant and
    /// several at a time. How many it took.
    pub async fn publish(&self) -> Result<usize> {
        use futures::StreamExt;
        let jobs = self.jobs()?;
        let after = jobs.published.get();
        let taken = jobs.store.take_records(RECORDS_PER_TENANT, RECORDS, after);
        let (records, next) = taken.await?;
        jobs.published.advance(after, next);
        let n = records.len();
        futures::stream::iter(records)
            .for_each_concurrent(RECORD_WRITES, |p| async move {
                let write = tokio::time::timeout(RECORD_LIMIT, self.write(&p));
                let failed = match write.await {
                    Ok(Ok(())) => return,
                    Ok(Err(e)) => e.to_string(),
                    Err(_) => "it took too long".to_owned(),
                };
                tracing::warn!(
                    target: "ruum::jobs", tenant = %p.tenant, app = %p.app, job = %p.record.job,
                    error = failed, "the record of a job was not written; it is tried again"
                );
            })
            .await;
        Ok(n)
    }

    async fn write(&self, p: &PendingRecord) -> Result<()> {
        let source = SourceIdentity {
            tenant: p.tenant,
            app: p.app,
            deployment: p.record.deployment,
            environment: crate::runtime::Environment::Live,
        };
        self.s.telemetry.record_job(source, &p.record, p.at).await?;
        self.store()?.drop_record(p.tenant, p.id).await
    }
}

/// Runs one round of a loop in a task of its own, so that a panic ends the round and not the loop
/// (backlog T-473; like the typed nodes). `None`: it panicked. When the loop is dropped, so is the
/// round.
pub async fn in_a_task<T: Send + 'static>(
    what: &'static str,
    round: impl Future<Output = T> + Send + 'static,
) -> Option<T> {
    let mut task = tokio::task::JoinSet::new();
    task.spawn(round);
    match task.join_next().await? {
        Ok(done) => Some(done),
        Err(e) => {
            // The panic's own message is in the panic hook's output; this names the loop.
            tracing::error!(target: "ruum::jobs", panicked = e.is_panic(), "a round of {what} ended early");
            None
        }
    }
}

/// A read of a round within [`READ_LIMIT`].
async fn in_time<T>(read: impl Future<Output = Result<T>>) -> Result<T> {
    let late = |_| Error::Internal("the database took too long".into());
    tokio::time::timeout(READ_LIMIT, read).await.map_err(late)?
}

fn warn_on(what: &str, r: Result<()>) {
    if let Err(e) = r {
        tracing::warn!(target: "ruum::jobs", error = %e, "the scheduler could not handle {what}");
    }
}

fn warn_job(key: &JobKey, e: &Error, what: &str) {
    tracing::warn!(
        target: "ruum::jobs", tenant = %key.tenant, app = %key.app, job = %key.job, error = %e,
        "{what}"
    );
}

fn key_of_ref(r: &RunRef) -> JobKey {
    JobKey {
        tenant: r.tenant_id,
        app: r.app_id,
        job: r.job.clone(),
    }
}

/// The newest due time of a due job at `now`, and the one after it.
fn slots(due: &DueJob, now: OffsetDateTime) -> Option<(OffsetDateTime, OffsetDateTime)> {
    let cron = Cron::parse(&due.schedule).ok()?;
    let slot = cron.last_due(due.next_due, now).unwrap_or(due.next_due);
    Some((slot, cron.next_after(slot)?))
}

#[cfg(test)]
mod tests;
