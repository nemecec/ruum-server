//! The start check after a publish (card W-3f1; `docs/STEP3.md`, "Automatic rollback as built";
//! `docs/design-proposals/2026-12-22-automatic-rollback.md` 4.2): Ruum tries whether the new live
//! version starts, and records what it found on the watch of the publish. Off by default
//! (`RUUM_APP_START_CHECK`, [`crate::apps::AppService::set_start_checks`]).
//!
//! **It decides nothing.** The record (`check_starts`, `check_failures`, `check_result`, `check_at`)
//! is read only here, to know whether another start is due. No rollback, no suggestion, no crash
//! count and no answer to a person depends on it.
//!
//! - A static app, and an app without bindings (its publish started this image already, before the
//!   switch), count as `ok` without a start.
//! - A live instance that runs and stays healthy is `ok` without a start. While one starts or is not
//!   healthy yet, the check waits for the next tick.
//! - Else the check starts the live instance itself and keeps it from visitors until it is healthy
//!   ([`crate::apps::sandboxes::check`]). It takes a sandbox place of the workspace, as a visitor's
//!   request does, and never a build slot, so it is in no person's way who publishes.
//! - `failed` is only what the app did: it ended by itself or does not pass its health check, in a
//!   space where its databases answer. Everything else is `unknown`.
//!
//! One step is one start at most. It runs in a task of its own that holds the claim of the watch
//! under its own token ([`AppStore::hand_over_rollback_watch`](super::store::AppStore::hand_over_rollback_watch))
//! for a short time and renews it, so the tick does not wait for it and no other tick looks at the
//! watch meanwhile. A start is counted before it begins: when the server dies, the hold runs out and
//! the start stays counted. A server that stops ends the step, gives the watch back and records no
//! result.

use super::super::bindings::has_bindings;
use super::super::deployments::node22::health_timeout;
use super::super::deployments::runs::Working;
use super::super::sandboxes::check::{Hold, LiveNow, Tried};
use super::super::sandboxes::is_sandbox;
use super::super::store::StartCheckResult;
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// No check before this time after the publish: its binding rows are written after the release
/// commits.
const AFTER_PUBLISH: time::Duration = time::Duration::seconds(5);
/// The time between the end of a check and the next one.
const EVERY: time::Duration = time::Duration::seconds(30);
/// The most starts of one watch.
const MAX_STARTS: i32 = 6;
/// After so many failures in a row nothing more is tried.
const MAX_FAILURES: i32 = 2;
/// How long an app must stay healthy.
const SETTLED: Duration = Duration::from_secs(10);
/// What a start may take in addition to the health timeout of the app (its image, a free node).
const START_ALLOWANCE: Duration = Duration::from_secs(60);
/// The longest one step may take in addition to its start: the reads before it, the time the app
/// must stay healthy, and the stop after it.
const STEP_ALLOWANCE: Duration = Duration::from_secs(60);
/// How long the watch is held without a renewal, and how often the hold is renewed.
const HOLD: time::Duration = time::Duration::minutes(2);
const RENEW_EVERY: Duration = Duration::from_secs(30);
/// How long the databases of a failed app get to answer.
const DATABASE_ANSWER: Duration = Duration::from_secs(10);
/// The most checks that run at the same time in one server process. A check over it waits for a later
/// tick.
const AT_ONCE: usize = 16;

/// The times of a check, shorter in tests.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Times {
    pub(crate) after_publish: time::Duration,
    pub(crate) every: time::Duration,
    pub(crate) settled: Duration,
    pub(crate) start_allowance: Duration,
    pub(crate) hold: time::Duration,
    pub(crate) renew_every: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            after_publish: AFTER_PUBLISH,
            every: EVERY,
            settled: SETTLED,
            start_allowance: START_ALLOWANCE,
            hold: HOLD,
            renew_every: RENEW_EVERY,
        }
    }
}

/// The start checks of one server process.
pub(crate) struct StartChecks {
    on: AtomicBool,
    running: Arc<Semaphore>,
    times: Mutex<Times>,
}

impl Default for StartChecks {
    fn default() -> Self {
        Self {
            on: AtomicBool::new(false),
            running: Arc::new(Semaphore::new(AT_ONCE)),
            times: Mutex::default(),
        }
    }
}

