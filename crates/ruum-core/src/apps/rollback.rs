//! Automatic rollback on server-side signals after a publish (card W-3c; `docs/STEP3.md`
//! "Deploy, publish, roll back" and card W-3c; decision 0006-17; design 9.6 and 19.1).
//!
//! After every forward publish (`ReleaseKind::Publish`) of an app that already had a live
//! deployment, [`crate::apps::store::AppStore::release`] records a watch row in
//! `app_rollback_watches` for 15 minutes ([`crate::apps::store::ROLLBACK_WATCH_WINDOW`]). First
//! publishes (no previous live version) and rollbacks (manual or automatic) never create a watch,
//! so automatic rollbacks cannot ping-pong.
//!
//! Only **server-side signals** count:
//! - Gateway `5xx` errors, counted per **visitor** (`app_gateway_metrics`, populated only by
//!   `ruum-gateway` via `POST /internal/gateway/v1/metrics`). A visitor is a person the
//!   workspace itself admitted (the core's `admitted`: `use` on the app other than through the
//!   `user:*` grant of a `signed_in` publication) or a partner key the app issued. All other
//!   visitors together are one visitor: an anonymous visitor has no credential the gateway can
//!   trust, and a signed-in outsider (of a public app or of a `signed_in` publication) holds
//!   just any account. The rule fires when at least [`DEFAULT_MIN_ERROR_VISITORS`] visitors got
//!   a server error in the 15 minutes after the publish, and the share of visitors with an
//!   error is above `1 %` and at least `auto_rollback.error_rate_factor` (default `3.0`) times
//!   the share of the hour before (previous deployment). So one visitor can neither force a
//!   rollback (a burst of failing or slow requests is one visitor) nor block one (a flood of
//!   good requests is one visitor). A request with a body never counts a gateway timeout or
//!   broken answer (a slow upload is the visitor's doing). `4xx` responses (including from the
//!   app's own handler), gateway capacity/hold `503`s (`OverLimit`, `Starting`, `Busy`,
//!   `Unavailable`), and browser events (`/.ruum/v1/telemetry`) never count.
//!   - The visitors of a window are the largest count of one gateway's slot
//!     ([`GatewayMetricTotals`]), so a person who reaches several gateway replicas counts once.
//!   - A slot of the window takes no report that the core receives after the window ends, so
//!     a request after the window never counts. The last few seconds of the window (the
//!     gateway sends every 5 s) may not count either.
//! - Sandbox crashes observed directly from [`crate::runtime::RuntimeDriver::status`]: only
//!   exits the app caused (`Exited` with reason `Completed`, any code, or `OutOfMemory`). The
//!   platform's own stops (`Killed` by a forced scale to zero or a failed start, `TimedOut` by
//!   the run timeout) never count.
//! - Failed health checks (`Health::Unhealthy`, which the driver sets after `failure_threshold`
//!   consecutive failed HTTP health probes).
//! - A sandbox watch never passes without a runtime reading at or after the end of the window:
//!   the runtime is read at every evaluation until the watch is resolved, and a failed read is
//!   tried again with a back-off until the watcher gives up with an issue. The runtime gives no
//!   exit time, so a crash that the last reading shows counts even when it happened just after
//!   the window (only when that reading came late).
//!
//! Accepted limits (for the person and the digest):
//! - A public app whose visitors are all anonymous or signed-in outsiders never reaches the
//!   floor of five visitors: for it only crashes and failed health checks roll back.
//! - Five colluding admitted people or partner keys can force a rollback (one person with
//!   `manage` can make five partner keys, but can also roll back by hand). Gateway replicas do
//!   not lower this number.
//! - One event of the crash or health rule rolls back (thresholds of 1): a visitor who can make
//!   the new version exit (an input that crashes it or uses up its memory) or fail its health
//!   checks (a load spike) forces a rollback, also when the old version has the same bug.
//! - In every case the only impact is that the previous version goes live again and an issue
//!   is opened.
//!
//! When a threshold is crossed:
//! - If the new live deployment (or any release after the previous deployment) applied database
//!   migrations (W-3a-m), automatic rollback **never** undoes a migration and **never** switches
//!   back automatically: it marks the watch `migration_blocked` and opens an issue with actor
//!   `the app` explaining what happened.
//! - Otherwise it publishes the previous live deployment the way a person's rollback does
//!   ([`super::AppService::go_live_as`], under the app's live switch) with
//!   actor `the app` (`{kind: app, id: <app node>}`, `on_behalf_of: null`), marks the replaced
//!   deployment `rolled_back`, writes `app.rolled_back` (`error_rate` or `failed_check`), stops
//!   the broken sandbox instance, and opens an issue with actor `the app`.

