//! The scheduled jobs of apps (card R-5; `docs/DESIGN.md` section 9.11, decision 21; `jobs` in
//! `contracts/manifests/app.schema.json`): the core side of the scheduler in `ruum-runtime-api`.
//!
//! The runtime API holds no database credential and no signing key, so the core decides what is
//! due and signs the token; the runtime API calls the app. Three steps, each a route of the
//! core's internal listener under `/internal/runtime/v1/jobs` ([`wire`]):
//!
//! 1. `claim`: every replica of the runtime API asks every few seconds. The core finds the due
//!    times of all live deployments with `jobs` and claims them in the shared rows
//!    ([`store::JobStore`]), so one due time goes to one replica.
//! 2. `start`: for a claimed run, the core checks again that the deployment is the live one and
//!    that the app is not in the trash or suspended, finds its sandbox (a sleeping app is woken, as
//!    for a call through the internal gateway), signs the `Ruum-User` (`actor: app`, `sub` the
//!    app itself) and marks the run as started, once.
//! 3. `done`: the result. The core ends the run and writes one record into the app's logs.
//!
//! `alive` keeps the sandbox of a long run awake.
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
//!   or a trashed app stops at once: each claim and each start reads the live deployment.
//! - **One run at a time per job**, across deployments: a due time while a run goes on is
//!   skipped, and so is one while the app is suspended.
//! - **A due time starts at most one run.** A claim whose replica stopped before the start may be
//!   claimed again; a started run never is, whatever happened to it.
//! - **Missed due times are recorded, not piled up**: a due time older than [`START_WINDOW`]
//!   does not start; the newest one is recorded.
//! - **The timeout** is the job's `timeout_seconds` (default [`DEFAULT_TIMEOUT`]). The runtime API
//!   closes the request then; a run has no retry (the manifest has no retry policy).
//!
//! Every run, skip and miss is one record in the app's logs (`ruum.job`, `ruum.run`,
//! `ruum.outcome`, and `ruum.status` with the app's answer), written by the platform.
//!
//! All numbers here are PROVISIONAL, not measured.

pub mod cron;
pub mod store;

use super::manifest::job_problem;
use super::runtime_api::RuntimeApiService;
use super::runtime_api::wire::Caller;
use super::store::LiveJobs;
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
use std::sync::Arc;
use std::time::Duration;
use store::{Claimed, JobKey, JobState, JobStore, NewRun, OpenRun};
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
/// The life of the `Ruum-User` of a run.
pub const JOB_USER_TOKEN_SECONDS: i64 = 60;
/// The most runs one `claim` gives.
pub const MAX_CLAIM: u32 = 64;
/// The shortest credential of the scheduler.
pub const MIN_TOKEN_BYTES: usize = 32;
/// The apps read at a time.
const PAGE: u32 = 200;

// The run's lease outlives the longest run, and a claim outlives the wake.
const _: () = assert!(CLAIM_LEASE.as_secs() > WAKE_LIMIT.as_secs() + 30);
const _: () = assert!(CONNECT_LIMIT.as_secs() < JOB_USER_TOKEN_SECONDS as u64);

/// The types of the routes `claim`, `start`, `alive` and `done`.
pub mod wire {
    use super::*;
    use crate::apps::runtime_api::wire::SignedUserToken;
    use serde::{Deserialize, Serialize};

    /// The routes, under `runtime_api::wire::PREFIX`.
    pub const CLAIM: &str = "/jobs/claim";
    pub const START: &str = "/jobs/start";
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
    }

    /// The answer of `POST /jobs/start` (a [`RunRef`]).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum StartAnswer {
        /// Call the app now: the run counts as started.
        Ready {
            /// `None`: the core has no sandboxes (the runtime API uses a test upstream).
            #[serde(default, skip_serializing_if = "Option::is_none")]
            upstream_url: Option<String>,
            user_token: SignedUserToken,
        },
        /// The app wakes, or the workspace has its most sandboxes: ask again.
        Wait { reason: NotStarted },
        /// Do not call the app. The runtime API still sends `done`.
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
}

