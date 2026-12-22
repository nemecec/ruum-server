//! The job scheduler of apps (card R-5; `docs/DESIGN.md` section 9.11, decision 21): calls the
//! path of each due job in the app's live sandbox.
//!
//! The core decides what is due and holds the lease (`ruum_core::apps::jobs`, whose module docs
//! have the rules); this side only calls the app. Every replica of the runtime API runs a
//! [`Scheduler`]. Each round ([`POLL`]) it asks the core for due runs, at most as many as it has free
//! places for ([`Settings::runs`]), and each run goes on in a task of its own:
//!
//! 1. `start` at the core, again while the app wakes, for at most [`jobs::WAKE_LIMIT`]. The answer
//!    has the app's address and the run's `Ruum-User` (`actor: app`), signed by the core.
//! 2. `POST <path>` to the app, without a body, with the headers of an internal gateway call
//!    (`Ruum-User`, `Ruum-Request-Id`, which is the run's ID, and `traceparent`) and no other. As
//!    there, no redirect is followed, no proxy of the environment is used, and only a refused
//!    connection is tried again (nothing was sent), for at most [`jobs::CONNECT_LIMIT`].
//! 3. The run ends with the end of the app's answer, which is read and thrown away (at most
//!    [`MAX_ANSWER_BYTES`]), or at the job's timeout, when the connection is closed. An app that
//!    works on after its answer or after the timeout is not stopped.
//! 4. `done` at the core, which writes the record in the app's logs. When it does not get
//!    through, the run's lease runs out and the core records it as lost.
//!
//! A runtime API that stops in the middle of a run closes the request; that run counts as lost
//! and is not started again.
//!
//! The scheduler talks to the core with its own credential (`RUUM_RUNTIME_JOBS_TOKEN_FILE`), never
//! an app's token, and never sends it anywhere else. Without the setting there is no scheduler.
//!
//! All numbers are PROVISIONAL, not measured.

use crate::RuntimeApi;
use crate::core_api::{CORE_TIMEOUT, CoreError, CoreResult};
use crate::internal::{CONNECT_RETRY_FIRST, CONNECT_RETRY_MAX, WAKE_RETRY_FIRST, WAKE_RETRY_MAX};
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue};
use futures::StreamExt;
use ruum_core::apps::jobs::wire::{
    ALIVE, CLAIM, ClaimAnswer, ClaimQuery, DONE, DoneAnswer, JobRun, NotStarted, RunDone, RunEnd,
    RunRef, START, StartAnswer,
};
use ruum_core::apps::jobs::{self, MAX_CLAIM};
use ruum_core::apps::runtime_api::wire::PREFIX;
use ruum_core::runtime::SecretValue;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::Instant;

/// How often a replica asks for due runs.
pub const POLL: Duration = Duration::from_secs(5);
/// The runs of one replica at a time, of all tenants (the core bounds the runs of one tenant).
pub const RUNS: usize = 256;
/// How often a long run tells the core that the app's sandbox is in use.
pub const ALIVE_EVERY: Duration = Duration::from_secs(60);
/// The most bytes of an app's answer that are read; the run ends there.
pub const MAX_ANSWER_BYTES: usize = 10 * 1024 * 1024;
/// How long the claim of due runs may take. When it takes longer, the core's claims run out and
/// another round gets them.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(20);
/// How often `done` is sent before the scheduler gives up.
const DONE_TRIES: u32 = 4;

/// The core's routes of the scheduler.
#[async_trait]
pub trait JobCore: Send + Sync {
    async fn claim(&self, limit: u32) -> CoreResult<Vec<JobRun>>;
    async fn start(&self, r: &RunRef) -> CoreResult<StartAnswer>;
    async fn alive(&self, r: &RunRef) -> CoreResult<bool>;
    async fn done(&self, d: &RunDone) -> CoreResult<DoneAnswer>;
}

/// [`JobCore`] over the core's internal listener.
pub struct HttpJobCore {
    base: String,
    token: SecretValue,
    client: reqwest::Client,
}

impl HttpJobCore {
    /// `base`: the core's internal listener (`RUUM_RUNTIME_INTERNAL_URL`).
    pub fn new(base: &str, token: SecretValue) -> CoreResult<Self> {
        // As `HttpCore`: the credential and the users' tokens never go through a proxy.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| CoreError(e.to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token,
            client,
        })
    }

    async fn post<T: serde::de::DeserializeOwned, B: serde::Serialize + Sync>(
        &self,
        path: &str,
        timeout: Duration,
        body: &B,
    ) -> CoreResult<T> {
        let failed = |e: reqwest::Error| CoreError(format!("{path}: {}", e.without_url()));
        let r = self
            .client
            .post(format!("{}{PREFIX}{path}", self.base))
            .timeout(timeout)
            .bearer_auth(self.token.expose())
            .json(body)
            .send()
            .await
            .map_err(failed)?;
        if !r.status().is_success() {
            return Err(CoreError(format!("{path}: status {}", r.status())));
        }
        r.json().await.map_err(failed)
    }
}