use super::store::{
    self, DeploymentRow, Environment, GatewayMetricTotals, ReleaseKind, RollbackDetails,
    RollbackReason, RollbackWatch, RollbackWatchState,
};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::UpstreamQuery;
use crate::ids::{NodeId, PrincipalId, TenantId};
use crate::issues::{IssueSource, PlatformIssue};
use crate::runtime::{
    Environment as RuntimeEnv, ExitReason, ExitStatus, Health, InstanceId, InstanceState,
    WorkloadIdentity,
};
use crate::services::Services;
use serde_json::{Map, Value};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// The length of the gateway's counting slot of a deployment: the counts of one visitor within
/// one slot at one gateway are one visitor, and the window after a publish falls in the first
/// slot of the new deployment (which starts at its first request, after the publish).
pub const GATEWAY_SLOT: time::Duration = time::Duration::minutes(15);
/// How far the gateway's clock may be ahead of the core's when it starts a slot.
pub const SLOT_CLOCK_SKEW: time::Duration = time::Duration::minutes(2);
/// How often the background rollback watcher polls active watches.
pub const WATCH_EVERY: Duration = Duration::from_secs(15);
/// Baseline window before publish used to compare the post-publish 5xx error rate (1 hour).
pub const BASELINE_WINDOW: time::Duration = time::Duration::hours(1);
/// How long `app_gateway_metrics` slots are kept before pruning (2 hours).
pub const METRICS_RETENTION: time::Duration = time::Duration::hours(2);
/// Minimum server-side error rate required to trigger a 5xx rollback (1 %, `docs/STEP3.md`).
pub const MIN_ERROR_RATE: f64 = 0.01;
/// Minimum visitors (admitted people and partner keys; all other visitors together count as
/// one) that got a server error in the watch window before the 5xx rule can fire.
pub const DEFAULT_MIN_ERROR_VISITORS: u64 = 5;
/// Default number of unexpected live service crashes that trigger a rollback.
pub const DEFAULT_CRASH_THRESHOLD: i32 = 1;
/// Default number of `Health::Unhealthy` observations that trigger a rollback.
pub const DEFAULT_UNHEALTHY_THRESHOLD: i32 = 1;
/// Maximum active watches evaluated in one background tick.
pub const MAX_WATCHES_PER_TICK: u32 = 200;
/// Maximum watches of one workspace evaluated in one tick (the others wait for the next one),
/// so one workspace's many or slow watches never starve another's. The store applies it before
/// [`MAX_WATCHES_PER_TICK`].
pub const MAX_WATCHES_PER_TENANT_PER_TICK: u32 = 20;
/// How many watches one tick evaluates at the same time, so one slow watch never holds up the
/// others.
pub const WATCH_CONCURRENCY: usize = 8;
/// The longest one watch's evaluation may take before it counts as failed.
pub const WATCH_TIMEOUT: Duration = Duration::from_secs(60);
/// A resolved watch without its issue (a failed try to open it) gets it again for this long.
pub const ISSUE_RETRY_WINDOW: time::Duration = time::Duration::hours(1);
/// A resolved watch is old enough for another try at its issue after this time, so the
/// watcher never opens it while the first try still runs.
pub const ISSUE_RETRY_AFTER: time::Duration = time::Duration::minutes(2);
/// Issues opened again in one tick, at most.
pub const MAX_ISSUE_RETRIES_PER_TICK: u32 = 20;
/// After a failed evaluation or rollback try, the watch waits this long times the number of
/// tries (at most [`MAX_RETRY_DELAY`]) before the next one.
pub const RETRY_DELAY: time::Duration = time::Duration::minutes(1);
/// The longest wait between two tries.
pub const MAX_RETRY_DELAY: time::Duration = time::Duration::minutes(5);

/// Threshold configuration for the automatic rollback evaluator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoRollbackConfig {
    pub min_error_visitors: u64,
    pub min_error_rate: f64,
    pub crash_threshold: i32,
    pub unhealthy_threshold: i32,
}

impl Default for AutoRollbackConfig {
    fn default() -> Self {
        Self {
            min_error_visitors: DEFAULT_MIN_ERROR_VISITORS,
            min_error_rate: MIN_ERROR_RATE,
            crash_threshold: DEFAULT_CRASH_THRESHOLD,
            unhealthy_threshold: DEFAULT_UNHEALTHY_THRESHOLD,
        }
    }
}

/// Which server-side signal crossed its threshold.
#[derive(Clone, Debug, PartialEq)]
pub enum RollbackTrigger {
    /// The share of visitors with a server error (see [`GatewayMetricTotals::error_rate`]).
    ErrorRate {
        before_visitors: u64,
        before_error_visitors: u64,
        before_rate: f64,
        after_visitors: u64,
        after_error_visitors: u64,
        after_rate: f64,
        /// Requests and `5xx` answers after the publish (for the issue text only).
        after_requests: u64,
        after_errors: u64,
        factor: f64,
    },
    CrashLoop {
        exit: ExitStatus,
        crashes: i32,
    },
    Unhealthy {
        consecutive: i32,
    },
}

impl RollbackTrigger {
    /// The `app.rolled_back.reason` enum value (`app.rolled_back.schema.json`).
    pub fn reason(&self) -> RollbackReason {
        match self {
            RollbackTrigger::ErrorRate { .. } => RollbackReason::ErrorRate,
            RollbackTrigger::CrashLoop { .. } | RollbackTrigger::Unhealthy { .. } => {
                RollbackReason::FailedCheck
            }
        }
    }

    /// `(error_rate_before, error_rate_after)` for `app.rolled_back`.
    pub fn error_rates(&self) -> (Option<f64>, Option<f64>) {
        match self {
            RollbackTrigger::ErrorRate {
                before_rate,
                after_rate,
                ..
            } => (Some(*before_rate), Some(*after_rate)),
            RollbackTrigger::CrashLoop { .. } | RollbackTrigger::Unhealthy { .. } => (None, None),
        }
    }