impl AppJobs {
    /// `None` when `token` is shorter than [`MIN_TOKEN_BYTES`].
    pub fn new(store: Arc<dyn JobStore>, token: SecretValue) -> Option<Self> {
        (token.expose().len() >= MIN_TOKEN_BYTES).then_some(Self { store, token })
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

/// What a record in the app's logs says about a due time.
#[derive(Clone, Debug)]
pub struct JobRecord {
    pub job: String,
    pub run: Option<Uuid>,
    pub slot: OffsetDateTime,
    /// `succeeded`, `failed`, `timed_out`, `no_answer`, `not_started`, `lost`, `skipped` or
    /// `missed`.
    pub outcome: &'static str,
    pub reason: Option<&'static str>,
    pub status: Option<u16>,
    pub duration_ms: Option<u64>,
}

impl JobRecord {
    fn new(job: &str, slot: OffsetDateTime, outcome: &'static str) -> Self {
        Self {
            job: job.to_owned(),
            run: None,
            slot,
            outcome,
            reason: None,
            status: None,
            duration_ms: None,
        }
    }

    fn because(mut self, reason: &'static str) -> Self {
        self.reason = Some(reason);
        self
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

/// A due time that may start.
struct Due {
    app: LiveJobs,
    job: Job,
    slot: OffsetDateTime,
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
        match &self.s.app_jobs {
            Some(j) => Ok(&j.store),
            None => Err(Error::Internal("scheduled jobs are off".into())),
        }
    }

    /// `POST /jobs/claim`: claims at most `limit` due times at `now`. An app whose rows fail is
    /// logged and left for the next round, so it never stops the others.
    pub async fn claim(&self, limit: u32, now: OffsetDateTime) -> Result<Vec<JobRun>> {
        self.store()?;
        let limit = limit.min(MAX_CLAIM) as usize;
        let mut due: Vec<Due> = Vec::new();
        let mut after = None;
        loop {
            let page = self.s.apps.store().live_job_apps(after, PAGE).await?;
            let Some(last) = page.last() else { break };
            after = Some((last.tenant_id, last.app_id));
            let full = page.len() == PAGE as usize;
            for app in page {
                let (tenant, id) = (app.tenant_id, app.app_id);
                match self.due_of(app, now).await {
                    Ok(mut d) => due.append(&mut d),
                    Err(e) => tracing::warn!(
                        target: "ruum::jobs", tenant = %tenant, app = %id, error = %e,
                        "the due jobs of an app could not be read"
                    ),
                }
            }
            if !full {
                break;
            }
        }
        // Fair between tenants: every tenant's oldest due time first, then its second one.
        due.sort_by_key(|d| (d.app.tenant_id, d.slot));
        let mut rank = 0usize;
        let mut tenant = None;
        let mut ranked: Vec<(usize, Due)> = due
            .into_iter()
            .map(|d| {
                rank = if tenant == Some(d.app.tenant_id) {
                    rank + 1
                } else {
                    0
                };
                tenant = Some(d.app.tenant_id);
                (rank, d)
            })
            .collect();
        ranked.sort_by_key(|(rank, d)| (*rank, d.slot));
        let mut runs = Vec::new();
        for (_, d) in ranked {
            if runs.len() >= limit {
                break;
            }
            let (tenant, app) = (d.app.tenant_id, d.app.app_id);
            match self.claim_one(d).await {
                Ok(Some(run)) => runs.push(run),
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    target: "ruum::jobs", tenant = %tenant, app = %app, error = %e,
                    "a due job could not be claimed"
                ),
            }
        }
        Ok(runs)
    }

    /// The due times of an app that may start now. Ends runs that ran out and records the due
    /// times that are missed.
    async fn due_of(&self, app: LiveJobs, now: OffsetDateTime) -> Result<Vec<Due>> {
        let jobs = jobs_of(&app.jobs);
        let store = self.store()?;
        let states = store.states(app.tenant_id, app.app_id).await?;
        for s in &states {
            // A claim that ran out before its start is claimed again, unless its due time is
            // too old, a newer one is due or the job is gone.
            let superseded = |r: &OpenRun| {
                now - r.slot > START_WINDOW
                    || jobs
                        .iter()
                        .find(|j| j.name == s.job)
                        .is_none_or(|j| j.cron.last_due(r.slot, now).is_some())
            };
            if let Some(r) = s.run.filter(|r| r.expired && (r.started || superseded(r))) {
                self.expire(&app, &s.job, &r).await?;
            }
        }
        if states.iter().any(|s| !jobs.iter().any(|j| j.name == s.job)) {
            let keep: Vec<String> = jobs.iter().map(|j| j.name.clone()).collect();
            store.forget(app.tenant_id, app.app_id, &keep).await?;
        }
        let mut due = Vec::new();
        for job in jobs {
            let state = states.iter().find(|s| s.job == job.name);
            let Some(slot) = due_slot(&app, &job, state, now) else {
                continue;
            };
            if now - slot > START_WINDOW {
                let key = key_of(&app, &job.name);
                if store.pass(&key, &job.schedule, slot).await? {
                    let r = JobRecord::new(&job.name, slot, "missed");
                    self.record(&app, app.deployment_id, r).await;
                }
                continue;
            }
            due.push(Due {
                app: app.clone(),
                job,
                slot,
            });
        }
        Ok(due)
    }

    /// Ends a run whose lease ran out and records it, once.
    async fn expire(&self, app: &LiveJobs, job: &str, run: &OpenRun) -> Result<()> {
        if let Some(r) = self.store()?.expire(&key_of(app, job), run.id).await? {
            let mut record = JobRecord::new(job, r.slot, if r.started { "lost" } else { "missed" });
            record.run = Some(r.id);
            self.record(app, r.deployment, record).await;
        }
        Ok(())
    }

    /// Claims one due time. `None`: handled elsewhere, skipped, or left for later.
    async fn claim_one(&self, d: Due) -> Result<Option<JobRun>> {
        let store = self.store()?;
        let key = key_of(&d.app, &d.job.name);
        let caller = live_caller(key.tenant, key.app, d.app.deployment_id);
        if self.runtime.serving(&caller).await?.is_none() {
            // Replaced or in the trash: its schedule stopped, nothing to say. Suspended: the due
            // time is skipped.
            if self.suspended(&d.app).await? && store.pass(&key, &d.job.schedule, d.slot).await? {
                let r = JobRecord::new(&d.job.name, d.slot, "skipped").because("app_suspended");
                self.record(&d.app, d.app.deployment_id, r).await;
            }
            return Ok(None);
        }
        let run = Uuid::now_v7();
        let claim = NewRun {
            key,
            schedule: d.job.schedule.clone(),
            slot: d.slot,
            run,
            deployment: d.app.deployment_id,
            lease: CLAIM_LEASE,
            tenant_runs: TENANT_RUNS,
        };
        match store.claim(&claim).await? {
            Claimed::Yes => Ok(Some(JobRun {
                run: RunRef {
                    tenant_id: d.app.tenant_id,
                    app_id: d.app.app_id,
                    job: d.job.name,
                    run_id: run,
                },
                path: d.job.path,
                timeout_seconds: d.job.timeout.as_secs(),
            })),
            Claimed::Skipped => {
                let r = JobRecord::new(&d.job.name, d.slot, "skipped").because("still_running");
                self.record(&d.app, d.app.deployment_id, r).await;
                Ok(None)
            }
            Claimed::Handled | Claimed::TenantBusy => Ok(None),
        }
    }

    /// Whether the app that does not serve is suspended: its deployment is still the live one
    /// and it is not in the trash.
    async fn suspended(&self, app: &LiveJobs) -> Result<bool> {
        let row = self
            .s
            .apps
            .store()
            .get_app(app.tenant_id, app.app_id)
            .await?;
        if row.is_none_or(|r| r.live_deployment_id != Some(app.deployment_id)) {
            return Ok(false);
        }
        let ctx = super::bindings::app_ctx(app.tenant_id, app.app_id);
        match self.s.nodes.is_trashed(&ctx, app.app_id).await {
            Ok(trashed) => Ok(!trashed),
            Err(Error::Api(a)) if a.code == crate::error::ErrorCode::NotFound => Ok(false),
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
        let upstream_url = match &self.s.sandboxes {
            None => None,
            Some(dir) => match dir
                .upstream(&Self::upstream_query(r, open.deployment))
                .await?
            {
                UpstreamAnswer::Ready { url } => Some(url),
                UpstreamAnswer::Starting => {
                    return Ok(StartAnswer::Wait {
                        reason: NotStarted::Starting,
                    });
                }
                UpstreamAnswer::OverLimit => {
                    return Ok(StartAnswer::Wait {
                        reason: NotStarted::OverLimit,
                    });
                }
                UpstreamAnswer::NotRunning | UpstreamAnswer::Crashed => {
                    return no(NotStarted::NotRunning);
                }
            },
        };
        let user_token = self.user_token(r).await?;
        // The last step: after it the run counts as started, also when the answer gets lost.
        let lease = CONNECT_LIMIT + timeout + LEASE_MARGIN;
        if !store.mark_started(&key, r.run_id, lease).await? {
            return no(NotStarted::NotClaimed);
        }
        Ok(StartAnswer::Ready {
            upstream_url,
            user_token,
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
    /// zero while the app works on it. Whether the run is still open.
    pub async fn alive(&self, r: &RunRef) -> Result<bool> {
        let open = self.store()?.run(&key_of_ref(r), r.run_id).await?;
        let Some(open) = open.filter(|o| o.started && !o.expired) else {
            return Ok(false);
        };
        if let Some(dir) = &self.s.sandboxes {
            dir.upstream(&Self::upstream_query(r, open.deployment))
                .await?;
        }
        Ok(true)
    }

    /// `POST /jobs/done`: ends the run and records it, once.
    pub async fn done(&self, d: &RunDone) -> Result<DoneAnswer> {
        let Some(open) = self
            .store()?
            .finish(&key_of_ref(&d.run), d.run.run_id)
            .await?
        else {
            return Ok(DoneAnswer { recorded: false });
        };
        let mut record = JobRecord::new(&d.run.job, open.slot, "not_started");
        record.run = Some(open.id);
        record.duration_ms = open.started.then_some(d.duration_ms);
        match d.end {
            RunEnd::Answered { status } => {
                record.status = Some(status);
                record.outcome = if (200..300).contains(&status) {
                    "succeeded"
                } else {
                    "failed"
                };
            }
            RunEnd::TimedOut => record.outcome = "timed_out",
            RunEnd::NoAnswer => record.outcome = "no_answer",
            RunEnd::NotStarted { reason } => record.reason = Some(reason.as_str()),
        }
        self.write(d.run.tenant_id, d.run.app_id, open.deployment, record)
            .await;
        Ok(DoneAnswer { recorded: true })
    }

    async fn record(&self, app: &LiveJobs, deployment: Uuid, r: JobRecord) {
        self.write(app.tenant_id, app.app_id, deployment, r).await;
    }

    /// Writes a record into the app's logs. A failure is logged only: the run is over (or never
    /// was), and its row must not stay open for a log line.
    async fn write(&self, tenant: TenantId, app: NodeId, deployment: Uuid, r: JobRecord) {
        tracing::info!(
            target: "ruum::jobs", tenant = %tenant, app = %app, job = %r.job, run = ?r.run,
            outcome = r.outcome, reason = r.reason, status = r.status, "a job's due time ended"
        );
        let source = SourceIdentity {
            tenant,
            app,
            deployment,
            environment: crate::runtime::Environment::Live,
        };
        if let Err(e) = self.s.telemetry.record_job(source, &r).await {
            tracing::error!(
                target: "ruum::jobs", tenant = %tenant, app = %app, job = %r.job, error = %e,
                "the record of a job was not written"
            );
        }
    }
}

fn key_of(app: &LiveJobs, job: &str) -> JobKey {
    JobKey {
        tenant: app.tenant_id,
        app: app.app_id,
        job: job.to_owned(),
    }
}

fn key_of_ref(r: &RunRef) -> JobKey {
    JobKey {
        tenant: r.tenant_id,
        app: r.app_id,
        job: r.job.clone(),
    }
}

/// The due time of `job` that is not handled yet, if any.
fn due_slot(
    app: &LiveJobs,
    job: &Job,
    state: Option<&JobState>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    // A new schedule counts from the release that brought it; an unchanged one goes on over
    // releases, so a release at the due time does not lose the run.
    let after = match state {
        Some(s) if s.schedule == job.schedule => s.last_slot,
        Some(s) => s.last_slot.max(app.live_since),
        None => app.live_since,
    };
    let newer = job.cron.last_due(after, now);
    // A claim that ran out before its run started: the same due time again.
    let again = state
        .and_then(|s| s.run)
        .filter(|r| r.expired && !r.started && now - r.slot <= START_WINDOW)
        .map(|r| r.slot);
    newer.or(again)
}

#[cfg(test)]
mod tests;