#[async_trait]
impl JobCore for HttpJobCore {
    async fn claim(&self, limit: u32) -> CoreResult<Vec<JobRun>> {
        let q = ClaimQuery { limit };
        let a: ClaimAnswer = self.post(CLAIM, CLAIM_TIMEOUT, &q).await?;
        Ok(a.runs)
    }
    async fn start(&self, r: &RunRef) -> CoreResult<StartAnswer> {
        self.post(START, CORE_TIMEOUT * 2, r).await
    }
    async fn alive(&self, r: &RunRef) -> CoreResult<bool> {
        self.post(ALIVE, CORE_TIMEOUT * 2, r).await
    }
    async fn done(&self, d: &RunDone) -> CoreResult<DoneAnswer> {
        self.post(DONE, CORE_TIMEOUT, d).await
    }
}

/// The settings of a [`Scheduler`]; tests set them shorter.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub poll: Duration,
    pub runs: usize,
    pub wake_limit: Duration,
    pub connect_limit: Duration,
    pub alive_every: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            poll: POLL,
            runs: RUNS,
            wake_limit: jobs::WAKE_LIMIT,
            connect_limit: jobs::CONNECT_LIMIT,
            alive_every: ALIVE_EVERY,
        }
    }
}

/// The scheduler of one replica.
pub struct Scheduler {
    rt: Arc<RuntimeApi>,
    core: Arc<dyn JobCore>,
    settings: Settings,
    http: reqwest::Client,
    free: Arc<Semaphore>,
}

impl Scheduler {
    pub fn new(rt: Arc<RuntimeApi>, core: Arc<dyn JobCore>, settings: Settings) -> Arc<Self> {
        // The rules of `internal::upstream_client`, but no read timeout (a job may work long
        // before it answers: its own timeout bounds it) and no kept connections (a request is
        // never sent on one that the app may just close).
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(0)
            .build()
            .expect("the scheduler's HTTP client builds");
        Arc::new(Self {
            rt,
            core,
            settings,
            http,
            free: Arc::new(Semaphore::new(settings.runs)),
        })
    }

    /// Asks for due runs until the process ends.
    pub async fn run(self: Arc<Self>) {
        loop {
            if let Err(e) = self.round().await {
                tracing::warn!(target: "ruum::jobs", error = %e, "no due jobs from the core");
            }
            tokio::time::sleep(self.settings.poll).await;
        }
    }

    /// One round: claims due runs and starts a task for each. The tasks (for tests).
    pub async fn round(self: &Arc<Self>) -> CoreResult<Vec<tokio::task::JoinHandle<()>>> {
        let free = u32::try_from(self.free.available_permits()).unwrap_or(MAX_CLAIM);
        if free == 0 {
            tracing::warn!(target: "ruum::jobs", "the scheduler has no free place for a run");
        }
        // Also without a free place: the round does the upkeep of the queue at the core.
        let runs = self.core.claim(free.min(MAX_CLAIM)).await?;
        let mut tasks = Vec::with_capacity(runs.len());
        for run in runs {
            // Only this loop takes places, so there is one for each run it asked for. A core that
            // gives more loses them: their claims run out.
            let Ok(place) = self.free.clone().try_acquire_owned() else {
                break;
            };
            let me = self.clone();
            tasks.push(tokio::spawn(async move {
                let _place = place;
                me.run_one(run).await;
            }));
        }
        Ok(tasks)
    }

    async fn run_one(&self, run: JobRun) {
        let (end, took) = match self.start(&run.run).await {
            Ok((url, headers)) => {
                let started = Instant::now();
                let call = self.call(&run, &url, headers);
                (self.keep_alive(&run.run, call).await, started.elapsed())
            }
            Err(reason) => (RunEnd::NotStarted { reason }, Duration::ZERO),
        };
        let done = RunDone {
            run: run.run,
            end,
            duration_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
        };
        let mut pause = Duration::from_millis(500);
        for _ in 0..DONE_TRIES {
            match self.core.done(&done).await {
                Ok(a) => {
                    if !a.recorded {
                        tracing::warn!(
                            target: "ruum::jobs", tenant = %done.run.tenant_id,
                            app = %done.run.app_id, run = %done.run.run_id,
                            "the core had ended the run before"
                        );
                    }
                    return;
                }
                Err(e) => tracing::warn!(
                    target: "ruum::jobs", tenant = %done.run.tenant_id, app = %done.run.app_id,
                    run = %done.run.run_id, error = %e, "the end of a job did not reach the core"
                ),
            }
            tokio::time::sleep(pause).await;
            pause *= 2;
        }
    }