    /// Short plain-English summary of the signal (never holds secret values or visitor input).
    pub fn summary(&self) -> String {
        match self {
            RollbackTrigger::ErrorRate {
                before_rate,
                after_visitors,
                after_error_visitors,
                after_requests,
                after_errors,
                after_rate,
                factor,
                ..
            } => format!(
                "The share of visitors who got a server error (5xx) rose from {:.2}% to {:.2}% \
                 ({after_error_visitors} of {after_visitors} visitors; {after_errors} of \
                 {after_requests} requests; threshold {factor:.1}x and > 1.00%; admitted people \
                 and partner keys count one each, all other visitors together count as one)",
                before_rate * 100.0,
                after_rate * 100.0,
            ),
            RollbackTrigger::CrashLoop { exit, crashes } => {
                // Only exits the app caused ([`is_app_crash`]) get here.
                let detail = match (exit.reason, exit.code) {
                    (ExitReason::OutOfMemory, _) => "out of memory".to_string(),
                    (ExitReason::Completed, Some(code)) => format!("exit code {code}"),
                    _ => "exited unexpectedly".to_string(),
                };
                format!("Live sandbox crashed ({detail}; {crashes} crash(es) observed)")
            }
            RollbackTrigger::Unhealthy { consecutive } => {
                format!("Live sandbox failed health checks ({consecutive} unhealthy check(s))")
            }
        }
    }
}

/// Outcome of evaluating a single watch row.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchOutcome {
    StillWatching,
    Disabled,
    Passed,
    Superseded,
    RolledBack {
        to_deployment_id: Uuid,
        issue_node_id: Option<NodeId>,
        trigger: RollbackTrigger,
    },
    MigrationBlocked {
        issue_node_id: Option<NodeId>,
        trigger: RollbackTrigger,
    },
    RollbackBlocked {
        issue_node_id: Option<NodeId>,
        trigger: RollbackTrigger,
        reason: String,
    },
}

/// Summary of one [`evaluate_once`] sweep across active watches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RollbackRound {
    pub checked: usize,
    pub rolled_back: usize,
    pub migration_blocked: usize,
    pub rollback_blocked: usize,
    pub passed: usize,
    pub superseded: usize,
    pub still_watching: usize,
    pub errors: usize,
}

/// Pure comparison of the share of visitors with a server error before and after a publish.
/// Fires only when at least `cfg.min_error_visitors` visitors got an error after the publish,
/// the share is above `cfg.min_error_rate`, and it is at least `factor` times the share before.
pub fn evaluate_error_rate(
    before: GatewayMetricTotals,
    after: GatewayMetricTotals,
    factor: f64,
    cfg: &AutoRollbackConfig,
) -> Option<RollbackTrigger> {
    if after.visitors_with_errors() < cfg.min_error_visitors.max(1) {
        return None;
    }
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    let after_rate = after.error_rate();
    let before_rate = before.error_rate();
    // "At least `factor` times": a rounding error of the product never decides (0.05 * 3).
    if after_rate > cfg.min_error_rate && after_rate + 1e-12 >= before_rate * factor {
        Some(RollbackTrigger::ErrorRate {
            before_visitors: before.visitors(),
            before_error_visitors: before.visitors_with_errors(),
            before_rate,
            after_visitors: after.visitors(),
            after_error_visitors: after.visitors_with_errors(),
            after_rate,
            after_requests: after.requests,
            after_errors: after.errors_5xx(),
            factor,
        })
    } else {
        None
    }
}

/// Whether an exit was the app's own doing: it ended by itself (any code) or went over its
/// memory. The platform's stops (`Killed`: a forced scale to zero or a failed start;
/// `TimedOut`: the run timeout) are not crashes of the app.
pub fn is_app_crash(exit: ExitStatus) -> bool {
    matches!(exit.reason, ExitReason::Completed | ExitReason::OutOfMemory)
}

/// The platform actor for an app's own automatic actions (`{kind: app, id: <app>}`,
/// `on_behalf_of: null`; decision 0006, review R14).
pub fn app_actor_context(tenant: TenantId, app: NodeId) -> Context {
    Context {
        tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: PrincipalId(app.0),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    }
}

/// Deterministic 32-hex-character monitoring fingerprint for an automatic rollback issue.
/// Uses prefix `d` (distinct from O-3a's `0`, `e` and `f` prefixes) and matches `^[0-9a-f]{32}$`.
pub fn rollback_fingerprint(deployment: Uuid) -> String {
    let digest = blake3::hash(format!("ruum.rollback.v1\0{deployment}").as_bytes()).to_hex();
    format!("d{}", &digest.as_str()[..31])
}

