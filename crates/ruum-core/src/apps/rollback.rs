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
//!   `ruum-gateway` via `POST /internal/gateway/v1/metrics`). A visitor is a **person** the
//!   workspace itself admitted (the core's `admitted`: `use` on the app other than through the
//!   `user:*` grant of a `signed_in` publication), a partner key that the app issued, an agent or
//!   another app. All other visitors together are one visitor: an anonymous visitor has no
//!   credential the gateway can trust, and a signed-in outsider (of a public app or of a
//!   `signed_in` publication) holds just any account.
//! - **The proof** (card W-3e, [`evaluate_error_rate`] and [`enough_before`]). Ruum goes back only
//!   when at least [`DEFAULT_MIN_ERROR_VISITORS`] *people* got a `5xx` that **the app itself
//!   answered** in the 15 minutes after the publish, the share of visitors with such an error is
//!   above `1 %` and at least `auto_rollback.error_rate_factor` (default `3.0`) times the share of
//!   the hour before (previous deployment), and one slot of one gateway in that hour had as many
//!   people. So one visitor can neither force a rollback (a burst of failing or slow requests is
//!   one visitor) nor block one (a flood of good requests is one visitor), and partner keys, agents
//!   and apps, which one person can make in any number, never reach the floor.
//! - **The hint** ([`evaluate_hint`]). The same rise for five named visitors of any kind, with any
//!   server error (also the gateway's own `502`/`504`: crashed, not running, a timeout), or without
//!   enough people before: Ruum suggests to go back ([`suggest`]) and the watch goes on. A proof
//!   that comes later still takes the release back.
//!   - A request with a body never counts a gateway timeout or broken answer (a slow upload is the
//!     visitor's doing). `4xx` responses (including from the app's own handler), gateway
//!     capacity/hold `503`s (`OverLimit`, `Starting`, `Busy`, `Unavailable`), and browser events
//!     (`/.ruum/v1/telemetry`) never count.
//!   - The visitors of a window are the largest count of one gateway's slot
//!     ([`GatewayMetricTotals`]), so a person who reaches several gateway replicas counts once.
//!   - A slot of the window takes no report that the core receives after the window ends, so
//!     a request after the window never counts. The last few seconds of the window (the
//!     gateway sends every 5 s) may not count either.
//!   - A gateway older than card W-3e reports no people. Its counts can lead to a suggestion, never
//!     to a rollback.
//! - **A platform fault is no proof.** Right before a release Ruum reads once from every database
//!   that the app is bound to. Without an answer nothing is released; the watch tries again.
//! - Sandbox crashes and failed health checks are read too, but they never release anything
//!   (decision 0011-3): one visitor can cause them. A release that is down at the last reading
//!   of its window (its live instance crashed or is unhealthy, or nothing runs since a crash)
//!   stays live, and an issue says so. A crash whose instance was replaced is only counted: the
//!   release passes as [`PASSED_CLEAN`].
//! - Sandbox crashes observed directly from [`crate::runtime::RuntimeDriver::status`]: only
//!   exits the app caused (`Exited` with reason `Completed`, any code, or `OutOfMemory`). The
//!   platform's own stops (`Killed` by a forced scale to zero or a failed start, `TimedOut` by
//!   the run timeout) never count.
//! - The start check ([`check`], card W-3f1, off by default) records whether the new version starts.
//!   It is no signal: nothing here reads the record.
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
//!   floor of five people, and an app that only crashes is never taken back (cards W-3f1 and
//!   W-3f2 add a start check that no visitor can reach).
//! - Five colluding admitted people can force a rollback. Gateway replicas do not lower this
//!   number.
//! - An app is taken back only when five people used it in **one slot of one gateway** in the hour
//!   before the publish. Four people in one slot and four others in the next are eight people and
//!   still too few: a sum of the slots would count one person several times.
//! - A binding that an agent gave to an API of another app is checked with the rights of the agent's
//!   person, also when the agent is gone or has a smaller scope now. It gives the app nothing new:
//!   the live version holds the same binding.
//! - The share counts all visitors of the workspace, so its own members have an influence on it, for
//!   the apps of their own workspace only.
//! - When other workspaces fill the gateway's visitor budget, a deployment's slot still counts
//!   its first 100 visitors and, past that, up to 20 visitors with a server error and 20
//!   people with an error of the app (`ruum-gateway` `metrics.rs`), so an outage is never hidden; the share of visitors with an
//!   error can then come out larger than it is (it still needs five real error visitors and
//!   more than `error_rate_factor` times the share of the hour before).
//! - Issue retries go tenant by tenant, fewest tries first: a tenant's lost issue waits at most
//!   until the rows of other tenants with fewer or as many tries have had one more try.
//! - In every case the only impact is that an older, proven version goes live again and an issue
//!   is opened.
//!
//! **The target** (card W-3d) is the newest live release before this one that is *proven*
//! ([`proven`]) and stopped being live at most 24 hours before the publish; it is not simply
//! "what was live before", which can be broken too. Without one, Ruum opens an issue.
//!
//! When the rule fires:
//! - If a migration or an in-place restore changed the schema of a database of the app after
//!   the target went live (a publish's migration, or one that somebody ran directly), or Ruum
//!   cannot prove that none did, automatic rollback **never** switches back: it marks the watch
//!   `migration_blocked` and opens an issue with actor `the app` explaining what happened.
//! - Otherwise it publishes the target the way a person's rollback does
//!   ([`super::AppService::go_live_as`]) with actor `the app` (`{kind: app, id: <app node>}`,
//!   `on_behalf_of: null`), marks the replaced deployment `rolled_back`, writes
//!   `app.rolled_back` (`error_rate`), stops the broken sandbox instance, and opens an issue with
//!   actor `the app`.
//!
//! **Locks of the release**, always in this order: the app's live switch (as every publish and
//! rollback); the migration locks of the app's databases, in node order, all or none, for at
//! most 2 seconds, on the transaction that commits the switch; the row of the app; the row of
//! the watch. Under them the target and the history of the databases are read again. A publish
//! takes the live switch first too. A direct migration and a restore take one migration lock and
//! never wait for the live switch while they hold it. The purge of an app takes the rows only.
//! Every wait has a limit, so the worst case of a clash is a failed try, which comes again. An
//! app without databases takes no migration lock.

use super::store::{
    self, DeploymentRow, Environment, GatewayMetricTotals, ReleaseKind, RollbackDetails,
    RollbackReason, RollbackSignal, RollbackSuggestion, RollbackWatch, RollbackWatchState,
    SuggestionBlock,
};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::UpstreamQuery;
use crate::ids::{NodeId, PrincipalId, TenantId};
use crate::issues::{IssueSource, PlatformIssue};
use crate::runtime::{
    Environment as RuntimeEnv, ExitReason, ExitStatus, Health, InstanceId, InstanceState,
    InstanceStatus, WorkloadIdentity,
};
use crate::services::Services;
use serde_json::{Map, Value};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) mod check;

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
/// Minimum people with a `5xx` of the app in the watch window before the 5xx rule can fire, and
/// minimum people in one slot of one gateway in the hour before. Also the minimum of named visitors with any server error
/// before Ruum suggests to go back.
pub const DEFAULT_MIN_ERROR_VISITORS: u64 = 5;
/// Default number of unexpected crashes to flag in a runtime reading.
pub const DEFAULT_CRASH_THRESHOLD: i32 = 1;
/// Default number of unhealthy readings to flag.
pub const DEFAULT_UNHEALTHY_THRESHOLD: i32 = 1;
/// Maximum active watches evaluated in one background tick.
pub const MAX_WATCHES_PER_TICK: u32 = 64;
/// Maximum watches of one workspace evaluated in one tick (the others wait for the next one),
/// so one workspace's many or slow watches never starve another's. The store applies it before
/// [`MAX_WATCHES_PER_TICK`].
pub const MAX_WATCHES_PER_TENANT_PER_TICK: u32 = 20;
/// How many watches one tick evaluates at the same time, so one slow watch never holds up the
/// others.
pub const WATCH_CONCURRENCY: usize = 16;
/// The longest one watch's evaluation may take before it counts as failed.
pub const WATCH_TIMEOUT: Duration = Duration::from_secs(60);
/// A resolved watch without its issue (a failed try to open it) gets it again for this long.
pub const ISSUE_RETRY_WINDOW: time::Duration = time::Duration::hours(1);
/// A resolved watch is old enough for another try at its issue after this time, so the
/// watcher never opens it while the first try still runs.
pub const ISSUE_RETRY_AFTER: time::Duration = time::Duration::minutes(2);
/// Issues opened again in one tick, at most.
pub const MAX_ISSUE_RETRIES_PER_TICK: u32 = 20;
/// Issues of one workspace opened again in one tick, at most.
pub const MAX_ISSUE_RETRIES_PER_TENANT: u32 = 2;
/// The longest wait between two tries at a lost issue.
pub const MAX_ISSUE_RETRY_DELAY: time::Duration = time::Duration::minutes(15);
/// The longest one try at an issue may take.
pub const ISSUE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a tick holds its claim on a watch: longer than the tick's slowest evaluations
/// ([`MAX_WATCHES_PER_TICK`] / [`WATCH_CONCURRENCY`] rounds of [`WATCH_TIMEOUT`]) and their
/// bookkeeping, so another replica takes the watch again only when this tick died.
pub const WATCH_LEASE: time::Duration = time::Duration::minutes(6);
/// How long an automatic release holds the claim of its watch at a time (Kimi round 7,
/// finding 2). While the release runs, [`ClaimRenewal`] moves the end of the hold this far ahead
/// every [`RELEASE_CLAIM_RENEW_EVERY`], so no other tick takes the watch while the release runs
/// (Kimi round 8), up to its time limit ([`AUTO_RELEASE_TIMEOUT`]). The release ends the claim when it commits (the watch is
/// `rolled_back`) or hands it back when it fails; only a server that died during the release
/// leaves the watch alone this long.
pub const RELEASE_CLAIM_HOLD: time::Duration = time::Duration::minutes(30);
/// How often a running automatic release renews its hold ([`RELEASE_CLAIM_HOLD`]).
pub const RELEASE_CLAIM_RENEW_EVERY: Duration = Duration::from_secs(5 * 60);