    /// Asks the core to start the run until the app is there: the URL to call and the headers.
    async fn start(&self, run: &RunRef) -> Result<(String, HeaderMap), NotStarted> {
        let end = Instant::now() + self.settings.wake_limit;
        let mut pause = WAKE_RETRY_FIRST;
        loop {
            let reason = match self.core.start(run).await {
                Ok(StartAnswer::Ready {
                    upstream_url,
                    user_token,
                }) => {
                    let url = self.rt.upstreams.get(run.app_id).or(upstream_url);
                    let url = url.ok_or(NotStarted::NotRunning)?;
                    let headers = headers(user_token.expose(), run).ok_or(NotStarted::Error)?;
                    return Ok((url, headers));
                }
                Ok(StartAnswer::Wait { reason }) => reason,
                Ok(StartAnswer::No { reason }) => return Err(reason),
                // Asked again: when the core had started the run before its answer got lost, it
                // says `not_claimed` now, and the app is not called.
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::jobs", tenant = %run.tenant_id, app = %run.app_id,
                        run = %run.run_id, error = %e, "the core could not start a job"
                    );
                    NotStarted::Error
                }
            };
            if Instant::now() + pause >= end {
                return Err(reason);
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(WAKE_RETRY_MAX);
        }
    }

    /// Calls the app and reads its answer to the end.
    async fn call(&self, run: &JobRun, base: &str, headers: HeaderMap) -> RunEnd {
        let url = format!("{}{}", base.trim_end_matches('/'), run.path);
        // The core clamps it too; the run's lease counts on it.
        let timeout = Duration::from_secs(run.timeout_seconds).min(jobs::MAX_TIMEOUT);
        let connect_end = Instant::now() + self.settings.connect_limit;
        let mut pause = CONNECT_RETRY_FIRST;
        loop {
            let request = self.http.post(&url).headers(headers.clone());
            let answer = async {
                let r = request.send().await?;
                let status = r.status().as_u16();
                let mut body = r.bytes_stream();
                let mut read = 0usize;
                while let Some(chunk) = body.next().await {
                    read += chunk?.len();
                    if read > MAX_ANSWER_BYTES {
                        break;
                    }
                }
                Ok::<u16, reqwest::Error>(status)
            };
            match tokio::time::timeout(timeout, answer).await {
                Err(_) => return RunEnd::TimedOut,
                Ok(Ok(status)) => return RunEnd::Answered { status },
                // The app runs but does not listen yet: nothing was sent.
                Ok(Err(e)) if e.is_connect() && Instant::now() + pause < connect_end => {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(CONNECT_RETRY_MAX);
                }
                Ok(Err(e)) => {
                    tracing::info!(
                        target: "ruum::jobs", tenant = %run.run.tenant_id, app = %run.run.app_id,
                        run = %run.run.run_id, error = %e.without_url(), "a job got no answer"
                    );
                    return RunEnd::NoAnswer;
                }
            }
        }
    }

    /// Drives `call`, and tells the core every [`Settings::alive_every`] that the sandbox is in use.
    async fn keep_alive(&self, run: &RunRef, call: impl Future<Output = RunEnd>) -> RunEnd {
        let beat = async {
            loop {
                tokio::time::sleep(self.settings.alive_every).await;
                if let Err(e) = self.core.alive(run).await {
                    tracing::warn!(
                        target: "ruum::jobs", run = %run.run_id, error = %e,
                        "the sandbox of a job was not kept awake"
                    );
                }
            }
        };
        tokio::select! {
            end = call => end,
            () = beat => unreachable!("the beat has no end"),
        }
    }
}

/// The headers of a run's request. `None` when the token is no header value.
fn headers(user_token: &str, run: &RunRef) -> Option<HeaderMap> {
    let mut user = HeaderValue::from_str(user_token).ok()?;
    user.set_sensitive(true);
    let mut h = HeaderMap::new();
    h.insert("ruum-user", user);
    // Said out loud: some servers refuse a `POST` without a length.
    h.insert("content-length", HeaderValue::from_static("0"));
    let id = HeaderValue::from_str(&run.run_id.to_string()).ok()?;
    h.insert("ruum-request-id", id);
    let trace = crate::internal::next_traceparent(&HeaderMap::new());
    h.insert("traceparent", HeaderValue::from_str(&trace).ok()?);
    Some(h)
}