async fn app_in_trash(services: &Services, tenant: TenantId, app: NodeId) -> Result<bool> {
    let ctx = app_actor_context(tenant, app);
    match services.nodes.is_trashed(&ctx, app).await {
        Ok(t) => Ok(t),
        Err(Error::Api(a)) if a.code == crate::error::ErrorCode::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// A runtime read that failed: the watch is tried again later and never passes on it
/// (Kimi finding 5). The text holds only the error's code.
fn runtime_unreadable(code: &str) -> Error {
    Error::Internal(format!("the runtime could not be read ({code})"))
}

/// Finds the current live sandbox instance for `watch`, if any. A failed read is an error, not
/// "no instance".
async fn live_instance(services: &Services, watch: &RollbackWatch) -> Result<Option<InstanceId>> {
    let store = services.apps.store();
    if let Some(slot) = store
        .sandbox_slot(watch.tenant_id, watch.deployment_id, Environment::Live)
        .await?
        && let Some(id) = slot.instance
    {
        return Ok(Some(InstanceId(id)));
    }
    if let Some(dir) = &services.sandboxes
        && let Some(id) = dir.instance_of(&UpstreamQuery {
            tenant_id: watch.tenant_id,
            app_id: watch.app_node_id,
            deployment_id: watch.deployment_id,
            environment: AppEnv::Live,
        })
    {
        return Ok(Some(id));
    }
    let identity = WorkloadIdentity {
        tenant: watch.tenant_id,
        app: watch.app_node_id,
        deployment: watch.deployment_id,
        environment: RuntimeEnv::Live,
    };
    let mut ids = services
        .apps
        .deps()
        .runtime
        .instances_of(&identity)
        .await
        .map_err(|e| runtime_unreadable(e.code()))?;
    ids.sort_by_key(|i| i.0);
    Ok(ids.pop())
}

/// Checks runtime crashes (exits the app caused, [`is_app_crash`]) and failed health checks
/// (`Health::Unhealthy`) directly from the authoritative [`crate::runtime::RuntimeDriver`].
/// A failed read is an error: the watch is tried again and never passes without a reading.
async fn check_runtime_signals(
    services: &Services,
    watch: &RollbackWatch,
    live_dep: &DeploymentRow,
    cfg: &AutoRollbackConfig,
) -> Result<Option<RollbackTrigger>> {
    if !super::sandboxes::is_sandbox(live_dep.manifest.as_ref()) {
        return Ok(None);
    }
    let Some(id) = live_instance(services, watch).await? else {
        return Ok(None);
    };
    let st = match services
        .apps
        .deps()
        .runtime
        .status(watch.tenant_id, id)
        .await
    {
        Ok(st) => st,
        // The instance is gone (the sweeper removed it): nothing to observe.
        Err(crate::runtime::RuntimeError::NotFound { .. }) => return Ok(None),
        Err(e) => return Err(runtime_unreadable(e.code())),
    };
    if st.identity.tenant != watch.tenant_id
        || st.identity.app != watch.app_node_id
        || st.identity.deployment != watch.deployment_id
        || st.identity.environment != RuntimeEnv::Live
    {
        return Ok(None);
    }
    let store = services.apps.store();
    match st.state {
        InstanceState::Exited(exit) if is_app_crash(exit) => {
            let crashes = if watch.last_crashed_instance == Some(id.0) {
                watch.crash_count.max(1)
            } else {
                watch.crash_count.saturating_add(1)
            };
            store
                .update_rollback_watch_signals(
                    watch.tenant_id,
                    watch.deployment_id,
                    crashes,
                    watch.unhealthy_count,
                    Some(id.0),
                )
                .await?;
            if crashes >= cfg.crash_threshold.max(1) {
                return Ok(Some(RollbackTrigger::CrashLoop { exit, crashes }));
            }
        }
        InstanceState::Running => match st.health {
            Health::Unhealthy => {
                let unhealthy = watch.unhealthy_count.saturating_add(1);
                store
                    .update_rollback_watch_signals(
                        watch.tenant_id,
                        watch.deployment_id,
                        watch.crash_count,
                        unhealthy,
                        watch.last_crashed_instance,
                    )
                    .await?;
                if unhealthy >= cfg.unhealthy_threshold.max(1) {
                    return Ok(Some(RollbackTrigger::Unhealthy {
                        consecutive: unhealthy,
                    }));
                }
            }
            Health::Healthy if watch.unhealthy_count > 0 => {
                store
                    .update_rollback_watch_signals(
                        watch.tenant_id,
                        watch.deployment_id,
                        watch.crash_count,
                        0,
                        watch.last_crashed_instance,
                    )
                    .await?;
            }
            Health::Healthy | Health::Unknown => {}
        },
        // Normal lifecycle states (starting, scaled to zero, intentionally stopped) and the
        // platform's own stops (`Killed`, `TimedOut`): not the app's crash.
        InstanceState::Exited(_)
        | InstanceState::Starting
        | InstanceState::ScaledToZero
        | InstanceState::Stopped => {}
    }
    Ok(None)
}

/// Evaluates one active rollback watch at timestamp `now`.
pub async fn evaluate_watch(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    let store = services.apps.store();
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);

    let Some(app_row) = store.get_app(tenant, app).await? else {
        return resolve(&**store, watch, RollbackWatchState::Superseded, now).await;
    };
    if app_row.live_deployment_id != Some(watch.deployment_id)
        || app_in_trash(services, tenant, app).await?
    {
        return resolve(&**store, watch, RollbackWatchState::Superseded, now).await;
    }
    if !app_row.settings.auto_rollback.enabled {
        if now >= watch.watch_until {
            return resolve(&**store, watch, RollbackWatchState::Passed, now).await;
        }
        return Ok(WatchOutcome::Disabled);
    }
    let Some(live_dep) = store
        .get_deployment(tenant, app, watch.deployment_id)
        .await?
    else {
        return resolve(&**store, watch, RollbackWatchState::Superseded, now).await;
    };

    // Check server-side signals only: runtime crashes/health, then the visitors' 5xx. The
    // runtime is read at every evaluation, also the one after the window that lets the watch
    // pass: a failed read is an error (tried again, then given up with an issue), so a sandbox
    // watch never passes without a reading at or after the end of the window (Kimi round 2,
    // finding 4).
    let mut trigger = check_runtime_signals(services, watch, &live_dep, cfg).await?;
    if trigger.is_none() {
        // The previous deployment's slots of the hour before the publish (a slot that started
        // up to one slot length earlier still overlaps it), and the new deployment's slots of
        // the window (the gateway's clock may be a little ahead).
        let before = store
            .gateway_metric_totals(
                tenant,
                app,
                watch.previous_deployment_id,
                watch.published_at - BASELINE_WINDOW - GATEWAY_SLOT,
                watch.published_at,
            )
            .await?;
        let after = store
            .gateway_metric_totals(
                tenant,
                app,
                watch.deployment_id,
                watch.published_at - SLOT_CLOCK_SKEW,
                watch.watch_until,
            )
            .await?;
        trigger = evaluate_error_rate(
            before,
            after,
            app_row.settings.auto_rollback.error_rate_factor,
            cfg,
        );
    }

    let Some(trigger) = trigger else {
        if now >= watch.watch_until {
            return resolve(&**store, watch, RollbackWatchState::Passed, now).await;
        }
        return Ok(WatchOutcome::StillWatching);
    };

    // Threshold crossed. The watch is read again: a release since the first read resolved it.
    // The rollback itself runs as a person's rollback does ([`AppService::go_live_as`]): under
    // the app's live switch it refuses when the live deployment changed or the setting was
    // turned off meanwhile, and the store marks this watch `rolled_back` in the transaction of
    // the switch, so two server replicas never roll back twice.
    let Some(fresh_watch) = store
        .get_rollback_watch(tenant, watch.deployment_id)
        .await?
    else {
        return Ok(WatchOutcome::Superseded);
    };
    if fresh_watch.state != RollbackWatchState::Watching {
        return Ok(WatchOutcome::Superseded);
    }
    let Some(prev_dep) = store
        .get_deployment(tenant, app, watch.previous_deployment_id)
        .await?
    else {
        return resolve(&**store, watch, RollbackWatchState::Superseded, now).await;
    };

    // W-3a-m rule: never undo a database migration automatically; if the new version (or any
    // release after `prev_dep`) ran migrations, do not auto-roll back — open an issue instead.
    let crossed = services
        .apps
        .rollback_crossed_runs(tenant, app, &prev_dep)
        .await?;
    if fresh_watch.migrations_applied > 0 || !crossed.is_empty() {
        let summary = trigger.summary();
        // The watch is resolved first: a release since the first read (a person's, or another
        // replica's rollback) superseded it in its own transaction, and then no issue is opened
        // (Kimi finding 10).
        if !store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::MigrationBlocked,
                now,
                Some(&summary),
                None,
                None,
            )
            .await?
        {
            return Ok(WatchOutcome::Superseded);
        }
        let issue_node_id = open_issue_and_link(
            services,
            &fresh_watch,
            IssueKind::MigrationBlocked {
                crossed: &crossed,
                migrations_applied: fresh_watch.migrations_applied,
            },
            Some(&trigger),
        )
        .await;
        return Ok(WatchOutcome::MigrationBlocked {
            issue_node_id,
            trigger,
        });
    }

    let (error_rate_before, error_rate_after) = trigger.error_rates();
    let released = services
        .apps
        .go_live_as(
            &app_actor_context(tenant, app),
            &app_row,
            &prev_dep,
            ReleaseKind::Rollback,
            prev_dep.version_id,
            None,
            false,
            Some(RollbackDetails {
                reason: trigger.reason(),
                error_rate_before,
                error_rate_after,
            }),
        )
        .await;
    let e = match released {
        Ok(released) => {
            // Stop the broken deployment's sandbox instance promptly (best-effort).
            stop_broken_instance(services, &fresh_watch).await;
            let issue_node_id = open_issue_and_link(
                services,
                &fresh_watch,
                IssueKind::RolledBack {
                    restored_from_deployment: prev_dep.id,
                    new_deployment_id: released.deployment.id,
                },
                Some(&trigger),
            )
            .await;
            return Ok(WatchOutcome::RolledBack {
                to_deployment_id: released.deployment.id,
                issue_node_id,
                trigger,
            });
        }
        Err(e) => e,
    };

    // The rollback did not run. A release or a setting change since the first read explains
    // it: nothing to report.
    match store.get_app(tenant, app).await? {
        Some(a) if a.live_deployment_id == Some(watch.deployment_id) => {
            if !a.settings.auto_rollback.enabled {
                return Ok(WatchOutcome::Disabled);
            }
        }
        _ => return resolve(&**store, watch, RollbackWatchState::Superseded, now).await,
    }
    // A passing failure (a busy switch, the build slots of the workspace, an outage) is tried
    // again on the next round, for at most one more watch window.
    if is_transient(&e) && now < watch.watch_until + store::ROLLBACK_WATCH_WINDOW {
        return Err(e);
    }
    let reason = match &e {
        Error::Api(a) => format!("{}: {}", a.code.as_str(), a.message),
        _ => "the rollback failed on the server".to_string(),
    };
    if !store
        .resolve_rollback_watch(
            tenant,
            watch.deployment_id,
            RollbackWatchState::RollbackBlocked,
            now,
            Some(&reason),
            None,
            None,
        )
        .await?
    {
        return Ok(WatchOutcome::Superseded);
    }
    let issue_node_id = open_issue_and_link(
        services,
        &fresh_watch,
        IssueKind::RollbackBlocked { reason: &reason },
        Some(&trigger),
    )
    .await;
    Ok(WatchOutcome::RollbackBlocked {
        issue_node_id,
        trigger,
        reason,
    })
}