impl StartChecks {
    pub(crate) fn set(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    pub(crate) fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    fn times(&self) -> Times {
        *self.times.lock().expect("start check times")
    }

    #[cfg(test)]
    pub(crate) fn set_times(&self, times: Times) {
        *self.times.lock().unwrap() = times;
    }
}

/// How a step ended.
enum Step {
    /// One result to record, with a fixed code for the log.
    Result(StartCheckResult, &'static str),
    /// Nothing to say: the next tick looks again, or the watch is not this check's any more.
    Nothing(&'static str),
}

fn unknown(code: &'static str) -> Step {
    Step::Result(StartCheckResult::Unknown, code)
}

/// Whether a check of `watch` is due at `now`.
pub(super) fn due(watch: &RollbackWatch, now: OffsetDateTime, times: &Times) -> bool {
    watch.check_result.as_deref() != Some(StartCheckResult::Ok.as_str())
        && watch.check_failures < MAX_FAILURES
        && watch.check_starts < MAX_STARTS
        && now >= watch.published_at + times.after_publish
        && now < watch.watch_until
        && watch.check_at.is_none_or(|at| now >= at + times.every)
}

/// Begins a step for the claimed `watch` when one is due. True: the claim of the watch went to the
/// step, which ends it. False: the claim is the caller's still, or nobody's.
pub(super) async fn begin(services: &Services, watch: &RollbackWatch, now: OffsetDateTime) -> bool {
    let checks = &services.apps.start_checks;
    let times = checks.times();
    let Some(claim) = watch.claim_token else {
        return false;
    };
    if !checks.on() || !due(watch, now, &times) {
        return false;
    }
    let store = services.apps.store();
    let (tenant, deployment) = (watch.tenant_id, watch.deployment_id);
    let row = match store
        .get_deployment(tenant, watch.app_node_id, deployment)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return false,
        Err(e) => {
            not_written(watch, &e);
            return false;
        }
    };
    let manifest = row.manifest.as_ref();
    if !is_sandbox(manifest) || !manifest.is_some_and(has_bindings) {
        let ok = StartCheckResult::Ok;
        return match store
            .end_start_check(tenant, deployment, claim, ok, now)
            .await
        {
            Ok(done) => done,
            Err(e) => {
                not_written(watch, &e);
                false
            }
        };
    }
    if !services.sandboxes.as_ref().is_some_and(|d| d.starts()) {
        return false;
    }
    let Ok(permit) = checks.running.clone().try_acquire_owned() else {
        return false;
    };
    // A server that stops begins no check.
    let (Some(round), Some(work)) = (
        services.apps.background.begin_round(),
        services.apps.background.begin_round(),
    ) else {
        return false;
    };
    let token = Uuid::now_v7();
    match store
        .hand_over_rollback_watch(
            tenant,
            deployment,
            Some(claim),
            Some(token),
            crate::now() + times.hold,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => return false,
        Err(e) => {
            not_written(watch, &e);
            return false;
        }
    }
    let check = Check {
        services: services.clone(),
        watch: RollbackWatch {
            claim_token: Some(token),
            ..watch.clone()
        },
        row,
        token,
        times,
    };
    tokio::spawn(check.run(work, round, permit));
    true
}

fn not_written(watch: &RollbackWatch, e: &Error) {
    // The claim runs out, and a later tick looks again.
    tracing::warn!(
        target: "ruum::apps",
        tenant = %watch.tenant_id,
        deployment = %watch.deployment_id,
        error = %e,
        "the record of a start check cannot be read or written"
    );
}

/// One step: at most one start of the live version of a watch.
struct Check {
    services: Services,
    /// The watch under the token of this step.
    watch: RollbackWatch,
    row: DeploymentRow,
    token: Uuid,
    times: Times,
}

impl Check {
    /// Runs the step to its end and records it. `work` goes to the start, which counts as work of
    /// this server until it gave its slot back.
    async fn run(self, work: Working, _round: Working, _permit: OwnedSemaphorePermit) {
        use futures::FutureExt;
        let wait = self.start_wait();
        let rounds = self.services.apps.rounds();
        let limit = wait + self.times.settled * 2 + STEP_ALLOWANCE;
        let step = {
            // Dropped at the end of this block, in every case: what it started is stopped then.
            let step = std::panic::AssertUnwindSafe(self.step(work, wait)).catch_unwind();
            tokio::select! {
                biased;
                () = rounds.stopped() => Step::Nothing("server_stops"),
                () = self.hold() => Step::Nothing("watch_lost"),
                r = tokio::time::timeout(limit, step) => match r {
                    Ok(Ok(step)) => step,
                    Ok(Err(_)) => unknown("panicked"),
                    Err(_) => unknown("took_too_long"),
                },
            }
        };
        let (tenant, deployment) = (self.watch.tenant_id, self.watch.deployment_id);
        let (result, code) = match &step {
            Step::Result(result, code) => (result.as_str(), *code),
            Step::Nothing(code) => ("none", *code),
        };
        tracing::info!(
            target: "ruum::apps",
            %tenant,
            app = %self.watch.app_node_id,
            %deployment,
            result,
            code,
            "a start check of a new live version ended"
        );
        match step {
            Step::Nothing(_) => touch(&self.services, &self.watch, crate::now()).await,
            Step::Result(result, _) => {
                if let Err(e) = self
                    .services
                    .apps
                    .store()
                    .end_start_check(tenant, deployment, self.token, result, crate::now())
                    .await
                {
                    not_written(&self.watch, &e);
                }
            }
        }
    }