/// Keeps the hold of a running automatic release on its watch (Kimi round 8): a task that moves
/// the end of the hold [`RELEASE_CLAIM_HOLD`] ahead every `every`, only while the watch still
/// watches and still holds the release's token. Dropping it stops the renewal, so a release
/// that ends (or a server that dies) lets the hold run out. A renewal that fails is logged and
/// tried again at the next turn. It renews only for `renew_for` (the release's time limit,
/// [`AUTO_RELEASE_TIMEOUT`]): a release whose final write never ends then keeps the watch at
/// most one more hold, and a later tick takes the watch and gives up at [`RELEASE_DEADLINE`]
/// (Kimi round 14, finding 2). That write still holds the release's token, so the store refuses
/// it if it ever ends after another tick took the watch.
pub(crate) struct ClaimRenewal(tokio::task::AbortHandle);

impl ClaimRenewal {
    pub(crate) fn start(
        store: std::sync::Arc<dyn store::AppStore>,
        tenant: TenantId,
        deployment: Uuid,
        hold: Uuid,
        every: Duration,
        hold_for: time::Duration,
        renew_for: Duration,
    ) -> Self {
        let task = tokio::spawn(async move {
            let until = tokio::time::Instant::now() + renew_for;
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                if tokio::time::Instant::now() >= until {
                    break;
                }
                match store
                    .hand_over_rollback_watch(
                        tenant,
                        deployment,
                        Some(hold),
                        Some(hold),
                        crate::now() + hold_for,
                    )
                    .await
                {
                    Ok(true) => {}
                    // The release committed or handed the claim back.
                    Ok(false) => break,
                    Err(e) => tracing::warn!(
                        target: "ruum::apps",
                        tenant = %tenant,
                        deployment = %deployment,
                        error = %e,
                        "could not renew the claim of a running automatic rollback"
                    ),
                }
            }
        });
        Self(task.abort_handle())
    }
}