/// Whether a failed rollback may pass on its own: retried instead of reported.
fn is_transient(e: &Error) -> bool {
    match e {
        Error::Api(a) => {
            a.retry_after.is_some()
                || matches!(
                    a.code,
                    crate::error::ErrorCode::Unavailable
                        | crate::error::ErrorCode::RateLimited
                        | crate::error::ErrorCode::Internal
                )
        }
        _ => true,
    }
}

/// Moves `watch` to `state` (when it still watches) and answers the matching outcome.
async fn resolve(
    store: &dyn store::AppStore,
    watch: &RollbackWatch,
    state: RollbackWatchState,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    store
        .resolve_rollback_watch(
            watch.tenant_id,
            watch.deployment_id,
            state,
            now,
            None,
            None,
            None,
        )
        .await?;
    Ok(match state {
        RollbackWatchState::Passed => WatchOutcome::Passed,
        _ => WatchOutcome::Superseded,
    })
}

async fn stop_broken_instance(services: &Services, watch: &RollbackWatch) {
    if let Ok(Some(id)) = live_instance(services, watch).await {
        if let Err(e) = services.apps.deps().runtime.stop(watch.tenant_id, id).await {
            tracing::warn!(
                target: "ruum::apps",
                tenant = %watch.tenant_id,
                app = %watch.app_node_id,
                code = e.code(),
                "could not stop rolled-back deployment instance; the sandbox sweeper will stop it"
            );
        }
        if let Some(dir) = &services.sandboxes {
            dir.forget(watch.tenant_id, watch.deployment_id, RuntimeEnv::Live);
        }
    }
}

