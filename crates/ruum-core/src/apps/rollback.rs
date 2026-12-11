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
//! - Gateway `5xx` error rate (`app_gateway_metrics`, populated only by `ruum-gateway` via
//!   `POST /internal/gateway/v1/metrics`), compared against the baseline hour before publish
//!   (above `auto_rollback.error_rate_factor`, default `3.0`, and above `1 %`, with minimum
//!   request and error sample floors). `4xx` responses (including from the app's own handler),
//!   gateway capacity/hold `503`s (`OverLimit`, `Starting`, `Busy`, `Unavailable`), and browser
//!   events (`/.ruum/v1/telemetry`) never count.
//! - Sandbox crashes (`InstanceState::Exited(_)`) observed directly from
//!   [`crate::runtime::RuntimeDriver::status`].
//! - Failed health checks (`Health::Unhealthy`, which the driver sets after `failure_threshold`
//!   consecutive failed HTTP health probes).
//!
//! When a threshold is crossed:
//! - If the new live deployment (or any release after the previous deployment) applied database
//!   migrations (W-3a-m), automatic rollback **never** undoes a migration and **never** switches
//!   back automatically: it marks the watch `migration_blocked` and opens an issue with actor
//!   `the app` explaining what happened.
//! - Otherwise, under the app's live-switch lock, it publishes the previous live deployment with
//!   actor `the app` (`{kind: app, id: <app node>}`, `on_behalf_of: null`), marks the replaced
//!   deployment `rolled_back`, writes `app.rolled_back` (`error_rate` or `failed_check`), stops
//!   the broken sandbox instance, and opens an issue with actor `the app`.

use super::deployments::{fail_closed, node22, stages};
use super::store::{
    self, AppRow, DeploymentRow, DeploymentState, Environment, GatewayMetricTotals, NewDeployment,
    Release, ReleaseKind, RollbackDetails, RollbackReason, RollbackWatch, RollbackWatchState,
    floor_minute,
};
use super::AppService;
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, PrincipalId, TenantId};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::UpstreamQuery;
use crate::issues::{IssueSource, PlatformIssue};
use crate::runtime::{
    Environment as RuntimeEnv, ExitReason, ExitStatus, Health, InstanceId, InstanceState,
    WorkloadIdentity,
};
use crate::services::Services;
use serde_json::{Map, Value, json};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// How often the background rollback watcher polls active watches.
pub const WATCH_EVERY: Duration = Duration::from_secs(15);
/// Baseline window before publish used to compare the post-publish 5xx error rate (1 hour).
pub const BASELINE_WINDOW: time::Duration = time::Duration::hours(1);
/// How long `app_gateway_metrics` minute buckets are retained before pruning (2 hours).
pub const METRICS_RETENTION: time::Duration = time::Duration::hours(2);
/// Minimum server-side error rate required to trigger a 5xx rollback (1 %, `docs/STEP3.md`).
pub const MIN_ERROR_RATE: f64 = 0.01;
/// Minimum server-side requests in the watch window before a 5xx rate rollback can fire.
pub const DEFAULT_MIN_REQUESTS: u64 = 20;
/// Minimum server-side 5xx responses in the watch window before a 5xx rate rollback can fire.
pub const DEFAULT_MIN_ERRORS: u64 = 5;
/// Default number of unexpected live service crashes that trigger a rollback.
pub const DEFAULT_CRASH_THRESHOLD: i32 = 1;
/// Default number of `Health::Unhealthy` observations that trigger a rollback.
pub const DEFAULT_UNHEALTHY_THRESHOLD: i32 = 1;
/// Maximum active watches evaluated in one background tick.
pub const MAX_WATCHES_PER_TICK: u32 = 200;

/// Threshold configuration for the automatic rollback evaluator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoRollbackConfig {
    pub min_requests: u64,
    pub min_errors: u64,
    pub min_error_rate: f64,
    pub crash_threshold: i32,
    pub unhealthy_threshold: i32,
}