impl Drop for ClaimRenewal {
    fn drop(&mut self) {
        self.0.abort();
    }
}
/// After a failed evaluation or rollback try, the watch waits this long times the number of
/// tries (at most [`MAX_RETRY_DELAY`]) before the next one.
pub const RETRY_DELAY: time::Duration = time::Duration::minutes(1);
/// The longest wait between two tries.
pub const MAX_RETRY_DELAY: time::Duration = time::Duration::minutes(5);
/// No automatic release starts this long after the end of a watch (twice
/// [`store::ROLLBACK_WATCH_WINDOW`]): a watch that still watches then, with a signal over its
/// threshold, is given up with an issue (second review of round 7, change 1; Kimi rounds 10 and
/// 11). It bounds the tries also when the end of a release was never recorded (a hand-back that
/// failed, a cleanup longer than the lease, a panic after the release took the claim): those
/// tries count nowhere, but a later tick still evaluates the watch.
pub const RELEASE_DEADLINE: time::Duration = time::Duration::minutes(30);
/// The longest an automatic release may take up to its final write (Kimi round 13, finding 1).
/// Past it the release stops and fails through its cleanup: the claim goes back to the deciding
/// tick, and the try is recorded like any other failure. So a start, a hook or a revocation that
/// never ends keeps neither the watch (whose hold the release renews) nor the live switch.
/// Shorter than [`RELEASE_CLAIM_HOLD`]; longer than the longest start check.
pub const AUTO_RELEASE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The error of an automatic release that took longer than [`AUTO_RELEASE_TIMEOUT`]: it may
/// pass, so it is tried again (and counted) like a busy switch.
pub(crate) fn release_took_too_long() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Unavailable,
            "the automatic rollback took too long",
        )
        .with_hint("it is tried again later"),
    )
}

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

    /// The code of the signal (`App.release_watch.signal`).
    pub fn signal(&self) -> RollbackSignal {
        match self {
            RollbackTrigger::ErrorRate { .. } => RollbackSignal::ErrorRate,
            RollbackTrigger::CrashLoop { .. } => RollbackSignal::Crashes,
            RollbackTrigger::Unhealthy { .. } => RollbackSignal::Unhealthy,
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
                 (at least {after_error_visitors} of {after_visitors} visitors; {after_errors} of \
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
    /// The window ended and Ruum had suggested to go back (card W-3s): the release stays live, and
    /// the watch is `rollback_blocked` with the reason [`SUGGESTED`].
    Suggested {
        issue_node_id: Option<NodeId>,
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

/// The proof of a release that the app itself answers people with errors (card W-3e): at least
/// `cfg.min_error_visitors` **people** got a `5xx` of the app, the share of visitors with an error
/// of the app is above `cfg.min_error_rate`, and it is at least `factor` times the share before.
/// Partner keys, agents and other apps count in the share only. A report of an older gateway names
/// no people, so it never gets here. [`enough_before`] is the other half of the proof.
pub fn evaluate_error_rate(
    before: GatewayMetricTotals,
    after: GatewayMetricTotals,
    factor: f64,
    cfg: &AutoRollbackConfig,
) -> Option<RollbackTrigger> {
    if after.error_people < cfg.min_error_visitors.max(1) {
        return None;
    }
    // The other visitors with an error of the app: a gateway does not say which visitors got
    // which kind of error, so each gateway error takes one visitor off.
    let app_errors = after
        .visitors_with_errors()
        .saturating_sub(after.gateway_5xx)
        .max(after.min_upstream_error_visitors)
        .min(after.upstream_5xx)
        .max(after.error_people);
    risen(before, after, app_errors, factor, cfg)
}

/// Whether Ruum saw enough people before the publish to compare with. Without them, errors of people
/// are only a reason to suggest to go back. `before.people` is the largest count of **one slot of one
/// gateway** in the hour before, not the number of people in that hour: that number can be larger.
/// The slots are not added up, because a person can be in several of them.
pub fn enough_before(before: GatewayMetricTotals, cfg: &AutoRollbackConfig) -> bool {
    before.people >= cfg.min_error_visitors.max(1)
}

/// The reason to suggest to go back (card W-3e): the same rule as [`evaluate_error_rate`] for
/// every kind of server error and every named visitor (people, partner keys, agents and other
/// apps). One of them can cause such errors for all others (a crash), so they never prove that the
/// release is bad. Anonymous visitors and signed-in outsiders alone never get here.
pub fn evaluate_hint(
    before: GatewayMetricTotals,
    after: GatewayMetricTotals,
    factor: f64,
    cfg: &AutoRollbackConfig,
) -> Option<RollbackTrigger> {
    if after.error_sources < cfg.min_error_visitors.max(1) {
        return None;
    }
    risen(before, after, after.visitors_with_errors(), factor, cfg)
}

/// The signal when the share of `errors` visitors after the publish is above the limit and rose by
/// `factor`.
fn risen(
    before: GatewayMetricTotals,
    after: GatewayMetricTotals,
    errors: u64,
    factor: f64,
    cfg: &AutoRollbackConfig,
) -> Option<RollbackTrigger> {
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    let after_rate = errors as f64 / after.visitors().max(1) as f64;
    let before_rate = before.error_rate();
    // "At least `factor` times": a rounding error of the product never decides (0.05 * 3).
    (after_rate > cfg.min_error_rate && after_rate + 1e-12 >= before_rate * factor).then(|| {
        RollbackTrigger::ErrorRate {
            before_visitors: before.visitors(),
            before_error_visitors: before.visitors_with_errors(),
            before_rate,
            after_visitors: after.visitors(),
            after_error_visitors: errors,
            after_rate,
            after_requests: after.requests,
            after_errors: after.errors_5xx(),
            factor,
        }
    })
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

/// The fingerprint of the issue of a suggestion (card W-3s). It differs from
/// [`rollback_fingerprint`]: a release that Ruum takes back after a suggestion gets an issue of its
/// own, and not the one that says "Ruum left it live".
pub fn suggestion_fingerprint(deployment: Uuid) -> String {
    let digest =
        blake3::hash(format!("ruum.rollback.suggestion.v1\0{deployment}").as_bytes()).to_hex();
    format!("d{}", &digest.as_str()[..31])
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

/// The driver's status of the instance `id` when it is one of the watched live deployment;
/// `None` when the driver does not know it (any more), or it is another deployment's.
async fn watched_status(
    services: &Services,
    watch: &RollbackWatch,
    id: InstanceId,
) -> Result<Option<InstanceStatus>> {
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
    let ours = st.identity.tenant == watch.tenant_id
        && st.identity.app == watch.app_node_id
        && st.identity.deployment == watch.deployment_id
        && st.identity.environment == RuntimeEnv::Live;
    Ok(ours.then_some(st))
}

/// Counts the crash of `instance` for `watch`, once per instance; the crashes so far.
async fn count_crash(
    services: &Services,
    watch: &mut RollbackWatch,
    instance: Uuid,
) -> Result<i32> {
    let crashes = if watch.last_crashed_instance == Some(instance) {
        watch.crash_count.max(1)
    } else {
        watch.crash_count.saturating_add(1)
    };
    services
        .apps
        .store()
        .update_rollback_watch_signals(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
            crashes,
            watch.unhealthy_count,
            Some(instance),
        )
        .await?;
    watch.crash_count = crashes;
    watch.last_crashed_instance = Some(instance);
    Ok(crashes)
}

/// The signal of an app that is down since the last crash that `watch` counted; `None` when it
/// counted none (or fewer than the threshold).
async fn down_since_crash(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
) -> Result<Option<RollbackTrigger>> {
    let Some(last) = watch.last_crashed_instance else {
        return Ok(None);
    };
    if watch.crash_count < cfg.crash_threshold.max(1) {
        return Ok(None);
    }
    let exit = match watched_status(services, watch, InstanceId(last)).await? {
        Some(InstanceStatus {
            state: InstanceState::Exited(exit),
            ..
        }) if is_app_crash(exit) => exit,
        // The driver forgot how it ended.
        _ => ExitStatus::of(ExitReason::Completed),
    };
    Ok(Some(RollbackTrigger::CrashLoop {
        exit,
        crashes: watch.crash_count,
    }))
}

/// Checks runtime crashes (exits the app caused, [`is_app_crash`]) and failed health checks
/// (`Health::Unhealthy`) directly from the authoritative [`crate::runtime::RuntimeDriver`].
/// A failed read is an error: the watch is tried again and never passes without a reading.
///
/// The answer is the state of the app **now**: its live instance ended by a crash or is
/// unhealthy, or nothing runs and the last instance crashed. A crash whose instance was replaced
/// is only counted: one visitor's request in the window is no problem at its end.
async fn check_runtime_signals(
    services: &Services,
    watch: &RollbackWatch,
    live_dep: &DeploymentRow,
    cfg: &AutoRollbackConfig,
) -> Result<Option<RollbackTrigger>> {
    if !super::sandboxes::is_sandbox(live_dep.manifest.as_ref()) {
        return Ok(None);
    }
    let store = services.apps.store();
    let live = live_instance(services, watch).await?;
    let mut watch = watch.clone();
    // A crashed instance is replaced at the next request (card SANDBOX-2), so the slot does not
    // name it any more when the watcher looks: the slot keeps the last one that ended by a crash
    // of the app. Only a crash since the publish counts, and once. An instance of the slot that
    // this watch counted already is newer than that one.
    if let Some((id, at)) = store
        .last_sandbox_crash(watch.tenant_id, watch.deployment_id, Environment::Live)
        .await?
        && at >= watch.published_at
        && live.map(|l| l.0) != Some(id)
        && watch.last_crashed_instance != Some(id)
        && (watch.last_crashed_instance.is_none()
            || watch.last_crashed_instance != live.map(|l| l.0))
    {
        count_crash(services, &mut watch, id).await?;
    }
    // Nothing runs: the last instance decides.
    let Some(id) = live else {
        return down_since_crash(services, &watch, cfg).await;
    };
    let Some(st) = watched_status(services, &watch, id).await? else {
        // The driver forgets an ended instance after a while, often before the window ends. The
        // watch still knows that this one crashed, and nothing replaced it.
        if watch.last_crashed_instance == Some(id.0) {
            return down_since_crash(services, &watch, cfg).await;
        }
        return Ok(None);
    };
    match st.state {
        InstanceState::Exited(exit) if is_app_crash(exit) => {
            let crashes = count_crash(services, &mut watch, id.0).await?;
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
                        watch.claim_token,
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
                        watch.claim_token,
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

/// Evaluates one active rollback watch at timestamp `now`. A due release runs as a task of its
/// own (see [`Release`]); this waits for it. A failed release is answered as an error and is not
/// recorded here: the caller records it ([`check_one`] does).
pub async fn evaluate_watch(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    match decide(services, watch, cfg, now).await? {
        Decision::Outcome(outcome) => Ok(outcome),
        Decision::Release(release) => {
            let (services, watch) = (services.clone(), watch.clone());
            tokio::spawn(async move { release.run(&services, &watch, now).await })
                .await
                .map_err(|e| Error::Internal(format!("the automatic release stopped: {e}")))?
        }
    }
}

/// What the evaluation of a watch decided before any release.
enum Decision {
    Outcome(WatchOutcome),
    /// A threshold was crossed and the previous deployment can go live again.
    Release(Box<Release>),
}

/// An automatic release that is due, with everything that its end needs. [`Release::run`]
/// releases and then does the steps after the release (on success: the broken instance is
/// stopped and the issue opened; on failure: the reason is classified). It always runs as a
/// task of its own, so the evaluation's timeout never stops it half way (Kimi round 7,
/// finding 2), and the steps after it run also when the tick stopped waiting (review of round
/// 7, note 2).
struct Release {
    app_row: store::AppRow,
    prev_dep: DeploymentRow,
    fresh_watch: RollbackWatch,
    trigger: RollbackTrigger,
    plan: IssuePlan,
    details: RollbackDetails,
    /// The last trash of the app before this evaluation read it (card PUBLISH-2).
    seen: i64,
}

/// The reason of a watch that passed with the setting on and without a hint of a problem: only
/// this one proves a release. A server of the release before writes no reason, also when the
/// setting was off, so such a pass proves nothing (card W-3d, rollout).
pub const PASSED_CLEAN: &str = "clean";
/// The app was down at the last reading of its window. Only a hint, so the release stays live.
const FAILED_CHECK: &str = "failed_check";
const NO_PROVEN_RELEASE: &str = "no_proven_release";
/// The reason of a watch that ended with a suggestion, and the kind of the suggestion's issue.
pub const SUGGESTED: &str = "suggested";
/// Why Ruum did not go back, for people.
const HISTORY_UNPROVEN_TEXT: &str = "Ruum goes back only when it can prove that the older \
     version ran on the database as it is now. Here it cannot, for one of two reasons. Either the \
     app got another database after the older version was live. Or the older version went live more \
     than 90 days ago and a migration ran within a day of that: Ruum keeps the exact order of \
     changes for 90 days, so it cannot tell which of the two came first.";
const LEFT_LIVE_TEXT: &str = "Ruum left it live: one visitor alone can make an app stop or \
     fail its health check, so that is no reason to take a version back.";

/// How far the clocks of two servers may differ: a release takes its time from the server that
/// published it. Both rules of a day below leave this margin on the safe side.
const CLOCK_MARGIN: std::time::Duration = super::renewal::MAX_CLOCK_LEAD;

/// Whether the live release `row`, which stopped being live at `ended`, is known to work: its
/// watch passed as [`PASSED_CLEAN`], or it has no watch (a first publish or a rollback) and was
/// live for 24 hours. A watch always decides, however long the release was live after it.
///
/// A rollback does not take over the proof of the release that it copies: a person can go back
/// across a change of the schema. The walk of [`proven_target`] goes on to that release instead,
/// so the schema and the bindings are compared with the release that gave the proof (Kimi review
/// of W-3d, round 5).
async fn proven(
    store: &dyn store::AppStore,
    row: &DeploymentRow,
    ended: OffsetDateTime,
) -> Result<bool> {
    if let Some(w) = store.get_rollback_watch(row.tenant_id, row.id).await? {
        // A server of the release before does not read the mark and lets such a watch pass.
        return Ok(w.state == RollbackWatchState::Passed
            && w.reason.as_deref() == Some(PASSED_CLEAN)
            && w.suggested_at.is_none());
    }
    Ok(row
        .published_at
        .is_some_and(|start| ended - start >= time::Duration::days(1) + CLOCK_MARGIN))
}

/// Where an automatic rollback goes back to.
pub(super) struct RollbackTarget {
    pub(super) deployment: DeploymentRow,
    /// The live release that it replaces.
    live: Uuid,
    /// The releases between the live one and the target, newest first: none is proven.
    skipped: Vec<Uuid>,
    /// A release after the target changed the schema of a database.
    pub(super) crossed_migration: bool,
}

impl RollbackTarget {
    /// Whether the target went live before the release `id`: the walk of [`proven_target`] saw
    /// every release after the target.
    pub(super) fn is_before(&self, id: Uuid) -> bool {
        id == self.live || self.skipped.contains(&id)
    }
}

/// The newest proven release before `live` ([`proven`]); `None` when there is none that stopped
/// being live at most 24 hours (less [`CLOCK_MARGIN`]) before `live` was published.
pub(super) async fn proven_target(
    store: &dyn store::AppStore,
    live: &DeploymentRow,
) -> Result<Option<RollbackTarget>> {
    let Some(published) = live.published_at else {
        return Ok(None);
    };
    let mut skipped = Vec::new();
    let mut seen = std::collections::HashSet::from([live.id]);
    let mut crossed_migration = false;
    let mut current = live.clone();
    // Follow the release transaction's predecessor, including across a watchless manual
    // rollback. Timestamps alone cannot order commits from different server replicas.
    loop {
        let Some(ended) = current.published_at else {
            return Ok(None);
        };
        if published - ended > time::Duration::days(1) - CLOCK_MARGIN {
            return Ok(None);
        }
        crossed_migration |= current
            .migrations
            .as_array()
            .is_some_and(|runs| runs.iter().any(|r| r["status"] == "applied"));
        let previous = match store
            .get_rollback_watch(current.tenant_id, current.id)
            .await?
        {
            Some(watch) => {
                crossed_migration |= watch.migrations_applied > 0
                    || watch.state == RollbackWatchState::MigrationBlocked;
                Some(watch.previous_deployment_id)
            }
            None => store.previous_release(&current).await?,
        };
        let Some(id) = previous else { return Ok(None) };
        let Some(row) = store
            .get_deployment(live.tenant_id, live.app_node_id, id)
            .await?
        else {
            return Ok(None);
        };
        if row.environment != Environment::Live
            || row.version_id.is_none()
            || row.published_at.is_none_or(|start| start > ended)
            || !seen.insert(row.id)
        {
            return Ok(None);
        }
        if row.artifacts_reclaimed_at.is_none() && proven(store, &row, ended).await? {
            return Ok(Some(RollbackTarget {
                deployment: row,
                live: live.id,
                skipped,
                crossed_migration,
            }));
        }
        skipped.push(row.id);
        current = row;
    }
}

/// Evaluates the signals of one watch and decides: an outcome, or a release that is due.
async fn decide(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
    now: OffsetDateTime,
) -> Result<Decision> {
    let outcome = |o: Result<WatchOutcome>| o.map(Decision::Outcome);
    let store = services.apps.store();
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);

    // Before the first read of the app: a trash after this ends the release.
    let seen = services.typed_nodes.last_trash(tenant, app).await?;
    let Some(app_row) = store.get_app(tenant, app).await? else {
        return outcome(resolve(&**store, watch, RollbackWatchState::Superseded, now, None).await);
    };
    if app_row.live_deployment_id != Some(watch.deployment_id)
        || services.run_gate().in_trash(tenant, app).await?
    {
        return outcome(resolve(&**store, watch, RollbackWatchState::Superseded, now, None).await);
    }
    if !app_row.settings.auto_rollback.enabled {
        if now >= watch.watch_until {
            return outcome(
                resolve(
                    &**store,
                    watch,
                    RollbackWatchState::Passed,
                    now,
                    Some("setting_off"),
                )
                .await,
            );
        }
        return Ok(Decision::Outcome(WatchOutcome::Disabled));
    }
    let Some(live_dep) = store
        .get_deployment(tenant, app, watch.deployment_id)
        .await?
    else {
        return outcome(resolve(&**store, watch, RollbackWatchState::Superseded, now, None).await);
    };

    // A suggestion whose issue could not be opened gets it on a later tick.
    if watch.suggested_at.is_some() && watch.suggestion_issue_id.is_none() {
        open_suggestion_issue(services, watch, &IssuePlan::of_suggestion(watch)).await;
    }

    // Check server-side signals only: runtime crashes/health, then the visitors' 5xx. The
    // runtime is read at every evaluation, also the one after the window that lets the watch
    // pass: a failed read is an error (tried again, then given up with an issue), so a sandbox
    // watch never passes without a reading at or after the end of the window (Kimi round 2,
    // finding 4).
    let runtime_signal = check_runtime_signals(services, watch, &live_dep, cfg).await?;
    let (trigger, hint) = {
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
        let factor = app_row.settings.auto_rollback.error_rate_factor;
        let enough = enough_before(before, cfg);
        let proof = evaluate_error_rate(before, after, factor, cfg).filter(|_| enough);
        let hint = match &proof {
            Some(_) => None,
            None => evaluate_hint(before, after, factor, cfg).map(|t| (t, enough)),
        };
        (proof, hint)
    };

    let Some(trigger) = trigger else {
        // Errors rise, and it is not proven that the release is at fault: Ruum suggests once, and
        // the watch goes on (a proof can still come).
        if let Some((trigger, enough)) = hint
            && watch.suggested_at.is_none()
        {
            let (target, block) = suggestion_target(services, &live_dep, enough).await?;
            return suggest(services, watch, &trigger, target, block, now)
                .await
                .map(Decision::Outcome);
        }
        if now >= watch.watch_until {
            if watch.suggested_at.is_some() {
                return outcome(end_suggested(services, watch, now).await);
            }
            if let Some(hint) = runtime_signal {
                return blocked(services, watch, hint, Block::LeftLive, None, now)
                    .await
                    .map(Decision::Outcome);
            }
            return outcome(
                resolve(
                    &**store,
                    watch,
                    RollbackWatchState::Passed,
                    now,
                    Some(PASSED_CLEAN),
                )
                .await,
            );
        }
        return Ok(Decision::Outcome(WatchOutcome::StillWatching));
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
        return Ok(Decision::Outcome(WatchOutcome::Superseded));
    };
    // Another tick took the watch after this tick's claim ran out (this one stalled): that
    // tick decides, and this one stops before the release (Kimi round 4, finding 4).
    if fresh_watch.state != RollbackWatchState::Watching
        || fresh_watch.claim_token != watch.claim_token
    {
        return Ok(Decision::Outcome(WatchOutcome::Superseded));
    }
    let Some(RollbackTarget {
        deployment: prev_dep,
        skipped,
        crossed_migration,
        ..
    }) = proven_target(&**store, &live_dep).await?
    else {
        return blocked(
            services,
            watch,
            trigger,
            Block::Other(NO_PROVEN_RELEASE),
            None,
            now,
        )
        .await
        .map(Decision::Outcome);
    };

    // W-3a-m rule: never undo a database migration automatically; if the new version (or any
    // release after `prev_dep`) ran migrations, do not auto-roll back — open an issue instead.
    let crossed = services
        .apps
        .rollback_crossed_runs(tenant, app, &prev_dep)
        .await?;
    if crossed_migration || !crossed.is_empty() {
        return blocked(
            services,
            &fresh_watch,
            trigger,
            Block::Migration(&crossed),
            Some(prev_dep.id),
            now,
        )
        .await
        .map(Decision::Outcome);
    }

    // Past the release deadline no release starts again: the watcher gives up with an issue.
    // An earlier failure (of an evaluation or of a release) does not stop a release before it.
    // The time is read again here: the reads above, or the watches before this one in the tick,
    // may have taken a while (Kimi round 13, finding 2).
    let now = crate::now().max(now);
    if now >= fresh_watch.watch_until + RELEASE_DEADLINE {
        return give_up_release(services, watch, &fresh_watch, trigger, now)
            .await
            .map(Decision::Outcome);
    }

    // The plan of the rolled-back issue (the new deployment's ID is the watch's
    // `rolled_back_to_id` after the release).
    let mut rolled_back_plan = IssuePlan::new(
        IssueKind::RolledBack {
            restored_from_deployment: Some(prev_dep.id),
            new_deployment_id: None,
        },
        Some(&trigger),
        &fresh_watch,
    );
    rolled_back_plan.skipped = skipped;
    rolled_back_plan.store(services, watch).await?;
    let (error_rate_before, error_rate_after) = trigger.error_rates();
    let details = RollbackDetails {
        reason: trigger.reason(),
        error_rate_before,
        error_rate_after,
        claim: watch.claim_token,
    };
    Ok(Decision::Release(Box::new(Release {
        app_row,
        prev_dep,
        fresh_watch,
        trigger,
        plan: rolled_back_plan,
        details,
        seen,
    })))
}

impl Release {
    /// Releases the previous deployment and does the steps after it. An error is a failed
    /// release that may pass (tried again later); the caller records it ([`after_failure`]).
    async fn run(
        self,
        services: &Services,
        watch: &RollbackWatch,
        now: OffsetDateTime,
    ) -> Result<WatchOutcome> {
        let Release {
            app_row,
            prev_dep,
            fresh_watch,
            trigger,
            plan: rolled_back_plan,
            details,
            seen,
        } = self;
        let store = services.apps.store();
        let (tenant, app) = (watch.tenant_id, watch.app_node_id);
        // A space over its usage cap starts nothing (card I-8): the issue says so.
        let released = match services.usage.check_cap(tenant, store::Environment::Live) {
            Ok(()) => {
                services
                    .apps
                    .go_live_as(
                        &app_actor_context(tenant, app),
                        &app_row,
                        &prev_dep,
                        ReleaseKind::Rollback,
                        prev_dep.version_id,
                        None,
                        false,
                        Some(details),
                        seen,
                    )
                    .await
            }
            Err(e) => Err(e),
        };
        let e = match released {
            Ok(released) => {
                // Stop the broken deployment's sandbox instance promptly (best-effort).
                stop_broken_instance(services, &fresh_watch).await;
                let plan = IssuePlan {
                    new_deployment: Some(released.deployment.id),
                    ..rolled_back_plan
                };
                let issue_node_id = open_issue_and_link(services, &fresh_watch, &plan).await;
                return Ok(WatchOutcome::RolledBack {
                    to_deployment_id: released.deployment.id,
                    issue_node_id,
                    trigger,
                });
            }
            Err(e) => e,
        };
        // Another tick took the watch (this one stalled after the read above) or resolved it:
        // that tick decides, checked in the release itself (Kimi round 5).
        if let Error::Api(a) = &e
            && a.hint.as_deref() == Some(store::AUTO_ROLLBACK_CLAIM_LOST)
        {
            return Ok(WatchOutcome::Superseded);
        }

        // The rollback did not run. A release or a setting change since the first read
        // explains it: nothing to report.
        match store.get_app(tenant, app).await? {
            Some(a) if a.live_deployment_id == Some(watch.deployment_id) => {
                if !a.settings.auto_rollback.enabled {
                    return Ok(WatchOutcome::Disabled);
                }
            }
            _ => return resolve(&**store, watch, RollbackWatchState::Superseded, now, None).await,
        }
        // A passing failure (a busy switch, the build slots of the workspace, an outage) goes
        // to the caller, which counts the try and backs off, or, past one more watch window,
        // gives up with the `gave_up` issue ([`after_failure`]; Kimi round 13, finding 3).
        if is_transient(&e) {
            return Err(e);
        }
        let message;
        let block = match &e {
            Error::Api(a)
                if a.hint.as_deref()
                    == Some(crate::databases::migrations::ROLLBACK_SCHEMA_CHANGED) =>
            {
                Block::Migration(&[])
            }
            Error::Api(a)
                if a.hint.as_deref()
                    == Some(crate::databases::migrations::ROLLBACK_HISTORY_UNPROVEN) =>
            {
                Block::Unproven
            }
            Error::Api(a) => {
                message = format!("{}: {}", a.code.as_str(), a.message);
                Block::Other(&message)
            }
            _ => Block::Other("the rollback failed on the server"),
        };
        blocked(
            services,
            &fresh_watch,
            trigger,
            block,
            Some(prev_dep.id),
            now,
        )
        .await
    }
}

/// Why Ruum leaves a release live although a signal came.
enum Block<'a> {
    /// The rollback would cross a migration or an in-place restore.
    Migration(&'a [Value]),
    /// Ruum cannot prove that it would not.
    Unproven,
    /// Only a crash or a failed health check.
    LeftLive,
    Other(&'a str),
}

/// Ends the watch without a rollback and opens its issue. The plan of the issue is stored while
/// the watch still watches, so a later try at the issue tells the same story (Kimi round 3,
/// finding 4). The watch is resolved before the issue is opened: a release since the first read
/// superseded it in its own transaction, and then no issue is opened (Kimi finding 10).
async fn blocked(
    services: &Services,
    watch: &RollbackWatch,
    trigger: RollbackTrigger,
    block: Block<'_>,
    target: Option<Uuid>,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    let (state, kind, reason) = match block {
        Block::Migration(crossed) => (
            RollbackWatchState::MigrationBlocked,
            IssueKind::MigrationBlocked {
                crossed,
                migrations_applied: watch.migrations_applied,
            },
            "migration",
        ),
        // The state of a crossed migration, so a later rollback does not go behind it either.
        Block::Unproven => (
            RollbackWatchState::MigrationBlocked,
            IssueKind::HistoryUnproven,
            crate::databases::migrations::ROLLBACK_HISTORY_UNPROVEN,
        ),
        Block::LeftLive => (
            RollbackWatchState::RollbackBlocked,
            IssueKind::LeftLive,
            FAILED_CHECK,
        ),
        Block::Other(reason) => (
            RollbackWatchState::RollbackBlocked,
            IssueKind::RollbackBlocked { reason },
            reason,
        ),
    };
    let mut plan = IssuePlan::new(kind, Some(&trigger), watch);
    plan.restored_from = target;
    plan.store(services, watch).await?;
    if !services
        .apps
        .store()
        .resolve_rollback_watch(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
            state,
            now,
            Some(reason),
            None,
            None,
        )
        .await?
    {
        return Ok(WatchOutcome::Superseded);
    }
    let issue_node_id = open_issue_and_link(services, watch, &plan).await;
    if state == RollbackWatchState::MigrationBlocked {
        Ok(WatchOutcome::MigrationBlocked {
            issue_node_id,
            trigger,
        })
    } else {
        Ok(WatchOutcome::RollbackBlocked {
            issue_node_id,
            trigger,
            reason: reason.into(),
        })
    }
}

/// Where a suggestion points to, and why Ruum does not go back itself. `None` as the block: nothing
/// stands in the way, and only the proof is missing.
async fn suggestion_target(
    services: &Services,
    live: &DeploymentRow,
    enough_before: bool,
) -> Result<(Option<Uuid>, Option<SuggestionBlock>)> {
    let Some(target) = proven_target(&**services.apps.store(), live).await? else {
        return Ok((None, Some(SuggestionBlock::NoProvenRelease)));
    };
    let crossed = target.crossed_migration
        || !services
            .apps
            .rollback_crossed_runs(live.tenant_id, live.app_node_id, &target.deployment)
            .await?
            .is_empty();
    let block = if crossed {
        Some(SuggestionBlock::Migration)
    } else if !enough_before {
        Some(SuggestionBlock::NoDataBefore)
    } else {
        None
    };
    Ok((Some(target.deployment.id), block))
}

/// Suggests to go back (card W-3s): marks the watch, writes `app.rollback_suggested` and opens the
/// issue of the suggestion. At most once per watch, and never while the automatic rollback of the
/// app is off. The watch goes on, so a later proof still takes the release back.
pub async fn suggest(
    services: &Services,
    watch: &RollbackWatch,
    trigger: &RollbackTrigger,
    target: Option<Uuid>,
    blocked_by: Option<SuggestionBlock>,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    if watch.suggested_at.is_some() {
        return Ok(WatchOutcome::StillWatching);
    }
    let mut plan = IssuePlan::new(IssueKind::Suggested { blocked_by }, Some(trigger), watch);
    plan.restored_from = target;
    let value = plan.value()?;
    let marked = services
        .apps
        .store()
        .suggest_rollback(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
            now,
            RollbackSuggestion {
                signal: trigger.signal(),
                target,
                blocked_by,
                plan: &value,
            },
        )
        .await?;
    if marked {
        open_suggestion_issue(services, watch, &plan).await;
    }
    Ok(WatchOutcome::StillWatching)
}

/// Opens the issue of a suggestion while the watch goes on. A failure is logged and never fails the
/// evaluation: the next tick tries again.
async fn open_suggestion_issue(services: &Services, watch: &RollbackWatch, plan: &IssuePlan) {
    let opened = async {
        if let Some(issue) = open_rollback_issue(services, watch, plan).await? {
            services
                .apps
                .store()
                .set_rollback_suggestion_issue(watch.tenant_id, watch.deployment_id, issue)
                .await?;
        }
        Ok::<_, Error>(())
    };
    let failed = match tokio::time::timeout(ISSUE_TIMEOUT, opened).await {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e.to_string(),
        Err(_) => "it took too long".to_string(),
    };
    tracing::warn!(
        target: "ruum::apps",
        tenant = %watch.tenant_id,
        app = %watch.app_node_id,
        deployment = %watch.deployment_id,
        error = %failed,
        "could not open the issue of a suggested rollback; the next tick tries again"
    );
}

/// Ends a watch whose window is over and that has a suggestion: `rollback_blocked` with the reason
/// [`SUGGESTED`]. Its issue is the issue of the suggestion.
async fn end_suggested(
    services: &Services,
    watch: &RollbackWatch,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    let store = services.apps.store();
    // Read again: this tick may just have opened the issue.
    let issue = store
        .get_rollback_watch(watch.tenant_id, watch.deployment_id)
        .await?
        .and_then(|w| w.suggestion_issue_id);
    let plan = IssuePlan::of_suggestion(watch);
    // A release that failed after the suggestion left its own plan.
    plan.store(services, watch).await?;
    if !store
        .resolve_rollback_watch(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
            RollbackWatchState::RollbackBlocked,
            now,
            Some(SUGGESTED),
            issue,
            None,
        )
        .await?
    {
        return Ok(WatchOutcome::Superseded);
    }
    let issue_node_id = match issue {
        Some(id) => Some(id),
        None => open_issue_and_link(services, watch, &plan).await,
    };
    Ok(WatchOutcome::Suggested { issue_node_id })
}

/// Gives up on a watch past [`RELEASE_DEADLINE`] instead of a release: the watch becomes
/// `rollback_blocked` with the `gave_up` issue (when this tick still holds its claim).
async fn give_up_release(
    services: &Services,
    watch: &RollbackWatch,
    fresh_watch: &RollbackWatch,
    trigger: RollbackTrigger,
    now: OffsetDateTime,
) -> Result<WatchOutcome> {
    let store = services.apps.store();
    let reason = format!(
        "the watcher gave up: no rollback within {} minutes after the end of the watch ({} recorded failed tries)",
        RELEASE_DEADLINE.whole_minutes(),
        fresh_watch.attempts
    );
    let plan = IssuePlan::new(
        IssueKind::GaveUp { reason: &reason },
        Some(&trigger),
        fresh_watch,
    );
    plan.store(services, watch).await?;
    if !store
        .resolve_rollback_watch(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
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
    let issue_node_id = open_issue_and_link(services, fresh_watch, &plan).await;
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

/// Moves `watch` to `state` (when it still watches and this tick still holds its claim) and
/// answers the matching outcome: `Superseded` when nothing changed (review of round 3, note 2).
async fn resolve(
    store: &dyn store::AppStore,
    watch: &RollbackWatch,
    state: RollbackWatchState,
    now: OffsetDateTime,
    reason: Option<&str>,
) -> Result<WatchOutcome> {
    let resolved = store
        .resolve_rollback_watch(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
            state,
            now,
            reason,
            None,
            None,
        )
        .await?;
    Ok(match state {
        RollbackWatchState::Passed if resolved => WatchOutcome::Passed,
        _ => WatchOutcome::Superseded,
    })
}

async fn stop_broken_instance(services: &Services, watch: &RollbackWatch) {
    if let Ok(Some(id)) = live_instance(services, watch).await {
        // Never an instance of another deployment, nor one that nobody could check (card LR-4):
        // the sandbox sweeper checks and stops it when the runtime answers again.
        match watched_status(services, watch, id).await {
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", tenant = %watch.tenant_id, app = %watch.app_node_id, error = %e, "could not check the instance of a rolled-back deployment; the sandbox sweeper will stop it");
                return;
            }
        }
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
        restored_from_deployment: Option<Uuid>,
        new_deployment_id: Option<Uuid>,
    },
    MigrationBlocked {
        crossed: &'a [Value],
        migrations_applied: i32,
    },
    /// Ruum cannot prove that no migration ran after the target went live.
    HistoryUnproven,
    /// The app was down, but only visitors' errors take a release back.
    LeftLive,
    RollbackBlocked {
        reason: &'a str,
    },
    /// Ruum left the release live and suggests to go back (card W-3s).
    Suggested {
        blocked_by: Option<SuggestionBlock>,
    },
    /// The watcher could not read the signals or finish its tries before its deadline.
    GaveUp {
        reason: &'a str,
    },
}

/// What the issue of a resolved watch says, stored on the watch (`issue_plan`) before it is
/// resolved, so a later try at a lost issue opens the same issue (Kimi round 3, finding 4).
/// It holds IDs, counts, migration names and the signal summary: never visitor input.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct IssuePlan {
    /// `rolled_back`, `migration_blocked`, `history_unproven`, `left_live`, `rollback_blocked`,
    /// `suggested` or `gave_up`. A server of the release before writes the text of `rollback_blocked` for a
    /// kind it does not know.
    kind: String,
    /// What happened, for the title.
    what: String,
    /// The signal summary.
    signal: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    migrations: Vec<String>,
    #[serde(default)]
    migrations_applied: i32,
    #[serde(default)]
    restored_from: Option<Uuid>,
    #[serde(default)]
    skipped: Vec<Uuid>,
    #[serde(default)]
    new_deployment: Option<Uuid>,
    /// The code of the signal ([`RollbackSignal`]), for `App.release_watch`.
    #[serde(default)]
    signal_code: Option<String>,
}

impl IssuePlan {
    fn new(kind: IssueKind<'_>, trigger: Option<&RollbackTrigger>, watch: &RollbackWatch) -> Self {
        let what = match trigger {
            Some(RollbackTrigger::ErrorRate { .. }) => "high 5xx error rate after publish",
            Some(RollbackTrigger::CrashLoop { .. }) => "live app crashed after publish",
            Some(RollbackTrigger::Unhealthy { .. }) => "live health checks failed after publish",
            None => "signals not read after publish",
        };
        let signal = trigger.map_or_else(
            || "no signal crossed a threshold before the watcher stopped".to_string(),
            RollbackTrigger::summary,
        );
        let mut plan = IssuePlan {
            kind: String::new(),
            what: what.into(),
            signal,
            reason: None,
            migrations: Vec::new(),
            migrations_applied: watch.migrations_applied,
            restored_from: None,
            skipped: Vec::new(),
            new_deployment: None,
            signal_code: trigger.map(|t| t.signal().as_str().to_owned()),
        };
        match kind {
            IssueKind::RolledBack {
                restored_from_deployment,
                new_deployment_id,
            } => {
                plan.kind = "rolled_back".into();
                plan.restored_from = restored_from_deployment;
                plan.new_deployment = new_deployment_id;
            }
            IssueKind::MigrationBlocked {
                crossed,
                migrations_applied,
            } => {
                plan.kind = "migration_blocked".into();
                plan.migrations_applied = migrations_applied;
                plan.migrations = crossed
                    .iter()
                    .filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_owned))
                    .collect();
            }
            IssueKind::HistoryUnproven => {
                plan.kind = "history_unproven".into();
                plan.reason = Some(HISTORY_UNPROVEN_TEXT.into());
            }
            IssueKind::LeftLive => {
                plan.kind = "left_live".into();
                plan.reason = Some(LEFT_LIVE_TEXT.into());
            }
            IssueKind::RollbackBlocked { reason } => {
                plan.kind = "rollback_blocked".into();
                plan.reason = Some(reason.into());
            }
            IssueKind::Suggested { blocked_by } => {
                plan.kind = SUGGESTED.into();
                plan.reason = blocked_by.map(|b| b.as_str().to_owned());
            }
            IssueKind::GaveUp { reason } => {
                plan.kind = "gave_up".into();
                plan.reason = Some(reason.into());
            }
        }
        plan
    }

    /// The stored plan of a resolved watch, or one made from its state (a watch resolved by
    /// an older release, or a plan that could not be read).
    fn of(watch: &RollbackWatch) -> Option<Self> {
        if let Some(plan) = watch
            .issue_plan
            .as_ref()
            .and_then(|v| serde_json::from_value::<IssuePlan>(v.clone()).ok())
        {
            return Some(IssuePlan {
                new_deployment: plan.new_deployment.or(watch.rolled_back_to_id),
                ..plan
            });
        }
        let reason = watch
            .reason
            .as_deref()
            .unwrap_or("the rollback did not complete");
        let kind = match watch.state {
            RollbackWatchState::RolledBack => IssueKind::RolledBack {
                restored_from_deployment: None,
                new_deployment_id: watch.rolled_back_to_id,
            },
            RollbackWatchState::MigrationBlocked => IssueKind::MigrationBlocked {
                crossed: &[],
                migrations_applied: watch.migrations_applied,
            },
            RollbackWatchState::RollbackBlocked if reason.starts_with("the watcher gave up") => {
                IssueKind::GaveUp { reason }
            }
            RollbackWatchState::RollbackBlocked if reason == SUGGESTED => {
                return Some(Self::of_suggestion(watch));
            }
            RollbackWatchState::RollbackBlocked => IssueKind::RollbackBlocked { reason },
            _ => return None,
        };
        let gave_up = matches!(kind, IssueKind::GaveUp { .. });
        let mut plan = IssuePlan::new(kind, None, watch);
        if !gave_up {
            // A signal crossed its threshold; only its kind is known here.
            let (what, signal) = match watch.reason.as_deref() {
                Some("error_rate") => (
                    "high 5xx error rate after publish",
                    "the share of visitors with a server error (5xx) rose (see the app.rolled_back event)",
                ),
                Some("failed_check") => (
                    "live app failed its checks after publish",
                    "the live sandbox crashed or failed its health checks",
                ),
                _ => (
                    "a signal crossed its threshold after publish",
                    "a server-side signal crossed its threshold (see the app's events)",
                ),
            };
            plan.what = what.into();
            plan.signal = signal.into();
        }
        Some(plan)
    }

    /// The plan of the suggestion of `watch`, or one made from its signal (a release that failed
    /// after the suggestion stored its own plan).
    fn of_suggestion(watch: &RollbackWatch) -> Self {
        if let Some(plan) = watch
            .issue_plan
            .as_ref()
            .and_then(|v| serde_json::from_value::<IssuePlan>(v.clone()).ok())
            .filter(|p| p.kind == SUGGESTED)
        {
            return plan;
        }
        let mut plan = IssuePlan::new(IssueKind::Suggested { blocked_by: None }, None, watch);
        plan.signal_code = watch.signal.clone();
        let (what, signal) = match watch.signal.as_deref() {
            Some("error_rate") => (
                "high 5xx error rate after publish",
                "more visitors got a server error (5xx) than before the publish",
            ),
            Some("crashes") => ("live app crashed after publish", "the live sandbox crashed"),
            Some("unhealthy") => (
                "live health checks failed after publish",
                "the live sandbox failed its health checks",
            ),
            _ => (
                "a problem after publish",
                "a server-side signal crossed its threshold",
            ),
        };
        plan.what = what.into();
        plan.signal = signal.into();
        plan
    }

    fn value(&self) -> Result<Value> {
        serde_json::to_value(self).map_err(|e| Error::Internal(format!("the issue plan: {e}")))
    }

    /// Stores the plan on the watch while it still watches and the tick's claim on it holds
    /// (`watch` is the watch as the tick claimed it).
    async fn store(&self, services: &Services, watch: &RollbackWatch) -> Result<()> {
        let value = self.value()?;
        services
            .apps
            .store()
            .set_rollback_watch_plan(
                watch.tenant_id,
                watch.deployment_id,
                watch.claim_token,
                &value,
            )
            .await
    }
}

/// Opens the issue of a resolved watch and links it to the watch. A failure is logged: the
/// watch's state already says what happened, and a later tick tries again
/// ([`retry_missing_issues`]).
async fn open_issue_and_link(
    services: &Services,
    watch: &RollbackWatch,
    plan: &IssuePlan,
) -> Option<NodeId> {
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);
    let issue = match open_rollback_issue(services, watch, plan).await {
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
    plan: &IssuePlan,
) -> Result<Option<NodeId>> {
    let (tenant, app) = (watch.tenant_id, watch.app_node_id);
    let fp = if plan.kind == SUGGESTED {
        suggestion_fingerprint(watch.deployment_id)
    } else {
        rollback_fingerprint(watch.deployment_id)
    };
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
    let signal_summary = plan.signal.clone();
    let what = plan.what.as_str();
    let reason = match plan.reason.as_deref() {
        Some(NO_PROVEN_RELEASE) => {
            "Ruum goes back only to a version that is known to work: one that had no problems in \
             the 15 minutes after its publish, or one that was live for a day without being \
             watched. No such version was live in the 24 hours before this publish."
        }
        Some(reason) => reason,
        None => "not recorded",
    };
    let (title, error_type, severity, body) = match plan.kind.as_str() {
        "rolled_back" => {
            let title = format!("Automatic rollback: {what}");
            let new_live = plan
                .new_deployment
                .map_or_else(|| "not recorded".to_string(), |d| d.to_string());
            let source = match (plan.restored_from, plan.new_deployment) {
                (Some(id), _) => Some(id),
                (None, Some(id)) => services
                    .apps
                    .store()
                    .get_deployment(tenant, app, id)
                    .await?
                    .and_then(|d| d.published_from),
                _ => None,
            };
            let skipped = if plan.skipped.is_empty() {
                String::new()
            } else {
                format!(
                    " Skipped deployments: {}.",
                    plan.skipped
                        .iter()
                        .map(Uuid::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let body = format!(
                "Ruum automatically rolled back deployment `{}` to live release `{}` \
                 (new live deployment `{new_live}`).{skipped}\n\n\
                 Signal: {signal_summary}\n\n\
                 Inspect the deployment logs, fix the issue in a \
                 new preview, and publish again.",
                watch.deployment_id,
                source.map_or_else(|| "unrecorded".into(), |id| id.to_string()),
            );
            (title, "AutoRollback", "high", body)
        }
        "migration_blocked" => {
            let mig_note = if plan.migrations.is_empty() {
                "a migration or an in-place restore".to_string()
            } else {
                format!("database migration(s): {}", plan.migrations.join(", "))
            };
            let title = format!("Automatic rollback skipped (migrations applied): {what}");
            let body = format!(
                "Deployment `{}` crossed the automatic rollback threshold after publish, but Ruum \
                 did **not** roll back automatically because the rollback crosses {mig_note}.\n\n\
                 Signal: {signal_summary}\n\n\
                 Ruum never undoes database migrations automatically. Inspect the deployment logs \
                 and either publish a forward fix or review the target ({}) \
                 and manually roll back with `force: true` (which keeps the current database schema).",
                watch.deployment_id,
                plan.restored_from
                    .map_or_else(|| "unrecorded".into(), |id| id.to_string()),
            );
            (title, "AutoRollbackBlocked", "critical", body)
        }
        "history_unproven" => {
            let title = format!("Automatic rollback skipped (history not known): {what}");
            let body = format!(
                "Deployment `{}` crossed the automatic rollback threshold after publish, but Ruum \
                 did **not** roll back automatically. {reason}\n\n\
                 Signal: {signal_summary}\n\n\
                 If the older version ({}) works with the database as it is now, roll back \
                 manually. Otherwise publish a fix.",
                watch.deployment_id,
                plan.restored_from
                    .map_or_else(|| "unrecorded".into(), |id| id.to_string()),
            );
            (title, "AutoRollbackBlocked", "critical", body)
        }
        "left_live" => {
            let title = format!("The new version has a problem and stays live: {what}");
            let body = format!(
                "Deployment `{}` had a problem at the end of the 15 minutes after its publish. \
                 {reason}\n\n\
                 Signal: {signal_summary}\n\n\
                 Open the app and read the logs of the deployment. If it does not work, roll \
                 back or publish a fix.",
                watch.deployment_id,
            );
            (title, "AutoRollbackBlocked", "high", body)
        }
        SUGGESTED => {
            let title = format!("The new version has a problem; you can go back: {what}");
            let why = match plan.reason.as_deref() {
                Some("migration") => {
                    " The schema of a database of the app changed after the older version was live, \
                     so check first that it works with the database as it is now."
                }
                Some(NO_PROVEN_RELEASE) => {
                    " No version that was live in the 24 hours before this publish is known to work."
                }
                Some("no_data_before") => {
                    " Ruum did not see five people use the app at about the same time in the hour \
                     before the publish, so it cannot tell whether the errors are new."
                }
                _ => "",
            };
            let advice = plan.restored_from.map_or_else(
                || "roll back to a version that works, or publish a fix".to_string(),
                |id| {
                    format!(
                        "roll back (the last version known to work is `{id}`), or publish a fix"
                    )
                },
            );
            let body = format!(
                "Deployment `{}` has a problem since its publish. Ruum left it live, because what \
                 it saw does not prove that the new version is broken for everybody.{why}\n\n\
                 Signal: {signal_summary}\n\n\
                 Open the app and read the logs of the deployment. If it does not work, {advice}.",
                watch.deployment_id,
            );
            (title, "AutoRollbackSuggested", "high", body)
        }
        "gave_up" => {
            let title = "Automatic rollback stopped watching after publish".to_string();
            let body = format!(
                "Ruum could not finish watching deployment `{}` after its publish, so it did not \
                 complete the rollback decision.\n\n\
                 Signal: {signal_summary}\n\
                 Reason: {reason}\n\n\
                 Check the app's logs and health, then roll back or publish a fix manually if \
                 the new release does not work.",
                watch.deployment_id,
            );
            (title, "AutoRollbackBlocked", "high", body)
        }
        _ => {
            let title = "Automatic rollback could not complete after publish".to_string();
            let target = plan
                .restored_from
                .map_or_else(String::new, |id| format!(" to release `{id}`"));
            let body = format!(
                "Deployment `{}` crossed the automatic rollback threshold after publish, but Ruum \
                 could not complete an automatic rollback{target}.\n\n\
                 Signal: {signal_summary}\n\
                 Reason: {reason}\n\n\
                 Inspect the app's bindings, secrets and deployment logs, then roll back or \
                 publish a fix manually.",
                watch.deployment_id,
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
                error_reference: None,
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
        let plan = IssuePlan::new(IssueKind::GaveUp { reason: &reason }, None, watch);
        plan.store(services, watch).await?;
        // A tick whose claim ran out changed nothing: it did not give up (review of round 3,
        // note 2).
        let gave_up = store
            .resolve_rollback_watch(
                watch.tenant_id,
                watch.deployment_id,
                watch.claim_token,
                RollbackWatchState::RollbackBlocked,
                now,
                Some(&reason),
                None,
                None,
            )
            .await?;
        if gave_up {
            // Bounded: a lost issue is tried again on a later tick.
            let _ =
                tokio::time::timeout(ISSUE_TIMEOUT, open_issue_and_link(services, watch, &plan))
                    .await;
        }
        return Ok(gave_up);
    }
    // The store adds the try itself (another replica's failure is never overwritten) and only
    // moves `next_attempt_at` later.
    let delay = (RETRY_DELAY * attempts).min(MAX_RETRY_DELAY);
    store
        .defer_rollback_watch(
            watch.tenant_id,
            watch.deployment_id,
            watch.claim_token,
            now + delay,
        )
        .await?;
    Ok(false)
}

/// What one watch's turn in a tick came to.
enum Checked {
    Outcome(WatchOutcome),
    /// The evaluation failed; the watch backs off, or the watcher gave up on it (`true`).
    Failed {
        gave_up: bool,
    },
    /// The automatic release still ran when the tick stopped waiting for it. Its task records
    /// its end itself (review of round 7, change 1).
    Releasing,
}

/// Evaluates one claimed watch within [`WATCH_TIMEOUT`] and records the result at once: a
/// watch that still watches records the check (`checked_at`, so the next tick takes the watches
/// checked longer ago first), and a failure backs off (or gives up) before the next watch of
/// the tick is done (Kimi round 3, finding 3). Both release the claim.
async fn check_one(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
    now: OffsetDateTime,
) -> Checked {
    check_one_within(services, watch, cfg, now, WATCH_TIMEOUT).await
}

/// [`check_one`] that waits at most `release_wait` (and never past [`WATCH_TIMEOUT`]) for an
/// automatic release.
///
/// A due release runs as a task of its own that also records its end: a failed release counts
/// its try and backs off, or gives up ([`after_failure`]), with the deciding tick's token, which
/// the release handed back. The tick never records a release itself, so a release that runs
/// past the tick's wait and then fails is counted exactly once and the watcher gives up on it
/// like on any other failure (review of round 7, change 1). Before, the tick's fenced writes
/// changed nothing while the release held the claim, and the release was tried again without
/// end. A panic of the release is recorded as a failure (Kimi round 10, finding 2). A release
/// whose end cannot be recorded with that token (the hand-back failed, a panic after the release
/// took the claim) counts nowhere; [`RELEASE_DEADLINE`] still bounds the tries.
async fn check_one_within(
    services: &Services,
    watch: &RollbackWatch,
    cfg: &AutoRollbackConfig,
    now: OffsetDateTime,
    release_wait: Duration,
) -> Checked {
    let deadline = tokio::time::Instant::now() + WATCH_TIMEOUT;
    let decided = match tokio::time::timeout_at(deadline, decide(services, watch, cfg, now)).await {
        Ok(r) => r,
        Err(_) => Err(Error::Internal("the evaluation took too long".into())),
    };
    let outcome = match decided {
        Ok(Decision::Outcome(outcome)) => Ok(outcome),
        Ok(Decision::Release(release)) => {
            let task = {
                let (services, watch) = (services.clone(), watch.clone());
                tokio::spawn(async move {
                    use futures::FutureExt;
                    let ran = std::panic::AssertUnwindSafe(release.run(&services, &watch, now))
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| {
                            Err(Error::Internal("the automatic release panicked".into()))
                        });
                    match ran {
                        Ok(WatchOutcome::Disabled) => {
                            // The setting was turned off before the release took the claim, and
                            // the claim is the tick's again: the check ends it, as for a
                            // `Disabled` decision (review of round 4, note 3).
                            touch(&services, &watch, now).await;
                            Checked::Outcome(WatchOutcome::Disabled)
                        }
                        Ok(outcome) => Checked::Outcome(outcome),
                        // The release took time: the try counts from its end.
                        Err(e) => {
                            record_failure(&services, &watch, &e, crate::now().max(now)).await
                        }
                    }
                })
            };
            let wait_until = deadline.min(tokio::time::Instant::now() + release_wait);
            return match tokio::time::timeout_at(wait_until, task).await {
                Ok(Ok(checked)) => checked,
                Ok(Err(e)) => {
                    // A release task that panicked: its hold runs out, and the watch is due
                    // again then.
                    tracing::warn!(
                        target: "ruum::apps",
                        tenant = %watch.tenant_id,
                        deployment = %watch.deployment_id,
                        error = %e,
                        "the automatic release stopped"
                    );
                    Checked::Failed { gave_up: false }
                }
                Err(_) => {
                    tracing::info!(
                        target: "ruum::apps",
                        tenant = %watch.tenant_id,
                        deployment = %watch.deployment_id,
                        "an automatic release still runs; it records its own end"
                    );
                    Checked::Releasing
                }
            };
        }
        Err(e) => Err(e),
    };
    match outcome {
        Ok(outcome) => {
            // A start check takes the claim with it and ends it with its record.
            let checks = matches!(outcome, WatchOutcome::StillWatching)
                && check::begin(services, watch, now).await;
            if !checks
                && matches!(
                    outcome,
                    WatchOutcome::StillWatching | WatchOutcome::Disabled
                )
            {
                touch(services, watch, now).await;
            }
            Checked::Outcome(outcome)
        }
        Err(e) => record_failure(services, watch, &e, now).await,
    }
}

/// Records the check of a watch that still watches (`checked_at`) and ends the tick's claim.
async fn touch(services: &Services, watch: &RollbackWatch, now: OffsetDateTime) {
    if let Err(e) = services
        .apps
        .store()
        .touch_rollback_watch(watch.tenant_id, watch.deployment_id, watch.claim_token, now)
        .await
    {
        // Only the order of the next tick depends on it; the claim runs out.
        tracing::warn!(
            target: "ruum::apps",
            tenant = %watch.tenant_id,
            deployment = %watch.deployment_id,
            error = %e,
            "could not record the check of an automatic rollback watch"
        );
    }
}

/// Logs a failed evaluation or release and records it ([`after_failure`]).
async fn record_failure(
    services: &Services,
    watch: &RollbackWatch,
    e: &Error,
    now: OffsetDateTime,
) -> Checked {
    tracing::warn!(
        target: "ruum::apps",
        tenant = %watch.tenant_id,
        app = %watch.app_node_id,
        deployment = %watch.deployment_id,
        attempts = watch.attempts.saturating_add(1),
        error = %e,
        "automatic rollback evaluation failed; it is tried again later"
    );
    match after_failure(services, watch, e, now).await {
        Ok(gave_up) => Checked::Failed { gave_up },
        Err(e) => {
            // The claim runs out, and the watch is due again then.
            tracing::warn!(
                target: "ruum::apps",
                tenant = %watch.tenant_id,
                deployment = %watch.deployment_id,
                error = %e,
                "could not record a failed automatic rollback try"
            );
            Checked::Failed { gave_up: false }
        }
    }
}

/// Opens the missing issues of resolved watches (a failed first try; Kimi round 2, finding 6).
/// The store claims each one and moves its next try later (one minute, doubled per try, at most
/// [`MAX_ISSUE_RETRY_DELAY`]), at most [`MAX_ISSUE_RETRIES_PER_TENANT`] of one workspace, so
/// rows that can never get an issue neither take every tick nor keep another workspace's out
/// (Kimi round 3, finding 2). Each try has [`ISSUE_TIMEOUT`]. The issue's fingerprint makes a
/// second try find the first issue instead of a new one.
async fn retry_missing_issues(services: &Services, now: OffsetDateTime) -> Result<usize> {
    use futures::StreamExt;

    let watches = services
        .apps
        .store()
        .claim_rollback_issue_retries(
            now - ISSUE_RETRY_WINDOW,
            now - ISSUE_RETRY_AFTER,
            now,
            MAX_ISSUE_RETRIES_PER_TENANT,
            MAX_ISSUE_RETRIES_PER_TICK,
        )
        .await?;
    let opened = futures::stream::iter(watches)
        .map(|watch| async move {
            let Some(plan) = IssuePlan::of(&watch) else {
                return false;
            };
            matches!(
                tokio::time::timeout(ISSUE_TIMEOUT, open_issue_and_link(services, &watch, &plan))
                    .await,
                Ok(Some(_))
            )
        })
        .buffer_unordered(WATCH_CONCURRENCY)
        .filter(|ok| std::future::ready(*ok))
        .count()
        .await;
    Ok(opened)
}

/// Evaluates the due rollback watches once and prunes expired gateway metric slots. The store
/// claims the watches of this tick ([`WATCH_LEASE`]), at most
/// [`MAX_WATCHES_PER_TENANT_PER_TICK`] of one workspace and [`MAX_WATCHES_PER_TICK`] in all, so
/// another server replica's tick leaves them alone; they are evaluated [`WATCH_CONCURRENCY`] at
/// a time, and each result is recorded at once. Missing issues are opened again.
pub async fn evaluate_once(services: &Services, cfg: &AutoRollbackConfig) -> Result<RollbackRound> {
    use futures::StreamExt;

    // A server that stops begins no round, and waits for the one that runs (card PUBLISH-2).
    let Some(_round) = services.apps.background.begin_round() else {
        return Ok(RollbackRound::default());
    };
    let now = crate::now();
    let watches = services
        .apps
        .store()
        .claim_rollback_watches(
            now,
            now + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await?;
    let checked: Vec<(RollbackWatch, Checked)> = futures::stream::iter(watches)
        .map(|watch| async move {
            // The time when this watch's turn starts: a watch may wait behind slower ones of
            // the tick (Kimi round 13, finding 2).
            let checked = check_one(services, &watch, cfg, crate::now().max(now)).await;
            (watch, checked)
        })
        .buffer_unordered(WATCH_CONCURRENCY)
        .collect()
        .await;
    let mut round = RollbackRound::default();
    for (watch, checked) in checked {
        round.checked += 1;
        match checked {
            Checked::Outcome(WatchOutcome::StillWatching | WatchOutcome::Disabled) => {
                round.still_watching += 1
            }
            Checked::Outcome(WatchOutcome::Passed) => round.passed += 1,
            Checked::Outcome(WatchOutcome::Superseded) => round.superseded += 1,
            Checked::Outcome(WatchOutcome::RolledBack {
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
                    "automatic rollback restored a proven release"
                );
            }
            Checked::Outcome(WatchOutcome::MigrationBlocked { trigger, .. }) => {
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
            Checked::Outcome(WatchOutcome::RollbackBlocked { reason, .. }) => {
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
            Checked::Outcome(WatchOutcome::Suggested { .. }) => {
                round.rollback_blocked += 1;
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %watch.tenant_id,
                    app = %watch.app_node_id,
                    deployment = %watch.deployment_id,
                    "a release with a problem stays live; a person was asked to look"
                );
            }
            Checked::Failed { gave_up } => {
                round.errors += 1;
                if gave_up {
                    round.rollback_blocked += 1;
                }
            }
            // Counted in `checked` only: its task records its end.
            Checked::Releasing => {}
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

/// `App.release_watch` (card W-3s): what the watch of the last publish found. IDs and codes only.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ReleaseWatch {
    pub deployment_id: Uuid,
    pub state: &'static str,
    pub signal: Option<String>,
    pub target_deployment_id: Option<Uuid>,
    pub issue_id: Option<NodeId>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

impl ReleaseWatch {
    /// The view of `watch` while `live` is the live deployment of its app. `None` when it has
    /// nothing to say: it passed, or another version went live since.
    pub(super) fn of(watch: &RollbackWatch, live: Uuid) -> Option<Self> {
        let (state, current) = match watch.state {
            RollbackWatchState::Watching if watch.suggested_at.is_some() => {
                (SUGGESTED, watch.deployment_id)
            }
            RollbackWatchState::RollbackBlocked if watch.reason.as_deref() == Some(SUGGESTED) => {
                (SUGGESTED, watch.deployment_id)
            }
            RollbackWatchState::Watching
            | RollbackWatchState::MigrationBlocked
            | RollbackWatchState::RollbackBlocked => (watch.state.as_str(), watch.deployment_id),
            RollbackWatchState::RolledBack => (watch.state.as_str(), watch.rolled_back_to_id?),
            RollbackWatchState::Passed | RollbackWatchState::Superseded => return None,
        };
        if current != live {
            return None;
        }
        // A watch without a mark that still watches can hold the plan of a release that failed.
        let plan = match (state, IssuePlan::of(watch)) {
            (SUGGESTED, _) => Some(IssuePlan::of_suggestion(watch)),
            ("watching", _) => None,
            (_, plan) => plan,
        };
        let signal = plan
            .as_ref()
            .and_then(|p| p.signal_code.clone())
            // A watch that a server of the release before ended.
            .or_else(|| watch.reason.clone().filter(|r| r == "error_rate"));
        Some(Self {
            deployment_id: watch.deployment_id,
            state,
            signal,
            target_deployment_id: plan.and_then(|p| p.restored_from),
            // The issue of a suggestion never stands for the issue of a later end.
            issue_id: watch
                .issue_node_id
                .or(watch.suggestion_issue_id.filter(|_| state == SUGGESTED)),
            at: watch
                .resolved_at
                .or(watch.suggested_at)
                .unwrap_or(watch.published_at),
        })
    }
}

#[cfg(test)]
mod tests;