enum IssueKind<'a> {
    RolledBack {
        restored_from_deployment: Uuid,
        new_deployment_id: Uuid,
    },
    MigrationBlocked {
        crossed: &'a [Value],
        migrations_applied: i32,
    },
    RollbackBlocked {
        reason: &'a str,
    },
    /// The watcher could not read the signals or finish its tries before its deadline.
    GaveUp {
        reason: &'a str,
    },
}

/// Opens the issue of a resolved watch and links it to the watch. A failure is logged: the
/// watch's state already says what happened.
async fn open_issue_and_link(
    services: &Services,
    watch: &RollbackWatch,
    kind: IssueKind<'_>,
    trigger: Option<&RollbackTrigger>,
) -> Option<NodeId> {
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);
    let issue = match open_rollback_issue(services, watch, kind, trigger).await {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(
                target: "ruum::apps",
                tenant = %tenant,
                app = %app,
                deployment = %watch.deployment_id,
                error = %e,
                "could not open the issue of an automatic rollback watch"
            );
            None
        }
    };
    if let Some(issue_id) = issue
        && let Err(e) = services
            .apps
            .store()
            .set_rollback_watch_issue(tenant, watch.deployment_id, issue_id)
            .await
    {
        tracing::warn!(
            target: "ruum::apps",
            tenant = %tenant,
            app = %app,
            error = %e,
            "could not link the rollback issue to its watch"
        );
    }
    issue
}