impl Default for AutoRollbackConfig {
    fn default() -> Self {
        Self {
            min_requests: DEFAULT_MIN_REQUESTS,
            min_errors: DEFAULT_MIN_ERRORS,
            min_error_rate: MIN_ERROR_RATE,
            crash_threshold: DEFAULT_CRASH_THRESHOLD,
            unhealthy_threshold: DEFAULT_UNHEALTHY_THRESHOLD,
        }
    }
}

/// Which server-side signal crossed its threshold.
#[derive(Clone, Debug, PartialEq)]
pub enum RollbackTrigger {
    ErrorRate {
        before_requests: u64,
        before_errors: u64,
        before_rate: f64,
        after_requests: u64,
        after_errors: u64,
        after_rate: f64,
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
                after_requests,
                after_errors,
                after_rate,
                factor,
                ..
            } => format!(
                "Gateway 5xx rate rose from {:.2}% to {:.2}% ({after_errors}/{after_requests} requests, threshold {factor:.1}x and > 1.00%)",
                before_rate * 100.0,
                after_rate * 100.0,
            ),
            RollbackTrigger::CrashLoop { exit, crashes } => {
                let detail = match (exit.reason, exit.code) {
                    (ExitReason::OutOfMemory, _) => "out of memory".to_string(),
                    (ExitReason::TimedOut, _) => "timed out".to_string(),
                    (ExitReason::Killed, _) => "killed".to_string(),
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

/// Pure comparison of baseline vs. post-publish server-side HTTP 5xx error rates.
pub fn evaluate_error_rate(
    before: GatewayMetricTotals,
    after: GatewayMetricTotals,
    factor: f64,
    cfg: &AutoRollbackConfig,
) -> Option<RollbackTrigger> {
    if after.requests < cfg.min_requests || after.errors_5xx < cfg.min_errors {
        return None;
    }
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    let after_rate = after.error_rate();
    let before_rate = before.error_rate();
    if after_rate > cfg.min_error_rate && after_rate >= before_rate * factor {
        Some(RollbackTrigger::ErrorRate {
            before_requests: before.requests,
            before_errors: before.errors_5xx,
            before_rate,
            after_requests: after.requests,
            after_errors: after.errors_5xx,
            after_rate,
            factor,
        })
    } else {
        None
    }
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

/// Finds the current live sandbox instance for `watch`, if any.
async fn live_instance(services: &Services, watch: &RollbackWatch) -> Option<InstanceId> {
    let store = services.apps.store();
    if let Ok(Some(slot)) = store
        .sandbox_slot(watch.tenant_id, watch.deployment_id, Environment::Live)
        .await
        && let Some(id) = slot.instance
    {
        return Some(InstanceId(id));
    }
    if let Some(dir) = &services.sandboxes
        && let Some(id) = dir.instance_of(&UpstreamQuery {
            tenant_id: watch.tenant_id,
            app_id: watch.app_node_id,
            deployment_id: watch.deployment_id,
            environment: AppEnv::Live,
        })
    {
        return Some(id);
    }
    let identity = WorkloadIdentity {
        tenant: watch.tenant_id,
        app: watch.app_node_id,
        deployment: watch.deployment_id,
        environment: RuntimeEnv::Live,
    };
    services
        .apps
        .deps()
        .runtime
        .instances_of(&identity)
        .await
        .ok()
        .and_then(|mut ids| {
            ids.sort_by_key(|i| i.0);
            ids.pop()
        })
}

/// Checks runtime crashes (`InstanceState::Exited`) and failed health checks (`Health::Unhealthy`)
/// directly from the authoritative [`crate::runtime::RuntimeDriver`].
async fn check_runtime_signals(
    services: &Services,
    watch: &RollbackWatch,
    live_dep: &DeploymentRow,
    cfg: &AutoRollbackConfig,
) -> Result<Option<RollbackTrigger>> {
    if !super::sandboxes::is_sandbox(live_dep.manifest.as_ref()) {
        return Ok(None);
    }
    let Some(id) = live_instance(services, watch).await else {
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
        Err(_) => return Ok(None),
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
        InstanceState::Exited(exit) => {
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
        // Normal lifecycle states: starting, scaled to zero, or intentionally stopped.
        InstanceState::Starting | InstanceState::ScaledToZero | InstanceState::Stopped => {}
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
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::Superseded,
                now,
                None,
                None,
                None,
            )
            .await?;
        return Ok(WatchOutcome::Superseded);
    };
    if app_row.live_deployment_id != Some(watch.deployment_id)
        || app_in_trash(services, tenant, app).await?
    {
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::Superseded,
                now,
                None,
                None,
                None,
            )
            .await?;
        return Ok(WatchOutcome::Superseded);
    }
    if !app_row.settings.auto_rollback.enabled {
        if now >= watch.watch_until {
            let _ = store
                .resolve_rollback_watch(
                    tenant,
                    watch.deployment_id,
                    RollbackWatchState::Passed,
                    now,
                    None,
                    None,
                    None,
                )
                .await?;
            return Ok(WatchOutcome::Passed);
        }
        return Ok(WatchOutcome::Disabled);
    }
    let Some(live_dep) = store.get_deployment(tenant, app, watch.deployment_id).await? else {
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::Superseded,
                now,
                None,
                None,
                None,
            )
            .await?;
        return Ok(WatchOutcome::Superseded);
    };

    // Check server-side signals only: runtime crashes/health, then gateway 5xx error rate.
    let mut trigger = check_runtime_signals(services, watch, &live_dep, cfg).await?;
    if trigger.is_none() {
        let before_from = floor_minute(watch.published_at - BASELINE_WINDOW);
        let before_to = floor_minute(watch.published_at);
        let after_from = floor_minute(watch.published_at);
        let after_to = floor_minute(now.min(watch.watch_until));
        let before = store
            .gateway_metric_totals(
                tenant,
                app,
                None,
                Some(watch.deployment_id),
                before_from,
                before_to,
            )
            .await?;
        let after = store
            .gateway_metric_totals(
                tenant,
                app,
                Some(watch.deployment_id),
                None,
                after_from,
                after_to,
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
            let _ = store
                .resolve_rollback_watch(
                    tenant,
                    watch.deployment_id,
                    RollbackWatchState::Passed,
                    now,
                    None,
                    None,
                    None,
                )
                .await?;
            return Ok(WatchOutcome::Passed);
        }
        return Ok(WatchOutcome::StillWatching);
    };

    // Threshold crossed: serialize under the app's live-switch lock and re-verify everything
    // so concurrent replicas, manual publishes, setting changes or trashing never race.
    let _switch = services.apps.lock_live_switch(tenant, app).await?;
    let Some(fresh_watch) = store.get_rollback_watch(tenant, watch.deployment_id).await? else {
        return Ok(WatchOutcome::Superseded);
    };
    if fresh_watch.state != RollbackWatchState::Watching {
        return Ok(WatchOutcome::Superseded);
    }
    let Some(app_row) = store.get_app(tenant, app).await? else {
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::Superseded,
                now,
                None,
                None,
                None,
            )
            .await?;
        return Ok(WatchOutcome::Superseded);
    };
    if app_row.live_deployment_id != Some(watch.deployment_id)
        || app_in_trash(services, tenant, app).await?
    {
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::Superseded,
                now,
                None,
                None,
                None,
            )
            .await?;
        return Ok(WatchOutcome::Superseded);
    }
    if !app_row.settings.auto_rollback.enabled {
        return Ok(WatchOutcome::Disabled);
    }
    let (Some(live_dep), Some(prev_dep)) = (
        store.get_deployment(tenant, app, watch.deployment_id).await?,
        store
            .get_deployment(tenant, app, watch.previous_deployment_id)
            .await?,
    ) else {
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::Superseded,
                now,
                None,
                None,
                None,
            )
            .await?;
        return Ok(WatchOutcome::Superseded);
    };

    // W-3a-m rule: never undo a database migration automatically; if the new version (or any
    // release after `prev_dep`) ran migrations, do not auto-roll back — open an issue instead.
    let crossed = services
        .apps
        .rollback_crossed_runs(tenant, app, &prev_dep)
        .await?;
    if fresh_watch.migrations_applied > 0 || !crossed.is_empty() {
        let summary = trigger.summary();
        let issue_node_id = open_rollback_issue(
            services,
            &fresh_watch,
            IssueKind::MigrationBlocked {
                crossed: &crossed,
                migrations_applied: fresh_watch.migrations_applied,
            },
            &trigger,
        )
        .await?;
        let _ = store
            .resolve_rollback_watch(
                tenant,
                watch.deployment_id,
                RollbackWatchState::MigrationBlocked,
                now,
                Some(&summary),
                issue_node_id,
                None,
            )
            .await?;
        return Ok(WatchOutcome::MigrationBlocked {
            issue_node_id,
            trigger,
        });
    }

    // Perform the automatic rollback as actor "the app" (already holding `_switch`).
    match services
        .apps
        .auto_rollback_under_switch(&app_row, &live_dep, &prev_dep, &trigger)
        .await
    {
        Ok(released) => {
            // Stop the broken deployment's sandbox instance promptly (best-effort).
            stop_broken_instance(services, &fresh_watch).await;
            let issue_node_id = match open_rollback_issue(
                services,
                &fresh_watch,
                IssueKind::RolledBack {
                    restored_from_deployment: prev_dep.id,
                    new_deployment_id: released.deployment.id,
                },
                &trigger,
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::apps",
                        tenant = %tenant,
                        app = %app,
                        deployment = %watch.deployment_id,
                        error = %e,
                        "automatic rollback succeeded, but opening its issue failed"
                    );
                    None
                }
            };
            if let Some(issue_id) = issue_node_id
                && let Err(e) = store
                    .set_rollback_watch_issue(tenant, watch.deployment_id, issue_id)
                    .await
            {
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %tenant,
                    app = %app,
                    error = %e,
                    "could not link rollback issue to watch row"
                );
            }
            Ok(WatchOutcome::RolledBack {
                to_deployment_id: released.deployment.id,
                issue_node_id,
                trigger,
            })
        }
        Err(Error::Api(api_err))
            if api_err.retry_after.is_none()
                && !matches!(
                    api_err.code,
                    crate::error::ErrorCode::Unavailable
                        | crate::error::ErrorCode::RateLimited
                        | crate::error::ErrorCode::Internal
                ) =>
        {
            let reason = format!("{}: {}", api_err.code.as_str(), api_err.message);
            let issue_node_id = match open_rollback_issue(
                services,
                &fresh_watch,
                IssueKind::RollbackBlocked { reason: &reason },
                &trigger,
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::apps",
                        tenant = %tenant,
                        app = %app,
                        error = %e,
                        "could not open issue for blocked automatic rollback"
                    );
                    None
                }
            };
            let _ = store
                .resolve_rollback_watch(
                    tenant,
                    watch.deployment_id,
                    RollbackWatchState::RollbackBlocked,
                    now,
                    Some(&reason),
                    issue_node_id,
                    None,
                )
                .await?;
            Ok(WatchOutcome::RollbackBlocked {
                issue_node_id,
                trigger,
                reason,
            })
        }
        Err(e) => Err(e),
    }
}