    /// The longest wait for the verdict on one start.
    fn start_wait(&self) -> Duration {
        let health = self
            .row
            .manifest
            .as_ref()
            .map(health_timeout)
            .unwrap_or_default();
        health + self.times.start_allowance + self.times.settled
    }

    /// Renews the hold of the watch; it answers only when the watch is not this step's any more.
    async fn hold(&self) {
        let store = self.services.apps.store();
        let hold_for = Duration::try_from(self.times.hold).unwrap_or_default();
        let mut held_until = tokio::time::Instant::now() + hold_for;
        loop {
            tokio::time::sleep(self.times.renew_every).await;
            let at = tokio::time::Instant::now();
            let renewed = store.hand_over_rollback_watch(
                self.watch.tenant_id,
                self.watch.deployment_id,
                Some(self.token),
                Some(self.token),
                crate::now() + self.times.hold,
            );
            match tokio::time::timeout(self.times.renew_every, renewed).await {
                Ok(Ok(true)) => held_until = at + hold_for,
                Ok(Ok(false)) => return,
                Ok(Err(_)) | Err(_) => {
                    if tokio::time::Instant::now() + self.times.renew_every >= held_until {
                        return;
                    }
                }
            }
        }
    }

    async fn step(&self, work: Working, wait: Duration) -> Step {
        let Some(dir) = self.services.sandboxes.as_ref() else {
            return Step::Nothing("no_runtime");
        };
        let (tenant, app) = (self.watch.tenant_id, self.watch.app_node_id);
        let apps = &self.services.apps;
        let store = apps.store();
        // As the tick before this step left it: it counted the crash that it saw.
        let counted = match store
            .get_rollback_watch(tenant, self.watch.deployment_id)
            .await
        {
            Ok(Some(w)) => w.last_crashed_instance,
            Ok(None) => return Step::Nothing("watch_lost"),
            Err(_) => return unknown("store"),
        };
        let q = UpstreamQuery {
            tenant_id: tenant,
            app_id: app,
            deployment_id: self.watch.deployment_id,
            environment: AppEnv::Live,
        };
        let free = match dir.live_now(&q, counted).await {
            Ok(LiveNow::Healthy(id)) => {
                let until = tokio::time::Instant::now() + self.times.settled;
                while tokio::time::Instant::now() < until {
                    tokio::time::sleep(self.times.settled / 10).await;
                    if !dir.still_healthy(&q, id).await {
                        return Step::Nothing("not_steady");
                    }
                }
                return Step::Result(StartCheckResult::Ok, "runs");
            }
            Ok(LiveNow::Busy) => return Step::Nothing("busy"),
            Ok(LiveNow::OverLimit) => return unknown("over_cap"),
            Ok(LiveNow::Free(free)) => free,
            Err(_) => return unknown("unreadable"),
        };
        // Without its bindings the app fails for a reason that is not its own.
        let empty = Value::Null;
        let manifest = self.row.manifest.as_ref().unwrap_or(&empty);
        match apps.live_bindings_complete(tenant, app, manifest).await {
            Ok(true) => {}
            Ok(false) => return unknown("bindings_incomplete"),
            Err(_) => return unknown("store"),
        }
        let held = match dir.hold_start(&q, self.row.clone(), free, work).await {
            Hold::Held(held) => held,
            Hold::Taken => return Step::Nothing("busy"),
            Hold::Full => return unknown("no_place"),
            Hold::Fault => return unknown("no_slot"),
        };
        // Before the start, so no start goes uncounted. Without the count there is no start: the held
        // slot is given back when it drops.
        match store
            .count_start_check(tenant, self.watch.deployment_id, self.token, crate::now())
            .await
        {
            Ok(true) => {}
            Ok(false) => return Step::Nothing("watch_lost"),
            Err(_) => return unknown("store"),
        }
        match held.run(wait, self.times.settled).await {
            Tried::Healthy => Step::Result(StartCheckResult::Ok, "started"),
            Tried::NoVerdict(code) => unknown(code),
            Tried::Lost(code) => Step::Nothing(code),
            Tried::AppFailed(code) => match self.databases_answer().await {
                true => Step::Result(StartCheckResult::Failed, code),
                false => unknown("database_away"),
            },
        }
    }

    /// Whether every database that the app is bound to answers: an app whose database is away fails
    /// for that reason (as before an automatic release, card W-3e).
    async fn databases_answer(&self) -> bool {
        let (tenant, app) = (self.watch.tenant_id, self.watch.app_node_id);
        let apps = &self.services.apps;
        let Ok(databases) = apps.live_databases(tenant, app).await else {
            return false;
        };
        match apps.db() {
            Some(db) => db
                .databases
                .answer(tenant, &databases, DATABASE_ANSWER)
                .await
                .is_ok(),
            None => databases.is_empty(),
        }
    }
}