async fn open_rollback_issue(
    services: &Services,
    watch: &RollbackWatch,
    kind: IssueKind<'_>,
    trigger: Option<&RollbackTrigger>,
) -> Result<Option<NodeId>> {
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);
    let fp = rollback_fingerprint(watch.deployment_id);
    if let Some(existing) = services
        .issues
        .store()
        .error_group(tenant, app, &fp)
        .await?
    {
        return Ok(Some(existing.node_id));
    }
    let Some(folder) = services
        .issues
        .store()
        .monitoring_folder(tenant, app)
        .await?
    else {
        return Ok(None);
    };
    // A later try at the issue (Kimi round 2, finding 6) has no trigger: the watch's stored
    // reason says what happened then.
    let signal_summary = match (trigger, watch.reason.as_deref()) {
        (Some(t), _) => t.summary(),
        (None, Some("error_rate")) => "the share of visitors with a server error (5xx) rose \
                                      (see the app.rolled_back event)"
            .to_string(),
        (None, Some("failed_check")) => {
            "the live sandbox crashed or failed its health checks".to_string()
        }
        (None, Some(reason)) => reason.to_string(),
        (None, None) => "no signal crossed a threshold before the watcher stopped".to_string(),
    };
    let what = |t: Option<&RollbackTrigger>| match (t, watch.reason.as_deref()) {
        (Some(RollbackTrigger::ErrorRate { .. }), _) | (None, Some("error_rate")) => {
            "high 5xx error rate after publish"
        }
        (Some(RollbackTrigger::CrashLoop { .. }), _) => "live app crashed after publish",
        (Some(RollbackTrigger::Unhealthy { .. }), _) => "live health checks failed after publish",
        (None, Some("failed_check")) => "live app failed its checks after publish",
        (None, _) => "signals not read after publish",
    };
    let (title, error_type, severity, body) = match kind {
        IssueKind::RolledBack {
            restored_from_deployment,
            new_deployment_id,
        } => {
            let title = format!("Automatic rollback: {}", what(trigger));
            let body = format!(
                "Ruum automatically rolled back deployment `{}` to the previous live release `{}` \
                 (new live deployment `{}`).\n\n\
                 Signal: {signal_summary}\n\n\
                 Only server-side signals (gateway 5xx responses, runtime crashes and health \
                 checks) triggered this rollback. Inspect the deployment logs, fix the issue in a \
                 new preview, and publish again.",
                watch.deployment_id, restored_from_deployment, new_deployment_id,
            );
            (title, "AutoRollback", "high", body)
        }
        IssueKind::MigrationBlocked {
            crossed,
            migrations_applied,
        } => {
            let names: Vec<String> = crossed
                .iter()
                .filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect();
            let mig_note = if names.is_empty() {
                format!("{migrations_applied} database migration(s)")
            } else {
                format!("database migration(s): {}", names.join(", "))
            };
            let title = format!(
                "Automatic rollback skipped (migrations applied): {}",
                what(trigger)
            );
            let body = format!(
                "Deployment `{}` crossed the automatic rollback threshold after publish, but Ruum \
                 did **not** roll back automatically because this release applied {mig_note}.\n\n\
                 Signal: {signal_summary}\n\n\
                 Ruum never undoes database migrations automatically. Inspect the deployment logs \
                 and either publish a forward fix or manually roll back to `{}` with `force: true` \
                 (which keeps the current database schema).",
                watch.deployment_id, watch.previous_deployment_id,
            );
            (title, "AutoRollbackBlocked", "critical", body)
        }
        IssueKind::RollbackBlocked { reason } => {
            let title = "Automatic rollback could not complete after publish".to_string();
            let body = format!(
                "Deployment `{}` crossed the automatic rollback threshold after publish, but Ruum \
                 could not restore the previous live release `{}` automatically.\n\n\
                 Signal: {signal_summary}\n\
                 Reason: {reason}\n\n\
                 Inspect the app's bindings, secrets and deployment logs, then roll back or \
                 publish a fix manually.",
                watch.deployment_id, watch.previous_deployment_id,
            );
            (title, "AutoRollbackBlocked", "critical", body)
        }
        IssueKind::GaveUp { reason } => {
            let title = "Automatic rollback stopped watching after publish".to_string();
            let body = format!(
                "Ruum could not finish watching deployment `{}` after its publish, so it did not \
                 decide whether to roll back to `{}`.\n\n\
                 Signal: {signal_summary}\n\
                 Reason: {reason}\n\n\
                 Check the app's logs and health, then roll back or publish a fix manually if \
                 the new release does not work.",
                watch.deployment_id, watch.previous_deployment_id,
            );
            (title, "AutoRollbackBlocked", "high", body)
        }
    };
    let mut fields = Map::new();
    fields.insert("error_type".into(), Value::from(error_type));
    fields.insert("message_template".into(), Value::from(signal_summary));
    fields.insert("environment".into(), Value::from("live"));
    fields.insert(
        "app_version".into(),
        Value::from(watch.deployment_id.to_string()),
    );
    fields.insert("severity".into(), Value::from(severity));
    let written = services
        .issues
        .file_platform_issue(
            services,
            tenant,
            app,
            PlatformIssue {
                parent_id: folder,
                source: IssueSource::Monitoring,
                template_id: "gallery:issue-error".into(),
                title,
                fields,
                body,
                fingerprint: Some(fp),
                parent_issue_id: None,
                deployment_id: Some(watch.deployment_id),
            },
        )
        .await?;
    Ok(Some(written.value.node.id))
}

/// After a failed evaluation or rollback try: the watch waits (one more [`RETRY_DELAY`] per
/// try, at most [`MAX_RETRY_DELAY`]), so a broken app does not take a build slot of its
/// workspace every round. After one more window past its end the watcher gives up: the watch
/// becomes `rollback_blocked` and an issue asks a person to look (Kimi findings 4 and 5).
async fn after_failure(
    services: &Services,
    watch: &RollbackWatch,
    e: &Error,
    now: OffsetDateTime,
) -> Result<bool> {
    let store = services.apps.store();
    let attempts = watch.attempts.saturating_add(1);
    if now >= watch.watch_until + store::ROLLBACK_WATCH_WINDOW {
        let reason = match e {
            Error::Api(a) => format!(
                "the watcher gave up after {attempts} tries ({})",
                a.code.as_str()
            ),
            _ => format!("the watcher gave up after {attempts} tries (a server error)"),
        };
        if store
            .resolve_rollback_watch(
                watch.tenant_id,
                watch.deployment_id,
                RollbackWatchState::RollbackBlocked,
                now,
                Some(&reason),
                None,
                None,
            )
            .await?
        {
            open_issue_and_link(services, watch, IssueKind::GaveUp { reason: &reason }, None).await;
        }
        return Ok(true);
    }
    let delay = (RETRY_DELAY * attempts).min(MAX_RETRY_DELAY);
    store
        .defer_rollback_watch(watch.tenant_id, watch.deployment_id, attempts, now + delay)
        .await?;
    Ok(false)
}

/// Evaluates one watch within [`WATCH_TIMEOUT`]. A watch that still watches records the
/// check (`checked_at`), so the next tick takes the watches checked longer ago first.
async fn check_one(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    let outcome = match tokio::time::timeout(
        WATCH_TIMEOUT,
        evaluate_watch(services, watch, cfg, now),
    )
    .await
    {
        Ok(r) => r?,
        Err(_) => return Err(Error::Internal("the evaluation took too long".into())),
    };
    if matches!(
        outcome,
        WatchOutcome::StillWatching | WatchOutcome::Disabled
    ) && let Err(e) = services
        .apps
        .store()
        .touch_rollback_watch(watch.tenant_id, watch.deployment_id, now)
        .await
    {
        // Only the order of the next tick depends on it.
        tracing::warn!(
            target: "ruum::apps",
            tenant = %watch.tenant_id,
            deployment = %watch.deployment_id,
            error = %e,
            "could not record the check of an automatic rollback watch"
        );
    }
    Ok(outcome)
}