async fn stop_broken_instance(services: &Services, watch: &RollbackWatch) {
    if let Some(id) = live_instance(services, watch).await {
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
}

async fn open_rollback_issue(
    services: &Services,
    watch: &RollbackWatch,
    kind: IssueKind<'_>,
    trigger: &RollbackTrigger,
) -> Result<Option<NodeId>> {
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);
    let fp = rollback_fingerprint(watch.deployment_id);
    if let Some(existing) = services.issues.store().error_group(tenant, app, &fp).await? {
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
    let signal_summary = trigger.summary();
    let (title, error_type, severity, body) = match kind {
        IssueKind::RolledBack {
            restored_from_deployment,
            new_deployment_id,
        } => {
            let short = match trigger {
                RollbackTrigger::ErrorRate { .. } => "high 5xx error rate after publish",
                RollbackTrigger::CrashLoop { .. } => "live app crashed after publish",
                RollbackTrigger::Unhealthy { .. } => "live health checks failed after publish",
            };
            let title = format!("Automatic rollback: {short}");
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
                match trigger {
                    RollbackTrigger::ErrorRate { .. } => "high 5xx error rate after publish",
                    RollbackTrigger::CrashLoop { .. } => "live app crashed after publish",
                    RollbackTrigger::Unhealthy { .. } => "live health checks failed after publish",
                }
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

/// Evaluates all currently active rollback watches once and prunes expired gateway metric buckets.
pub async fn evaluate_once(
    services: &Services,
    cfg: &AutoRollbackConfig,
) -> Result<RollbackRound> {
    let now = crate::now();
    let watches = services
        .apps
        .store()
        .list_active_rollback_watches(MAX_WATCHES_PER_TICK)
        .await?;
    let mut round = RollbackRound::default();
    for watch in watches {
        round.checked += 1;
        match evaluate_watch(services, &watch, cfg, now).await {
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
                    error = %e,
                    "automatic rollback evaluation failed; will retry on next tick"
                );
            }
        }
    }
    if let Err(e) = services
        .apps
        .store()
        .prune_gateway_metrics(floor_minute(now - METRICS_RETENTION))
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

impl AppService {
    /// Executes an automatic rollback to `prev_dep` while the caller already holds
    /// [`Self::lock_live_switch`] for `(app.tenant_id, app.node_id)`.
    pub(super) async fn auto_rollback_under_switch(
        &self,
        app: &AppRow,
        live_dep: &DeploymentRow,
        prev_dep: &DeploymentRow,
        trigger: &RollbackTrigger,
    ) -> Result<store::Released> {
        let ctx = app_actor_context(app.tenant_id, app.node_id);
        let manifest = prev_dep.manifest.clone().ok_or_else(|| {
            Error::Internal(format!("deployment {} has no manifest", prev_dep.id))
        })?;
        fail_closed(&manifest, self.node22().is_some(), self.secrets().is_some())?;
        self.prepare_secrets(&ctx, app.node_id, &manifest, Environment::Live)
            .await?;
        let server = node22::is_server(&manifest);
        let image_digest = if server {
            Some(prev_dep.image_digest.clone().ok_or_else(|| {
                Error::Api(
                    crate::error::ApiError::new(
                        crate::error::ErrorCode::Conflict,
                        "the previous deployment has no image",
                    )
                    .with_hint("deploy a new preview"),
                )
            })?)
        } else {
            None
        };
        let planned = self
            .check_auto_rollback_bindings(&ctx, app.node_id, &manifest)
            .await?;
        let before = live_dep.manifest.clone();
        let id = Uuid::now_v7();
        let index = if server {
            None
        } else {
            let _sites = self
                .lock_sites(ctx.tenant, false, super::static_gc::SITE_LOCK_WAIT)
                .await?;
            let free = self.static_free_bytes(ctx.tenant).await?;
            Some(
                self.deps
                    .sites
                    .copy_site_within(ctx.tenant, prev_dep.id, id, Some(free))
                    .await?,
            )
        };
        let (error_rate_before, error_rate_after) = trigger.error_rates();
        let checked = async {
            self.prepare_secrets(&ctx, app.node_id, &manifest, Environment::Live)
                .await?;
            self.follow_live_secrets(&ctx, app.node_id, &manifest, false)
                .await?;
            if let Some(index) = &index {
                let image = index.image()?;
                stages::start_static(
                    &*self.deps.runtime,
                    ctx.tenant,
                    app.node_id,
                    id,
                    RuntimeEnv::Live,
                    image,
                )
                .await
                .map_err(|e| {
                    Error::Internal(format!("the runtime refused the image: {}", e.message))
                })?;
                let check = stages::check_site(index, &manifest);
                if !check.passed {
                    return Err(Error::Api(
                        crate::error::ApiError::new(
                            crate::error::ErrorCode::Conflict,
                            "the previous site does not pass its check",
                        )
                        .with_hint("deploy a new preview"),
                    ));
                }
            }
            for hook in self.live_hooks() {
                hook.live_changed(
                    ctx.tenant,
                    app.node_id,
                    before.as_ref(),
                    &manifest,
                    &ctx.actor,
                )
                .await?;
            }
            self.revoke_unplanned_live(&ctx, app.node_id, &planned)
                .await?;
            let now = crate::now();
            let d = NewDeployment {
                image_digest: image_digest.clone(),
                id,
                app_node_id: app.node_id,
                environment: Environment::Live,
                state: DeploymentState::Live,
                short_id: super::slugs::short_id(),
                label: prev_dep.label.clone(),
                draft: None,
                source: prev_dep.source.clone(),
                archive: prev_dep.archive.clone(),
                manifest: Some(manifest.clone()),
                stages: stages::release(now, !planned.is_empty(), server, false),
                migrations: json!([]),
                published_from: Some(prev_dep.id),
                new_chunks: Vec::new(),
                expires_at: None,
            };
            self.deps
                .store
                .release(
                    &ctx,
                    d,
                    Release {
                        kind: ReleaseKind::Rollback,
                        expected_live: Some(live_dep.id),
                        restored_from: prev_dep.version_id,
                        rollback_of: Some(prev_dep.id),
                        approval_id: None,
                        migrations_applied: 0,
                        rollback: Some(RollbackDetails {
                            reason: trigger.reason(),
                            error_rate_before,
                            error_rate_after,
                        }),
                    },
                )
                .await
        }
        .await;
        match checked {
            Ok(r) => {
                if let Err(e) = self
                    .sync_live_bindings(&ctx, app.node_id, r.deployment.id, &planned)
                    .await
                {
                    tracing::error!(
                        tenant = %ctx.tenant,
                        app = %app.node_id,
                        error = %e,
                        "the live bindings of an automatic rollback could not be written"
                    );
                }
                if let Err(e) = self
                    .follow_live_secrets(&ctx, app.node_id, &manifest, true)
                    .await
                {
                    tracing::warn!(
                        tenant = %ctx.tenant,
                        app = %app.node_id,
                        error = %e,
                        "the secret schedules of an automatic rollback could not be ended"
                    );
                }
                self.notify_changed();
                Ok(r)
            }
            Err(e) => {
                self.repair_after_failed_switch(ctx.tenant, app.node_id)
                    .await;
                if let Some(live) = before.as_ref()
                    && let Err(r) = self.follow_live_secrets(&ctx, app.node_id, live, true).await
                {
                    tracing::error!(
                        tenant = %ctx.tenant,
                        app = %app.node_id,
                        error = %r,
                        "the secret options of the live release could not be put back"
                    );
                }
                if index.is_some()
                    && let Err(d) = self.deps.sites.delete_index(ctx.tenant, id).await
                {
                    tracing::warn!(
                        tenant = %ctx.tenant,
                        error = %d,
                        "could not delete an unused site index after failed automatic rollback"
                    );
                }
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests;