/// Opens the missing issues of resolved watches (a failed first try; Kimi round 2, finding 6).
/// The issue's fingerprint makes a second try find the first issue instead of a new one.
async fn retry_missing_issues(services: &Services, now: OffsetDateTime) -> Result<usize> {
    let watches = services
        .apps
        .store()
        .list_rollback_watches_without_issue(
            now - ISSUE_RETRY_WINDOW,
            now - ISSUE_RETRY_AFTER,
            MAX_ISSUE_RETRIES_PER_TICK,
        )
        .await?;
    let mut opened = 0;
    for watch in watches {
        let kind = match watch.state {
            RollbackWatchState::RolledBack => IssueKind::RolledBack {
                restored_from_deployment: watch.previous_deployment_id,
                new_deployment_id: watch
                    .rolled_back_to_id
                    .unwrap_or(watch.previous_deployment_id),
            },
            RollbackWatchState::MigrationBlocked => IssueKind::MigrationBlocked {
                crossed: &[],
                migrations_applied: watch.migrations_applied,
            },
            RollbackWatchState::RollbackBlocked => IssueKind::RollbackBlocked {
                reason: watch
                    .reason
                    .as_deref()
                    .unwrap_or("the rollback did not complete"),
            },
            _ => continue,
        };
        if open_issue_and_link(services, &watch, kind, None)
            .await
            .is_some()
        {
            opened += 1;
        }
    }
    Ok(opened)
}

/// Evaluates the due rollback watches once (at most [`MAX_WATCHES_PER_TENANT_PER_TICK`] of one
/// workspace and [`MAX_WATCHES_PER_TICK`] in all, [`WATCH_CONCURRENCY`] at a time), opens
/// missing issues again, and prunes expired gateway metric slots.
pub async fn evaluate_once(services: &Services, cfg: &AutoRollbackConfig) -> Result<RollbackRound> {
    use futures::StreamExt;

    let now = crate::now();
    let watches = services
        .apps
        .store()
        .list_active_rollback_watches(now, MAX_WATCHES_PER_TENANT_PER_TICK, MAX_WATCHES_PER_TICK)
        .await?;
    let checked: Vec<(RollbackWatch, Result<WatchOutcome>)> = futures::stream::iter(watches)
        .map(|watch| async move {
            let outcome = check_one(services, &watch, cfg, now).await;
            (watch, outcome)
        })
        .buffer_unordered(WATCH_CONCURRENCY)
        .collect()
        .await;
    let mut round = RollbackRound::default();
    for (watch, outcome) in checked {
        round.checked += 1;
        match outcome {
            Ok(WatchOutcome::StillWatching | WatchOutcome::Disabled) => round.still_watching += 1,
            Ok(WatchOutcome::Passed) => round.passed += 1,
            Ok(WatchOutcome::Superseded) => round.superseded += 1,
            Ok(WatchOutcome::RolledBack {
                to_deployment_id,
                trigger,
                ..
            }) => {
                round.rolled_back += 1;
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %watch.tenant_id,
                    app = %watch.app_node_id,
                    from = %watch.deployment_id,
                    to = %to_deployment_id,
                    reason = trigger.reason().as_str(),
                    "automatic rollback switched live deployment back to previous release"
                );
            }
            Ok(WatchOutcome::MigrationBlocked { trigger, .. }) => {
                round.migration_blocked += 1;
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %watch.tenant_id,
                    app = %watch.app_node_id,
                    deployment = %watch.deployment_id,
                    reason = trigger.reason().as_str(),
                    "automatic rollback skipped because deployment applied database migrations"
                );
            }
            Ok(WatchOutcome::RollbackBlocked { reason, .. }) => {
                round.rollback_blocked += 1;
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %watch.tenant_id,
                    app = %watch.app_node_id,
                    deployment = %watch.deployment_id,
                    reason = %reason,
                    "automatic rollback could not restore previous release"
                );
            }
            Err(e) => {
                round.errors += 1;
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %watch.tenant_id,
                    app = %watch.app_node_id,
                    deployment = %watch.deployment_id,
                    attempts = watch.attempts.saturating_add(1),
                    error = %e,
                    "automatic rollback evaluation failed; it is tried again later"
                );
                match after_failure(services, &watch, &e, now).await {
                    Ok(true) => round.rollback_blocked += 1,
                    Ok(false) => {}
                    Err(e) => tracing::warn!(
                        target: "ruum::apps",
                        tenant = %watch.tenant_id,
                        deployment = %watch.deployment_id,
                        error = %e,
                        "could not record a failed automatic rollback try"
                    ),
                }
            }
        }
    }
    if let Err(e) = retry_missing_issues(services, now).await {
        tracing::warn!(
            target: "ruum::apps",
            error = %e,
            "could not open the missing issues of automatic rollback watches"
        );
    }
    if let Err(e) = services
        .apps
        .store()
        .prune_gateway_metrics(now - METRICS_RETENTION)
        .await
    {
        tracing::warn!(target: "ruum::apps", error = %e, "could not prune expired gateway metrics");
    }
    Ok(round)
}

/// Runs [`evaluate_once`] every `every` until the task is cancelled (started by `ruum-server`).
pub async fn run_watcher(services: Services, every: Duration) {
    let cfg = AutoRollbackConfig::default();
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if let Err(e) = evaluate_once(&services, &cfg).await {
            tracing::warn!(target: "ruum::apps", error = %e, "the automatic rollback watcher failed");
        }
    }
}

#[cfg(test)]
mod tests;
