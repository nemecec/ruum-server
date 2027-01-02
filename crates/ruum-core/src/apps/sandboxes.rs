//! Where the instance of a sandbox deployment runs (card G-1b; `docs/STEP3.md` area 4
//! "Gateway"; decision 0006 G points 1 and 3, decision 25).
//!
//! The gateway asks the core's internal route `POST /internal/gateway/v1/upstream`
//! ([`UpstreamQuery`]) where to send a request that passed its access check. The
//! [`SandboxDirectory`] answers from the core's own records only:
//!
//! - **The record decides.** The deployment is read from the store with the query's tenant, app
//!   and deployment ID (every store read filters by the tenant, so a deployment of another
//!   tenant, or a forged ID, is not found). Its environment must be the query's; it must serve
//!   (the live deployment of the app, or a ready preview that has not expired); its manifest's
//!   `runtime` must not be `static`. Otherwise the answer is `not_running`, and nothing starts.
//! - **The key is the deployment and its environment.** The map deployment -> instance holds one
//!   instance per `(tenant, deployment, environment)`, and an instance is only taken when the
//!   driver's own status names exactly that tenant, app, deployment and environment. The driver's
//!   tenant checks (`status`, `wake` and `touch` take the tenant) are the second line.
//! - **Wake and hold.** A running instance is touched (its idle timer restarts) and answered with
//!   the URL that the **locator** gives for it ([`Locator`], set at construction: the Docker
//!   wiring of I-4 builds it on the container and the service port; tests point it at a local
//!   echo server). The locator's answer is used as it is. An instance that scaled to zero is
//!   woken ([`RuntimeDriver::wake`]); a deployment without an instance, or whose instance was
//!   stopped, is started ([`RuntimeDriver::start`]) when the directory has a [`SpecMaker`] (the
//!   deploy wiring of I-4; without it nothing starts). Wakes and starts are coalesced per key:
//!   one runs in the background, and every request in the meantime waits for the same one. A
//!   request waits at most [`WAKE_WAIT`] (below the gateway client's 5 s timeout) and then gets
//!   `starting`; the gateway asks again until its own hold limit.
//! - **A start waits for the health check, like a wake** (card APP-KEYS, backlog P-91). An
//!   instance that runs, has a health check and has no result of it yet
//!   ([`InstanceStatus::warming`]) gets no request: the request waits as for a start, and is
//!   answered `starting` after [`WAKE_WAIT`]. The driver bounds the time without a result (the
//!   start period and the check's own timeout, then the instance is unhealthy and gets requests
//!   as before), and every replica asks the driver, so all of them wait alike.
//! - **An instance that ended starts again** (card SANDBOX-2, RUNTIME-2; design 9.10 "restart on
//!   crash with backoff"). Nothing below the directory restarts an app: the sandbox supervisor
//!   exits with its app, and the pod is never restarted. So the next request replaces an
//!   instance that exited, as one that was stopped. After a crash of the app
//!   ([`is_app_crash`]) the first restart comes at once and the next ones wait longer and longer
//!   ([`RestartPolicy`], in the shared slot, so all replicas agree); until then the answer is
//!   `crashed`. An end that the platform caused (a lost node, a launch that failed) waits a few
//!   seconds at most, answers `starting` and counts as no crash.
//! - **One instance across all server replicas** (card I6-15). The map above is this process's
//!   cache. The store's shared slot of the key ([`AppStore::claim_sandbox_slot`], table
//!   `sandbox_slots`) names the one instance; a start claims the slot first, writes the
//!   instance ID it will use ([`RuntimeDriver::start_as`]) under a lease, starts, and ends the
//!   claim with the instance. A replica that loses the claim uses the winner's instance: it
//!   waits while the winner's lease runs, then takes the slot's instance (woken when it scaled
//!   to zero). An instance is replaced only when the driver says it is stopped or gone, and
//!   only by a claim that names it. A start whose lease ran out (its replica crashed, or the
//!   start was cancelled) has no owner any more: its pending instance, if the driver made any
//!   of it, is stopped before the slot is taken over, so it never runs beside the new one and
//!   a half-made run is never served. A start that ends after another replica took its slot
//!   over stops its own instance. As a last line, the slot keeps the IDs its claims replaced,
//!   and the sweep stops each of them that the driver still lists live
//!   ([`RuntimeDriver::instances_of`]): a stalled start that went on after its takeover, and
//!   whose replica then crashed. An instance the slot never named (the previous release's,
//!   during a rolling deploy) is left alone, except when its deployment no longer serves:
//!   then every live instance of it stops. The slot carries the secret revision of the instance's spec, so every
//!   replica's sweep judges it the same (card W-4). Each driver call still takes the tenant,
//!   and an instance from the slot is used only when the driver's status names exactly the
//!   key's tenant, app, deployment and environment.
//!
//! - **The workspace limit** (card LIM-1, [`crate::apps::limits`]). With
//!   [`SandboxDirectory::with_limit`], a start or a wake first asks the store for a place: a
//!   wake by [`AppStore::admit_sandbox`], a start by [`AppStore::claim_sandbox_slot_within`],
//!   which counts and claims the slot in one transaction (the workspace's other running slots
//!   are counted under its lock), so no other write comes between the place and the claim (Kimi
//!   review of LIM-1, run 24, finding 1). At the limit nothing starts and the answer is
//!   `over_limit`. A running instance that
//!   serves requests moves its slot's time on ([`AppStore::mark_sandbox_active`], at most once
//!   per [`SandboxLimit::refresh`] per process), and the sweep marks a held instance idle when
//!   the driver says it scaled to zero, stopped or ended ([`AppStore::mark_sandbox_idle`]). The
//!   time an admission or a mark gives is the instance's idle time plus one refresh and a
//!   margin, so an instance that scaled to zero without anyone seeing it stops counting soon
//!   after; an instance that still runs never stops counting while requests reach it. When the
//!   store could not be written for so long that the time ended, the instance gets a place again
//!   only when the workspace has a free one; without one, a request is answered all the same, and
//!   an open connection does not keep the instance awake (card LR-2).
//!
//! - **No instance outlives its database password** (card DB-RENEW, [`crate::apps::renewal`]).
//!   With [`SandboxDirectory::with_renewal`], both places that wake (a request here, and the
//!   slot's instance of another replica) stop an instance that is too old and start a new one
//!   instead, and the sweep replaces a running one before its password ends (a request does it
//!   when no sweep came in time; while the store does not answer, nothing is stopped, and no
//!   request is sent to an instance either). Only for an app
//!   with a database binding; while that cannot be read, an old instance is not woken and the
//!   answer is `starting`. The slot's claim names the old instance, so two replicas that find it
//!   too old at the same time still make one new instance.
//!
//! - **An open connection that moves data keeps its app awake** (card LR-2). A request touches the
//!   instance only when it is routed. The gateway therefore reports, about once a minute, the
//!   deployments whose WebSockets and long bodies moved data, and [`SandboxDirectory::active`]
//!   touches the running instance and moves its slot's time on, as a request does. It never starts or wakes
//!   anything. The report can reach any replica, so the shared slot names the instance, not this
//!   process's map; the map then learns it, so this replica's sweep sees it too.
//!
//! - **Whether an app may run is asked of [`RunGate`]** (card TRASHSTOP): the trash, the state of the
//!   app and the usage caps, with the record above. A request asks before anything else, a start asks
//!   again right before the instance is made and once more after it, and the sweep asks for every
//!   instance. So an app in the trash gets no request and no instance, and what a start made while the
//!   app went to the trash stops at once. The sweep also reads the slots of apps in the trash from the
//!   store, so it stops what a server process left that is gone. While the store does not answer, a
//!   request goes on to the running instance for [`KNOWN_FOR`] after the last "yes"; nothing starts,
//!   nothing wakes and nothing stops.
//!
//! - **An always-on app has no way of its own** (card LR-5a, [`crate::apps::keeper`]). The keeper asks
//!   [`SandboxDirectory::look`] what the shared slot's instance does, and starts through the flights,
//!   the slot and the waits that a request uses. The instance keeps its idle timer.
//!
//! - **A start can be kept from visitors until it is healthy** (card W-3f1, [`check`]): the claim of
//!   the slot stays until then, so every request gets `starting`.
//!
//! One additive `RuntimeDriver` method: [`RuntimeDriver::start_as`] (card I6-15). The directory
//! starts only through it, so it needs a driver that honours the chosen ID (Kubernetes, memory);
//! an instance started under another ID is stopped.

use crate::apps::keeper::asks_always_on;
use crate::apps::renewal::{HoldsPassword, MAX_PER_SWEEP, RenewalAges};
use crate::apps::rollback::is_app_crash;
use crate::apps::run_gate::{KNOWN_FOR, Refusal, RunGate};
use crate::apps::store::Environment as RecordEnv;
use crate::apps::store::{
    AppRow, AppStore, DeploymentRow, DeploymentState, RestartPolicy, RetiredSandboxSlot,
    SandboxSlot, SlotClaim, SlotClaimed, StrayReleaseStart,
};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery, UpstreamTold};
use crate::runtime::{
    Environment, ExitStatus, Health, InstanceId, InstanceState, InstanceStatus, RuntimeDriver,
    RuntimeError, WorkloadSpec,
};
use crate::{Error, Result, TenantId};
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

pub(crate) mod check;

/// How long one request waits for a wake or a start before it answers `starting`.
pub const WAKE_WAIT: Duration = Duration::from_secs(4);
/// A wake or a start in the background gives up after this long.
pub const FLIGHT_LIMIT: Duration = Duration::from_secs(60);
/// How long after a release the instance of the replaced deployment may still run while the new one
/// is not healthy (card LR-4). With the driver's 10 s of grace it ends within 70 s.
pub const RELEASE_DRAIN: Duration = Duration::from_secs(60);
/// How long after a release the old instance keeps running while the new one is only `starting`
/// (card LR-4). A pod that starts for so long most likely waits for the room of the old one. Before
/// LR-4 a sweep stopped the old instance 0 to 30 s after the release, 15 s on average, so on a full
/// node the new version does not come later than it did.
pub const RELEASE_START_WAIT: Duration = Duration::from_secs(15);
/// How many retired slots one sweep reads from the store (card LR-4).
pub const RETIRED_PAGE: u32 = 100;
/// How long after its begin a flight still waits for the first result of a health check (backlog
/// P-91). It counts from the begin of the flight, not of the health check: a slow start uses the
/// same time, and a flight that reaches [`FLIGHT_LIMIT`] loses its started instance. The next
/// request goes on waiting, until the driver has a result.
const HEALTH_UNTIL: Duration = Duration::from_secs(FLIGHT_LIMIT.as_secs() - 5);
/// How long a request waits for the records of an app that it may use as last known (card
/// TRASHSTOP): a store that hangs must not take the whole time that the gateway waits.
const KNOWN_WAIT: Duration = Duration::from_secs(2);
/// How often a starting instance is polled.
const POLL: Duration = Duration::from_millis(50);
/// How long a replica's start holds the shared slot (card I6-15) before another replica may
/// take it over: longer than a flight, which ends the start (and gives the slot up) first.
pub const SLOT_LEASE: Duration = Duration::from_secs(FLIGHT_LIMIT.as_secs() + 30);
/// How often a replica that waits for another replica's start reads the shared slot.
const SLOT_POLL: Duration = Duration::from_millis(250);

/// How long a process answers `over_limit` for a key without asking the store again (card
/// LIM-1): a visitor who reloads a refused app costs no lock and no count for this long.
const OVER_LIMIT_CACHE: Duration = Duration::from_secs(3);

/// The shortest time between two tries of the requests of one app to move its slot's running
/// time on, while the store does not answer (cards LIM-1 and LR-2).
const MARK_RETRY: Duration = Duration::from_secs(1);

/// The workspace limit of the directory (card LIM-1, [`SandboxDirectory::with_limit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxLimit {
    /// Sandboxes that run at once in a workspace, when the workspace has no limit of its own.
    pub max: u32,
    /// How long an admission or a mark counts the slot as running: the instance's idle time,
    /// one refresh and a margin.
    pub active_for: Duration,
    /// How often one process moves the time of a running instance on.
    pub refresh: Duration,
}

impl SandboxLimit {
    /// The margin on top of the idle time and one refresh (clocks and slow requests).
    pub const MARGIN: Duration = Duration::from_secs(30);

    /// The limit `max` for instances that scale to zero after `idle` without a request.
    pub fn new(max: u32, idle: Duration) -> Self {
        let refresh = (idle / 3).max(Duration::from_secs(1));
        Self {
            max,
            active_for: idle + refresh + Self::MARGIN,
            refresh,
        }
    }
}

/// Where an instance listens, as the locator gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub host: String,
    pub port: u16,
}

impl Upstream {
    /// `http://<host>:<port>` (an IPv6 address in brackets).
    pub fn url(&self) -> String {
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("http://[{}]:{}", self.host, self.port)
        } else {
            format!("http://{}:{}", self.host, self.port)
        }
    }
}

/// Turns the status of a running instance into the address the gateway connects to.
pub type Locator = Arc<dyn Fn(&InstanceStatus) -> Option<Upstream> + Send + Sync>;

tokio::task_local! {
    /// The pending ID of the claim that this start holds, while its [`SpecMaker`] runs (card
    /// DB-RENEW): the maker of a database password asks whether the claim still stands
    /// ([`claim_stands`]) before it takes the password of the start before.
    static START_CLAIM: Uuid;
}

/// Whether the start that runs in this task still holds the shared slot of its deployment: no
/// other replica took it over. True outside a start of the directory (the start checks of the
/// deploy stages have no slot). A store error says no.
pub(crate) async fn claim_stands(
    store: &dyn AppStore,
    tenant: TenantId,
    deployment: Uuid,
    environment: RecordEnv,
) -> bool {
    let Ok(pending) = START_CLAIM.try_with(|p| *p) else {
        return true;
    };
    match store.sandbox_slot(tenant, deployment, environment).await {
        Ok(slot) => slot.is_some_and(|s| s.pending == Some(pending)),
        Err(e) => {
            tracing::warn!(target: "ruum::apps", %tenant, %deployment, error = %e, "the claim of a start cannot be read; it gets no database password");
            false
        }
    }
}

/// Builds the workload spec of a sandbox deployment, for a start (`None`: it cannot start).
/// Async: the spec of a node22 deployment reads the plan and makes the binding environment of
/// this start ([`crate::apps::AppService::spec_maker`], card I6-13).
pub type SpecMaker =
    Arc<dyn Fn(DeploymentRow) -> BoxFuture<'static, Option<WorkloadSpec>> + Send + Sync>;

/// The secret revision of an app (card W-4, [`crate::apps::AppService::secret_changes`]):
/// read before a spec is made; the sweep stops an instance whose revision is not the current
/// one, so the next request starts it again with the new values. `None`: unknown (a store
/// error), the sweep decides nothing.
pub type SecretChanges =
    Arc<dyn Fn(TenantId, crate::ids::NodeId) -> BoxFuture<'static, Option<i64>> + Send + Sync>;

/// Called when a start of a deployment failed with `image_not_found` (card APP-HEAL,
/// [`crate::apps::AppService::image_lost_hook`]).
pub type ImageLost =
    Arc<dyn Fn(DeploymentRow) -> BoxFuture<'static, ImageLostAnswer> + Send + Sync>;

/// The answer of [`ImageLost`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageLostAnswer {
    /// The platform rebuilds the image: the directory answers `starting` (the gateway's
    /// starting page, which no automatic rollback counts) instead of `not_running`, and starts
    /// nothing for the key during [`HEALING_CACHE`].
    Rebuilding,
    /// No rebuild runs: `not_running`. For this time the directory answers so without a start,
    /// the registry or the store's rebuilds, unless the deployment names another image: the
    /// requests of visitors for an app that cannot start cost next to nothing (Kimi review 2 of
    /// APP-HEAL).
    NotRunning(Duration),
}

/// How long a process answers `starting` for a key whose image is being rebuilt without trying
/// a start again (card APP-HEAL): the gateway asks again and again while it holds a request.
pub const HEALING_CACHE: Duration = Duration::from_secs(5);

/// How long a process answers `not_running` for a deployment whose image is lost and is not
/// rebuilt now (its source is gone, the bound is used, a rebuild failed a short time ago)
/// without asking again (card APP-HEAL).
pub const LOST_IMAGE_CACHE: Duration = Duration::from_secs(60);

/// Whether a manifest runs in a sandbox: a `runtime` that is not `static`.
pub fn is_sandbox(manifest: Option<&Value>) -> bool {
    manifest
        .and_then(|m| m.get("runtime"))
        .and_then(Value::as_str)
        .is_some_and(|r| r != "static")
}

/// Whether a deployment serves: the live deployment of its app, or a ready preview that has not
/// expired (the same rule as the gateway's `deployment` route).
pub fn serving(app: &AppRow, dep: &DeploymentRow, now: time::OffsetDateTime) -> bool {
    match dep.environment {
        RecordEnv::Live => {
            dep.state == DeploymentState::Live && app.live_deployment_id == Some(dep.id)
        }
        RecordEnv::Preview => {
            dep.state == DeploymentState::Ready && dep.expires_at.is_none_or(|t| t > now)
        }
    }
}

/// Whether a run of a deployment may start, or keep running, with a new workload token (card
/// PREV-START, the rule of [`ServingRunTokens`]): a deployment that [`serving`] names, or a
/// preview whose stages run (state `running`) while its stage `start` runs ([`start_runs`]:
/// the pipeline launches it there) and that has an expiry time that has not passed. A preview
/// that failed, was superseded or expired, a preview stuck in `running` (its pipeline stopped:
/// no token once the stage `start` is [`PREVIEW_START_LIMIT`] old, backlog T-308), a preview
/// with no expiry time, and a live deployment that the app no longer names, get no token.
///
/// Only for the tokens of runs. The gateway's route ([`serving`]) and the runtime API's
/// principal (`RuntimeApiService::serving`) still need a ready preview: a preview whose stages
/// run serves no request and reads no binding.
pub fn may_run(app: &AppRow, dep: &DeploymentRow, now: time::OffsetDateTime) -> bool {
    serving(app, dep, now)
        || (dep.environment == RecordEnv::Preview
            && dep.state == DeploymentState::Running
            && dep.expires_at.is_some_and(|t| t > now)
            && start_runs(&dep.stages, now))
}

/// How long after its stage `start` began a preview whose stages run may get run tokens
/// ([`may_run`], backlog T-308): well past the longest start of a preview
/// (`Node22Settings::start_wait`, 120 s) and its check, but bounded, so a preview whose
/// pipeline stopped in `running` (a crashed server process) does not renew tokens until it
/// expires.
pub const PREVIEW_START_LIMIT: Duration = Duration::from_secs(10 * 60);

/// How far ahead of this process's clock the start of a stage may be (another server process
/// wrote it).
const PREVIEW_START_SKEW: Duration = Duration::from_secs(60);

/// Whether the stored stages of a deployment (`AppDeployment.stages`) say that its stage
/// `start` runs and began at most [`PREVIEW_START_LIMIT`] before `now` (and at most
/// [`PREVIEW_START_SKEW`] after it). The pipeline stores the stage as `running` with its
/// `started_at` before it launches the preview's instance. A list without that stage, a stage
/// in another state, or a time that does not parse: no.
pub fn start_runs(stages: &Value, now: time::OffsetDateTime) -> bool {
    let Some(start) = stages
        .as_array()
        .and_then(|l| l.iter().find(|s| s["name"] == "start"))
    else {
        return false;
    };
    if start["state"] != "running" {
        return false;
    }
    let Some(began) = start["started_at"].as_str().and_then(|t| {
        time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
    }) else {
        return false;
    };
    let age_ms = (now - began).whole_milliseconds();
    age_ms >= -(PREVIEW_START_SKEW.as_millis() as i128)
        && age_ms <= PREVIEW_START_LIMIT.as_millis() as i128
}

/// How long the start before a release may get run tokens at most (card PREV-START; card
/// RT-SEC, backlog T-307): the expiry of its record (`AppStore::open_release_start`), well past
/// the start before a release (`Node22Settings::publish_start_wait`, 60 s by default), but
/// bounded, so a record that a stopped server process never ended does not give tokens for
/// long. The release ends the record as soon as the start ends.
pub const RELEASE_START_WINDOW: Duration = Duration::from_secs(10 * 60);

/// How far ahead of this process's clock the ID of a release in progress may be (another server
/// process made it), for [`release_start_compat`].
const RELEASE_START_SKEW: Duration = Duration::from_secs(60);

/// Whether a live identity without a row and without a record of a release start still counts
/// as the start before a release by the age of its ID (card RT-SEC, backlog T-307; the rule of
/// card PREV-START): only while `compat_until` (the store's
/// [`AppStore::release_start_compat_until`]: shortly after the migration that brings the
/// records) is ahead of `now`, and only for a UUIDv7 made at most [`RELEASE_START_WINDOW`]
/// before `now` (at most [`RELEASE_START_SKEW`] after it). A core of the previous release makes
/// such starts without a record during that rolling deploy; after it, a start needs its record.
pub fn release_start_compat(
    compat_until: Option<time::OffsetDateTime>,
    deployment: Uuid,
    now: time::OffsetDateTime,
) -> bool {
    if !compat_until.is_some_and(|until| now < until) {
        return false;
    }
    if deployment.get_version_num() != 7 {
        return false;
    }
    let Some(made) = deployment.get_timestamp() else {
        return false;
    };
    let (secs, nanos) = made.to_unix();
    let made_ms = i128::from(secs) * 1000 + i128::from(nanos / 1_000_000);
    let now_ms = now.unix_timestamp_nanos() / 1_000_000;
    let age_ms = now_ms - made_ms;
    age_ms >= -(RELEASE_START_SKEW.as_millis() as i128)
        && age_ms <= RELEASE_START_WINDOW.as_millis() as i128
}

fn runtime_env(e: AppEnv) -> Environment {
    match e {
        AppEnv::Live => Environment::Live,
        AppEnv::Preview => Environment::Preview,
    }
}

fn record_env_of(e: Environment) -> RecordEnv {
    match e {
        Environment::Live => RecordEnv::Live,
        Environment::Preview => RecordEnv::Preview,
    }
}

fn runtime_env_of(e: RecordEnv) -> Environment {
    match e {
        RecordEnv::Live => Environment::Live,
        RecordEnv::Preview => Environment::Preview,
    }
}

fn record_env(e: AppEnv) -> RecordEnv {
    match e {
        AppEnv::Live => RecordEnv::Live,
        AppEnv::Preview => RecordEnv::Preview,
    }
}

/// Whether the driver's status names exactly the query's tenant, app, deployment and environment.
fn same_identity(st: &InstanceStatus, q: &UpstreamQuery) -> bool {
    st.identity.tenant == q.tenant_id
        && st.identity.app == q.app_id
        && st.identity.deployment == q.deployment_id
        && st.identity.environment == runtime_env(q.environment)
}

/// Whether the driver's status names exactly the key and the app of the deployment record.
fn names_key(st: &InstanceStatus, key: &Key, app: crate::ids::NodeId) -> bool {
    st.identity.tenant == key.0
        && st.identity.app == app
        && st.identity.deployment == key.1
        && st.identity.environment == key.2
}

/// The answer for an instance that ended and is not replaced yet: `crashed` when the app caused
/// the end; `starting` when the platform did (the gateway asks again, and no automatic rollback
/// counts it).
fn ended_answer(exit: ExitStatus) -> UpstreamAnswer {
    if is_app_crash(exit) {
        UpstreamAnswer::Crashed
    } else {
        UpstreamAnswer::Starting
    }
}

type Key = (TenantId, Uuid, Environment);

/// The result of a flight, and the instance it leaves in the slot with its secret revision.
type Outcome = (Flight, Option<(InstanceId, Option<i64>)>);

/// Gives the shared slot up when a start ends without its claim ended (a timeout, a cancel, an
/// unknown outcome): the lease ends now and the pending instance stays, so the next replica
/// asks the driver whether it was made (card I6-15).
struct LeaseGuard {
    store: Arc<dyn AppStore>,
    key: Key,
    token: Uuid,
    armed: bool,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (store, (tenant, deployment, env), token) = (self.store.clone(), self.key, self.token);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Err(e) = store
                    .abandon_sandbox_start(tenant, deployment, record_env_of(env), token)
                    .await
                {
                    tracing::warn!(target: "ruum::apps", error = %e, "could not give up a sandbox slot; its lease runs out");
                }
            });
        }
    }
}

/// The result of a wake or a start.
#[derive(Clone, Debug)]
enum Flight {
    Status(Box<InstanceStatus>),
    NotRunning,
    /// The workspace limit refused the start or the wake (card LIM-1).
    OverLimit,
    /// The image is gone and the platform rebuilds it (card APP-HEAL).
    Healing,
    /// Not now: the next request tries again (card DB-RENEW). Answered `starting`.
    Later,
}

/// The answer of [`Inner::stop_for_renewal`].
enum ForRenewal {
    /// The instance is stopped: a new one starts.
    Stopped,
    /// The instance cannot be stopped now, and serves on.
    Serve,
    /// The instance cannot be stopped, and is past the last age: no request goes to it.
    Wait,
}

type SharedFlight = Shared<BoxFuture<'static, Flight>>;

#[derive(Default)]
struct Slot {
    instance: Option<InstanceId>,
    /// The app's secret revision read before the spec of the instance was asked for (card
    /// W-4; Kimi review of W-4, finding 2): the sweep stops the instance when the revision
    /// moved since. A counter, never a time. `None`: not known.
    secrets_rev: Option<i64>,
    /// Grows by one when a wake or a start ends, so a request that read the slot before does not
    /// start a second instance.
    epoch: u64,
    flight: Option<SharedFlight>,
    /// The app of the deployment, for the sweep's cleanup when the instance is gone.
    app: Option<crate::ids::NodeId>,
    /// When this process last moved the slot's running time on (card LIM-1); `None` when it
    /// has not, or marked the instance idle since.
    marked: Option<tokio::time::Instant>,
    /// When a request last tried to move it on ([`MARK_RETRY`]).
    mark_tried: Option<tokio::time::Instant>,
    /// Until when this process answers `over_limit` for the key without asking the store
    /// ([`OVER_LIMIT_CACHE`]).
    refused_until: Option<tokio::time::Instant>,
    /// Until when this process answers `starting` for the key while its image is rebuilt
    /// ([`HEALING_CACHE`], card APP-HEAL).
    healing_until: Option<tokio::time::Instant>,
    /// Until when this process answers `not_running` for the key while its deployment names
    /// this image, which is lost and not rebuilt now ([`ImageLostAnswer::NotRunning`]).
    lost_until: Option<(tokio::time::Instant, Option<String>)>,
    /// Until when this process starts nothing for the key and answers `starting`: its last
    /// start failed ([`RestartPolicy::platform`], card SANDBOX-2).
    failed_until: Option<tokio::time::Instant>,
    /// Whether the instance holds a database password, as this process last heard (card
    /// DB-RENEW): the sweep asks while the instance is young, so an answer that is missing
    /// later does not keep it running past the end of its password.
    holds: Option<(InstanceId, bool)>,
    /// When the sweep last tried to replace the instance before its password ends (card
    /// DB-RENEW): the ones it tried longest ago come first.
    renew_tried: Option<(InstanceId, tokio::time::Instant)>,
    /// When the sweep first saw that a release replaced the deployment (card LR-4).
    drains_since: Option<tokio::time::Instant>,
    /// The record of the deployment and when the gate last let a request through ([`KNOWN_FOR`],
    /// card TRASHSTOP).
    known: Option<(Arc<DeploymentRow>, tokio::time::Instant)>,
}

/// What the records say of a request ([`SandboxDirectory::record`]).
enum Record {
    Serves(Arc<DeploymentRow>),
    NotRunning,
    /// A usage cap stops the deployment.
    OverLimit,
}

/// What the instance of a deployment does ([`SandboxDirectory::look`], card LR-5a).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The deployment may not run now, or no longer serves.
    MayNotRun,
    /// It starts, wakes or waits for its first health check.
    Starting,
    Running {
        id: InstanceId,
        unhealthy: bool,
    },
    /// No instance runs: there is none, it sleeps, it ended, or no request may go to it any more.
    Down,
}

/// How often instances of always-on apps started and woke in this process, whoever asked (card LR-5a).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlwaysOnRuns {
    pub starts: u64,
    pub wakes: u64,
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Wake(InstanceId),
    Poll(InstanceId),
    /// Replace a running instance before its database password ends (card DB-RENEW): the stop is
    /// part of the flight, so it never joins a flight that would not start the new one.
    Renew(InstanceId),
    /// Use the shared slot's instance, or start one (card I6-15). With the instance that this
    /// process found stopped or gone: the slot may replace it.
    Start(Option<InstanceId>),
}

struct Inner {
    store: Arc<dyn AppStore>,
    /// Whether an app may run now (card TRASHSTOP).
    gate: RunGate,
    driver: Arc<dyn RuntimeDriver>,
    locator: Locator,
    spec: Option<SpecMaker>,
    secret_changes: Option<SecretChanges>,
    wait: Duration,
    lease: Duration,
    /// The workspace limit (card LIM-1); `None`: no limit (tests, a server without it).
    limit: Option<SandboxLimit>,
    /// The rebuild of a lost image (card APP-HEAL); `None`: a lost image is `not_running`.
    image_lost: Option<ImageLost>,
    /// When an instance that ended by itself is replaced (card SANDBOX-2).
    restarts: RestartPolicy,
    /// When an instance with a database password is replaced (card DB-RENEW); `None`: never.
    renewal: Option<(RenewalAges, HoldsPassword)>,
    /// [`RELEASE_DRAIN`] and [`RELEASE_START_WAIT`] (card LR-4).
    drain: (Duration, Duration),
    /// The last retired slot that a sweep read from the store; `None`: from the first (card LR-4).
    retired_after: Mutex<Option<(TenantId, Uuid)>>,
    /// The same for the starts before a release ([`Inner::stop_stray_release_starts`]).
    strays_after: Mutex<Option<(TenantId, Uuid)>>,
    slots: Mutex<HashMap<Key, Slot>>,
    always_on: Mutex<AlwaysOnRuns>,
}

/// The map deployment -> instance of the running sandboxes (see the module docs).
#[derive(Clone)]
pub struct SandboxDirectory {
    inner: Arc<Inner>,
}

impl SandboxDirectory {
    /// A directory over the app records of the store of `gate` and the instances of `driver`.
    pub fn new(gate: RunGate, driver: Arc<dyn RuntimeDriver>, locator: Locator) -> Self {
        Self {
            inner: Arc::new(Inner {
                store: gate.store().clone(),
                gate,
                driver,
                locator,
                spec: None,
                secret_changes: None,
                wait: WAKE_WAIT,
                lease: SLOT_LEASE,
                limit: None,
                image_lost: None,
                restarts: RestartPolicy::default(),
                renewal: None,
                drain: (RELEASE_DRAIN, RELEASE_START_WAIT),
                retired_after: Mutex::new(None),
                strays_after: Mutex::new(None),
                slots: Mutex::new(HashMap::new()),
                always_on: Mutex::default(),
            }),
        }
    }

    fn rebuild(self, f: impl FnOnce(&mut Inner)) -> Self {
        let mut inner = Arc::try_unwrap(self.inner).unwrap_or_else(|_| {
            panic!("SandboxDirectory settings are set before the directory is shared")
        });
        f(&mut inner);
        Self {
            inner: Arc::new(inner),
        }
    }

    /// Lets the directory start a deployment that has no running instance.
    pub fn with_spec_maker(self, spec: SpecMaker) -> Self {
        self.rebuild(|i| i.spec = Some(spec))
    }

    /// Lets the sweep stop instances that started before a change of their app's secrets
    /// (card W-4).
    pub fn with_secret_changes(self, changes: SecretChanges) -> Self {
        self.rebuild(|i| i.secret_changes = Some(changes))
    }

    /// How long one request waits for a wake or a start (default [`WAKE_WAIT`]).
    pub fn with_wait(self, wait: Duration) -> Self {
        self.rebuild(|i| i.wait = wait)
    }

    /// How long a start holds the shared slot (default [`SLOT_LEASE`]; tests).
    pub fn with_lease(self, lease: Duration) -> Self {
        self.rebuild(|i| i.lease = lease)
    }

    /// Applies the workspace limit on running sandboxes (card LIM-1; see the module docs).
    pub fn with_limit(self, limit: SandboxLimit) -> Self {
        self.rebuild(|i| i.limit = Some(limit))
    }

    /// Asks `lost` to rebuild the image of a deployment whose start failed with
    /// `image_not_found` (card APP-HEAL; see [`ImageLost`]).
    pub fn with_image_lost(self, lost: ImageLost) -> Self {
        self.rebuild(|i| i.image_lost = Some(lost))
    }

    /// When an instance that ended by itself is replaced (default [`RestartPolicy::default`];
    /// tests).
    pub fn with_restarts(self, policy: RestartPolicy) -> Self {
        self.rebuild(|i| i.restarts = policy)
    }

    /// Replaces the instances of apps with a database before their password ends (card
    /// DB-RENEW, [`crate::apps::renewal`]).
    pub fn with_renewal(self, ages: RenewalAges, holds: HoldsPassword) -> Self {
        self.rebuild(|i| i.renewal = Some((ages, holds)))
    }

    /// Other times than [`RELEASE_DRAIN`] and [`RELEASE_START_WAIT`] (tests, card LR-4).
    pub fn with_release_drain(self, drain: Duration, start_wait: Duration) -> Self {
        self.rebuild(|i| i.drain = (drain, start_wait))
    }

    /// Records a running instance (the deploy pipeline, after a start). The key comes from the
    /// driver's own status of the instance in `tenant`; an instance of another tenant is not
    /// found.
    ///
    /// The secret revision of its spec is not known here, so with
    /// [`Self::with_secret_changes`] the sweep stops it once the app has secrets (card W-4,
    /// Kimi re-check: conservative); a start through the directory records its revision.
    pub async fn register(&self, tenant: TenantId, instance: InstanceId) -> Result<()> {
        let st = match self.inner.driver.status(tenant, instance).await {
            Ok(st) => st,
            Err(RuntimeError::NotFound { .. }) => return Err(Error::not_found("instance")),
            Err(e) => return Err(Error::Internal(format!("runtime: {}", e.code()))),
        };
        if st.identity.tenant != tenant {
            return Err(Error::not_found("instance"));
        }
        let key = (tenant, st.identity.deployment, st.identity.environment);
        self.inner
            .store
            .put_sandbox_instance(
                tenant,
                st.identity.deployment,
                record_env_of(st.identity.environment),
                instance.0,
                None,
            )
            .await?;
        let mut slots = self.inner.slots.lock().expect("sandbox slots lock");
        let slot = slots.entry(key).or_default();
        slot.instance = Some(instance);
        slot.app = Some(st.identity.app);
        slot.secrets_rev = None;
        slot.epoch += 1;
        Ok(())
    }

    /// Forgets the instance of a deployment in this process (it was removed).
    pub fn forget(&self, tenant: TenantId, deployment: Uuid, environment: Environment) {
        let mut slots = self.inner.slots.lock().expect("sandbox slots lock");
        if let Some(slot) = slots.get_mut(&(tenant, deployment, environment)) {
            slot.instance = None;
            slot.epoch += 1;
        }
    }

    /// Stops the instances of this process whose deployment no longer serves: a live deployment
    /// that a publish or rollback replaced, an expired, superseded or failed preview, an app
    /// that is gone (card I6-13; Kimi I6-13, finding 1); and, with [`Self::with_secret_changes`],
    /// an instance that started before a change of its app's secrets (card W-4). The record decides, as for a request.
    /// With [`Self::with_renewal`], a running instance whose database password ends soon is
    /// replaced in the background (card DB-RENEW), at most [`MAX_PER_SWEEP`] in one sweep: those
    /// not tried yet first, then those tried longest ago, so instances that cannot be stopped
    /// never keep the places from the others.
    /// The count of stopped instances, with those that are being replaced. It sweeps the keys this process holds (instances it
    /// started or took from the shared slot) and, for each, the live instances whose ID the
    /// slot replaced, and every live instance of a deployment that no longer serves (card
    /// I6-15). First it takes up to [`RETIRED_PAGE`] slots of retired deployments from the store
    /// (card LR-4) and of apps in the trash (card TRASHSTOP), so the instances of a server process
    /// that is gone stop too. What the gate refuses ([`RunGate`]: the trash, the state of the app, a
    /// usage cap) stops as well; an error of the gate stops nothing.
    ///
    /// The instance of a deployment that a release replaced stops only when the new one is healthy
    /// or [`RELEASE_DRAIN`] passed ([`Inner::draining`]). After an automatic rollback it stops at
    /// once.
    pub async fn sweep(&self) -> usize {
        type Held = (Key, InstanceId, Option<i64>, Option<crate::ids::NodeId>);
        self.inner.adopt_retired().await;
        let held: Vec<Held> = {
            let slots = self.inner.slots.lock().expect("sandbox slots lock");
            let mut held: Vec<_> = slots
                .iter()
                .filter_map(|(k, s)| {
                    let id = s.instance?;
                    let tried = s.renew_tried.filter(|(i, _)| *i == id).map(|(_, at)| at);
                    Some((tried, (*k, id, s.secrets_rev, s.app)))
                })
                .collect();
            // Then the oldest: an ID begins with its time.
            held.sort_by_key(|(tried, (_, id, _, _))| (*tried, id.0));
            held.into_iter().map(|(_, h)| h).collect()
        };
        let mut stopped = self.inner.stop_stray_release_starts().await;
        let mut renewed = 0;
        for (key, id, rev, known_app) in held {
            let (tenant, deployment, env) = key;
            // The version of the slot's running time, read before the runtime is asked: a mark
            // idle clears only that version (card LIM-1; Kimi re-check: a wake by another
            // replica after this read is kept).
            let seen = match self.inner.limit {
                Some(_) => self
                    .inner
                    .store
                    .sandbox_slot(tenant, deployment, record_env_of(env))
                    .await
                    .ok()
                    .flatten()
                    .and_then(|s| s.activity),
                None => None,
            };
            let (st, gone) = match self.inner.driver.status(tenant, id).await {
                // The slot names an instance of another deployment: this one has none there, and
                // the other one is not touched (card LR-4).
                Ok(st) if !names_key(&st, &key, known_app.unwrap_or(st.identity.app)) => {
                    tracing::warn!(
                        target: "ruum::security",
                        event = "sandbox.identity_mismatch",
                        "the instance of a sandbox slot does not belong to its deployment"
                    );
                    (None, true)
                }
                Ok(st) => (Some(st), false),
                Err(RuntimeError::NotFound { .. }) => (None, true),
                Err(_) => continue,
            };
            let Some(app) = st.as_ref().map(|s| s.identity.app).or(known_app) else {
                // Gone, and its app not known: nothing to clean up by.
                self.inner.drop_instance(&key, id);
                self.inner.clear_shared(&key, id).await;
                continue;
            };
            let identity = crate::runtime::WorkloadIdentity {
                tenant,
                app,
                deployment,
                environment: env,
            };
            let store = &self.inner.store;
            let mut serves = None;
            let keep = match (
                store.get_app(tenant, app).await,
                store.get_deployment(tenant, app, deployment).await,
            ) {
                (Ok(Some(a)), Ok(Some(d))) => {
                    let now = crate::now();
                    let env_matches = d.environment == record_env_of(env);
                    // A preview whose start is checked runs too, but serves nothing yet. An error of
                    // the gate decides nothing.
                    let keep = env_matches
                        && (may_run(&a, &d, now) || self.inner.draining_for(&a, &d, now).await)
                        && !self.inner.refused_now(tenant, app, env).await;
                    serves = (keep && serving(&a, &d, now)).then_some(d);
                    keep
                }
                (Ok(_), Ok(_)) => false,
                // A store error decides nothing: the next sweep tries again.
                _ => true,
            };
            let ended = gone
                || st.as_ref().is_some_and(|s| {
                    matches!(s.state, InstanceState::Stopped | InstanceState::Exited(_))
                });
            if ended
                || st
                    .as_ref()
                    .is_some_and(|s| s.state == InstanceState::ScaledToZero)
            {
                // It no longer counts against the workspace limit (card LIM-1).
                if let Some(seen) = seen {
                    self.inner.mark_idle(&key, id, seen).await;
                }
            }
            if ended {
                // Its replaced instances may still run, and all of them when the deployment no
                // longer serves (Kimi re-checks 3 and 4 of I6-15). The key stays until that
                // cleanup is complete, so the next sweep tries again.
                let (n, complete) = self.inner.reconcile(&key, &identity, !keep).await;
                stopped += n;
                if complete && (gone || !keep) {
                    self.inner.drop_instance(&key, id);
                    self.inner.clear_shared(&key, id).await;
                }
                continue;
            }
            // An instance made with an older secret revision holds old values (card W-4): it
            // stops, and the next request starts it with the new ones.
            // An instance whose revision is not known (registered) stops once the app has
            // secrets. A revision read that fails decides nothing; the next sweep asks again.
            let stale = match (&self.inner.secret_changes, serves.is_some()) {
                (Some(changes), true) => match (changes(tenant, app).await, rev) {
                    (Some(now), Some(made)) => now != made,
                    (Some(now), None) => now > 0,
                    (None, _) => false,
                },
                _ => false,
            };
            let mut replaced = false;
            if !stale
                && renewed < MAX_PER_SWEEP
                && let Some(row) = &serves
                && st
                    .as_ref()
                    .is_some_and(|s| s.state == InstanceState::Running)
                && self.inner.renew_running(key, id, row).await
            {
                replaced = true;
                renewed += 1;
                stopped += 1;
            }
            if keep && !stale {
                // The replacement runs beside this and stops the same old instance: it counts once
                // (backlog LR2-5).
                let n = self.inner.reconcile(&key, &identity, false).await.0;
                stopped += n.saturating_sub(usize::from(replaced));
                continue;
            }
            stopped += self.inner.retire(&key, &identity, id, !keep).await.0;
        }
        stopped
    }

    /// Runs [`Self::sweep`] now and then every `every`, until the server stops (`rounds`).
    pub async fn run_sweeper(self, every: Duration, rounds: super::deployments::runs::Rounds) {
        while let Some(n) = rounds.whole(self.sweep()).await {
            if n > 0 {
                tracing::info!(target: "ruum::apps", stopped = n, "instances of retired deployments stopped");
            }
            if !rounds.pause(every).await {
                return;
            }
        }
    }

    /// The instance a query may use, if any (for tests and operators).
    pub fn instance_of(&self, q: &UpstreamQuery) -> Option<InstanceId> {
        let slots = self.inner.slots.lock().expect("sandbox slots lock");
        slots
            .get(&(q.tenant_id, q.deployment_id, runtime_env(q.environment)))
            .and_then(|s| s.instance)
    }

    /// The deployment record of a query when it may have a sandbox and may run now (see the module
    /// docs).
    async fn record(&self, q: &UpstreamQuery) -> Result<Record> {
        let store = &self.inner.store;
        let Some(app) = store.get_app(q.tenant_id, q.app_id).await? else {
            return Ok(Record::NotRunning);
        };
        let Some(dep) = store
            .get_deployment(q.tenant_id, q.app_id, q.deployment_id)
            .await?
        else {
            return Ok(Record::NotRunning);
        };
        let ok = dep.tenant_id == q.tenant_id
            && dep.app_node_id == q.app_id
            && dep.environment == record_env(q.environment)
            && is_sandbox(dep.manifest.as_ref());
        if !ok {
            return Ok(Record::NotRunning);
        }
        Ok(match self.inner.gate.serves(&app, &dep).await? {
            Ok(()) => Record::Serves(Arc::new(dep)),
            Err(Refusal::OverLimit) => Record::OverLimit,
            Err(Refusal::Trashed | Refusal::Stopped) => Record::NotRunning,
        })
    }

    /// The answer for `q` while the store does not answer (`fault`): the running instance of the
    /// record that was known a moment ago, else the fault. It starts, wakes and writes nothing.
    async fn as_last_known(
        &self,
        q: &UpstreamQuery,
        row: &DeploymentRow,
        fault: Error,
    ) -> Result<UpstreamAnswer> {
        let inner = &self.inner;
        // The caps are in memory, and the end of a preview is in the record.
        if inner.gate.capped(q.tenant_id, record_env(q.environment)) {
            return Ok(UpstreamAnswer::OverLimit);
        }
        if row.expires_at.is_some_and(|t| t <= crate::now()) {
            return Ok(UpstreamAnswer::NotRunning);
        }
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        let Some(id) = inner.current(&key).0 else {
            return Err(fault);
        };
        match inner.driver.status(q.tenant_id, id).await {
            Ok(st)
                if same_identity(&st, q)
                    && st.state == InstanceState::Running
                    && !st.warming
                    && !inner.past_last_age(&key, id, row).await =>
            {
                tracing::warn!(target: "ruum::apps", tenant = %key.0, deployment = %key.1, error = %fault, "the records of an app cannot be read; its running instance goes on as last known");
                inner.touch(q.tenant_id, id).await;
                Ok(inner.address(&st))
            }
            _ => Err(fault),
        }
    }

    /// The gateway saw data on an open connection of `q` (card LR-2, see the module docs): its
    /// running instance stays awake, and its slot goes on counting for the workspace limit. True
    /// when an instance was touched. False, and nothing changes, when the deployment does not
    /// serve, no instance of it runs, its instance is past the last age of its database password,
    /// or its place ran out and the workspace is full: this starts and wakes nothing. An error
    /// means that the store or the runtime did not answer, so the caller tries again.
    ///
    /// Nor does it keep an app awake that may not run now ([`RunGate`]).
    pub async fn active(&self, q: &UpstreamQuery) -> Result<bool> {
        let Record::Serves(row) = self.record(q).await? else {
            return Ok(false);
        };
        let inner = &self.inner;
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        let (_, epoch) = inner.current(&key);
        let Some(slot) = inner
            .store
            .sandbox_slot(q.tenant_id, q.deployment_id, record_env(q.environment))
            .await?
        else {
            return Ok(false);
        };
        let Some(id) = slot.instance.map(InstanceId) else {
            return Ok(false);
        };
        let runtime = |e: RuntimeError| Error::Internal(format!("runtime: {}", e.code()));
        match inner.driver.status(q.tenant_id, id).await {
            Ok(st) if !same_identity(&st, q) => {
                tracing::warn!(
                    target: "ruum::security",
                    event = "sandbox.identity_mismatch",
                    "the instance of a sandbox slot does not belong to its deployment"
                );
                return Ok(false);
            }
            Ok(st) if st.state != InstanceState::Running => return Ok(false),
            Ok(_) => {}
            Err(RuntimeError::NotFound { .. }) => return Ok(false),
            Err(e) => return Err(runtime(e)),
        }
        // No request goes to it any more (card DB-RENEW). When it cannot be stopped, it ends after its
        // idle time, so a report must not keep it awake.
        if inner.past_last_age(&key, id, &row).await {
            return Ok(false);
        }
        // The place first: an instance whose place cannot be recorded is not kept awake, or it would
        // run on when the workspace limit no longer counts it. The shared slot decides, also when
        // this process moved its time on a moment ago: another replica can clear it meanwhile.
        if !inner.holds_place(&key, id).await? {
            // Cleared or replaced since the slot was read, or its place is taken.
            return Ok(false);
        }
        inner.adopt(&key, epoch, id, slot.secrets_rev, q.app_id);
        match inner.driver.touch(q.tenant_id, id).await {
            Ok(()) => Ok(true),
            // It ended since the status; the sweep frees its place.
            Err(RuntimeError::NotFound { .. } | RuntimeError::InvalidState { .. }) => Ok(false),
            Err(e) => Err(runtime(e)),
        }
    }

    /// [`Self::upstream`] with who is at fault when no instance answers (card PUBLISH-2,
    /// RELIABILITY-6). `not_running` is always the platform's: a wake, a start or a status read
    /// failed, or the platform stopped the instance. `crashed` is the app's only when the app
    /// ended its instance itself, by the rule of the rollback watcher
    /// ([`super::rollback::is_app_crash`]); when that cannot be read, nobody is blamed. A release
    /// that never gets healthy is the watcher's own reading, not a count of visitors.
    pub async fn upstream_told(&self, q: &UpstreamQuery) -> Result<UpstreamTold> {
        let answer = self.upstream(q).await?;
        let platform_fault = match answer {
            UpstreamAnswer::NotRunning => true,
            UpstreamAnswer::Crashed => !self.ended_itself(q).await,
            _ => false,
        };
        Ok(UpstreamTold {
            answer,
            platform_fault,
        })
    }

    /// Whether the instance of `q` ended by the app's own doing.
    async fn ended_itself(&self, q: &UpstreamQuery) -> bool {
        let Some(id) = self.instance_of(q) else {
            return false;
        };
        match self.inner.driver.status(q.tenant_id, id).await {
            Ok(st) => {
                matches!(st.state, InstanceState::Exited(e) if super::rollback::is_app_crash(e))
            }
            Err(_) => false,
        }
    }

    /// Where the gateway sends a request of `q` (see the module docs).
    pub async fn upstream(&self, q: &UpstreamQuery) -> Result<UpstreamAnswer> {
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        let known = self.inner.known(&key, q.app_id);
        let record = match known {
            Some(_) => tokio::time::timeout(KNOWN_WAIT, self.record(q))
                .await
                .unwrap_or_else(|_| {
                    Err(Error::Internal(
                        "the app store does not answer in time".into(),
                    ))
                }),
            None => self.record(q).await,
        };
        let row = match (record, known) {
            (Ok(Record::Serves(row)), _) => {
                self.inner.know(&key, Some(row.clone()));
                row
            }
            (Ok(refused), _) => {
                self.inner.know(&key, None);
                return Ok(match refused {
                    Record::OverLimit => UpstreamAnswer::OverLimit,
                    _ => UpstreamAnswer::NotRunning,
                });
            }
            (Err(e @ Error::Api(_)), _) | (Err(e), None) => return Err(e),
            (Err(e), Some(row)) => return self.as_last_known(q, &row, e).await,
        };
        let deadline = tokio::time::Instant::now() + self.inner.wait;
        self.route(q, key, &row, deadline).await
    }

    /// The running instance of `row`, the record of `q` that may run now. It is woken or started when
    /// none runs, and waited for until `deadline`.
    async fn route(
        &self,
        q: &UpstreamQuery,
        key: Key,
        row: &DeploymentRow,
        deadline: tokio::time::Instant,
    ) -> Result<UpstreamAnswer> {
        // At most a few rounds: a round repeats only when a wake or a start ended between the
        // read of the slot and the decision, or gave an instance that is too old.
        for _ in 0..3 {
            let (instance, epoch) = self.inner.current(&key);
            let action = match instance {
                None => Action::Start(None),
                Some(id) => match self.inner.driver.status(q.tenant_id, id).await {
                    Ok(st) if !same_identity(&st, q) => {
                        tracing::warn!(
                            target: "ruum::security",
                            event = "sandbox.identity_mismatch",
                            "a sandbox instance does not belong to its deployment"
                        );
                        self.inner.drop_instance(&key, id);
                        self.inner.clear_shared(&key, id).await;
                        return Ok(UpstreamAnswer::NotRunning);
                    }
                    Ok(st) => match st.state {
                        // No sweep came in time (card DB-RENEW).
                        InstanceState::Running if self.inner.past_last_age(&key, id, row).await => {
                            Action::Renew(id)
                        }
                        InstanceState::Running if st.warming => Action::Poll(id),
                        InstanceState::Running => return Ok(self.inner.ready(q, &st).await),
                        InstanceState::Starting => Action::Poll(id),
                        InstanceState::ScaledToZero => Action::Wake(id),
                        InstanceState::Stopped => Action::Start(Some(id)),
                        // Nothing can start here: reported as before.
                        InstanceState::Exited(_) if self.inner.spec.is_none() => {
                            return Ok(UpstreamAnswer::Crashed);
                        }
                        InstanceState::Exited(exit) => {
                            if !self.inner.may_replace(&key, id, exit).await? {
                                return Ok(ended_answer(exit));
                            }
                            Action::Start(Some(id))
                        }
                    },
                    Err(RuntimeError::NotFound { .. }) => {
                        self.inner.drop_instance(&key, id);
                        Action::Start(Some(id))
                    }
                    Err(e) => return Err(Error::Internal(format!("runtime: {}", e.code()))),
                },
            };
            if matches!(action, Action::Start(_)) && self.inner.spec.is_none() {
                return Ok(UpstreamAnswer::NotRunning);
            }
            // Refused a moment ago (card LIM-1): no lock and no count for every reload.
            if matches!(action, Action::Start(_) | Action::Wake(_)) && self.inner.refused(&key) {
                return Ok(UpstreamAnswer::OverLimit);
            }
            // Its image is being rebuilt (card APP-HEAL): no start until the cache ends.
            if matches!(action, Action::Start(_)) && self.inner.healing(&key) {
                return Ok(UpstreamAnswer::Starting);
            }
            // Its last start failed a moment ago (card SANDBOX-2): no storm of pods.
            if matches!(action, Action::Start(_)) && self.inner.start_failed(&key) {
                return Ok(UpstreamAnswer::Starting);
            }
            // Its image is lost and not rebuilt now: nothing is asked until the cache ends.
            if matches!(action, Action::Start(_) | Action::Wake(_)) && self.inner.lost(&key, row) {
                return Ok(UpstreamAnswer::NotRunning);
            }
            let Some(flight) = self.inner.clone().flight(key, epoch, action, row) else {
                continue;
            };
            let landed = tokio::time::timeout_at(deadline, flight).await;
            // A flight that polled or woke, perhaps for another request, does not ask the age
            // (card DB-RENEW): the next round replaces the instance.
            if let Ok(Flight::Status(st)) = &landed
                && st.state == InstanceState::Running
                && same_identity(st, q)
                && self.inner.past_last_age(&key, st.id, row).await
            {
                continue;
            }
            return Ok(match landed {
                Err(_) => UpstreamAnswer::Starting,
                Ok(Flight::NotRunning) => UpstreamAnswer::NotRunning,
                Ok(Flight::OverLimit) => UpstreamAnswer::OverLimit,
                Ok(Flight::Healing | Flight::Later) => UpstreamAnswer::Starting,
                Ok(Flight::Status(st)) if !same_identity(&st, q) => UpstreamAnswer::NotRunning,
                Ok(Flight::Status(st)) => match st.state {
                    InstanceState::Running if st.warming => UpstreamAnswer::Starting,
                    InstanceState::Running => self.inner.ready(q, &st).await,
                    InstanceState::Starting | InstanceState::ScaledToZero => {
                        UpstreamAnswer::Starting
                    }
                    InstanceState::Exited(exit) => ended_answer(exit),
                    InstanceState::Stopped => UpstreamAnswer::NotRunning,
                },
            });
        }
        Ok(UpstreamAnswer::Starting)
    }

    /// What the instance of `q` does now, by the shared slot and the runtime (card LR-5a). It changes
    /// nothing. An error: the store or the runtime did not answer.
    pub(crate) async fn look(&self, q: &UpstreamQuery) -> Result<Seen> {
        let Record::Serves(row) = self.record(q).await? else {
            return Ok(Seen::MayNotRun);
        };
        let inner = &self.inner;
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        let flying = {
            let slots = inner.slots.lock().expect("sandbox slots lock");
            slots.get(&key).is_some_and(|s| s.flight.is_some())
        };
        if flying {
            return Ok(Seen::Starting);
        }
        let slot = inner
            .store
            .sandbox_slot(q.tenant_id, q.deployment_id, record_env(q.environment))
            .await?;
        let id = match slot {
            Some(s) if s.pending.is_some() && s.lease_live => return Ok(Seen::Starting),
            Some(SandboxSlot {
                instance: Some(id), ..
            }) => InstanceId(id),
            _ => return Ok(Seen::Down),
        };
        let st = match inner.driver.status(q.tenant_id, id).await {
            Ok(st) if !same_identity(&st, q) => {
                tracing::warn!(
                    target: "ruum::security",
                    event = "sandbox.identity_mismatch",
                    "the instance of a sandbox slot does not belong to its deployment"
                );
                return Ok(Seen::Down);
            }
            Ok(st) => st,
            Err(RuntimeError::NotFound { .. }) => return Ok(Seen::Down),
            Err(e) => return Err(Error::Internal(format!("runtime: {}", e.code()))),
        };
        Ok(match st.state {
            InstanceState::Starting => Seen::Starting,
            InstanceState::Running if st.warming => Seen::Starting,
            InstanceState::Running if inner.past_last_age(&key, id, &row).await => Seen::Down,
            InstanceState::Running => Seen::Running {
                id,
                unhealthy: st.health == Health::Unhealthy,
            },
            InstanceState::ScaledToZero | InstanceState::Stopped | InstanceState::Exited(_) => {
                Seen::Down
            }
        })
    }

    /// Starts or wakes the instance of `q` as a request does, and waits until that ended (card LR-5a).
    /// The rule is asked first: `not_running` when the app may not run any more.
    pub(crate) async fn start_now(&self, q: &UpstreamQuery) -> Result<UpstreamAnswer> {
        let Record::Serves(row) = self.record(q).await? else {
            return Ok(UpstreamAnswer::NotRunning);
        };
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        // A little longer than a flight, so its own limit ends it first.
        let deadline = tokio::time::Instant::now() + FLIGHT_LIMIT + Duration::from_secs(5);
        self.route(q, key, &row, deadline).await
    }

    /// Whether the image of `q` is being rebuilt ([`HEALING_CACHE`]).
    pub(crate) fn image_heals(&self, q: &UpstreamQuery) -> bool {
        self.inner
            .healing(&(q.tenant_id, q.deployment_id, runtime_env(q.environment)))
    }

    /// The starts and wakes of always-on apps in this process.
    pub fn always_on_runs(&self) -> AlwaysOnRuns {
        *self.inner.always_on.lock().expect("always-on runs lock")
    }

    pub(crate) fn gate(&self) -> &RunGate {
        &self.inner.gate
    }

    /// Stops the instance `id` of `q`, so that [`Self::start_now`] makes a new one. False when the
    /// runtime did not stop it.
    pub(crate) async fn stop_unhealthy(&self, q: &UpstreamQuery, id: InstanceId) -> bool {
        match self.inner.driver.stop(q.tenant_id, id).await {
            Ok(()) | Err(RuntimeError::NotFound { .. }) => true,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop an unhealthy always-on app; it is tried again after its wait");
                false
            }
        }
    }

    pub(crate) fn restarts(&self) -> RestartPolicy {
        self.inner.restarts
    }
}

impl Inner {
    fn current(&self, key: &Key) -> (Option<InstanceId>, u64) {
        let slots = self.slots.lock().expect("sandbox slots lock");
        slots
            .get(key)
            .map(|s| (s.instance, s.epoch))
            .unwrap_or((None, 0))
    }

    /// Whether the instance `id` of the key, which ended by itself, may be replaced now (card
    /// SANDBOX-2, [`AppStore::admit_sandbox_restart`]).
    async fn may_replace(&self, key: &Key, id: InstanceId, exit: ExitStatus) -> Result<bool> {
        let crash = is_app_crash(exit);
        let go = self
            .store
            .admit_sandbox_restart(
                key.0,
                key.1,
                record_env_of(key.2),
                id.0,
                crash,
                self.restarts,
            )
            .await?;
        if go {
            tracing::info!(target: "ruum::apps", tenant = %key.0, deployment = %key.1, crash, "a sandbox instance that ended is replaced");
        }
        Ok(go)
    }

    /// Whether the instance `id` holds a database password (card DB-RENEW): asked now, else as
    /// this process last heard. `None`: never heard.
    async fn holds_password(
        &self,
        holds: &HoldsPassword,
        key: &Key,
        id: InstanceId,
        row: &DeploymentRow,
    ) -> Option<bool> {
        let now = holds(key.0, row.app_node_id, key.1, record_env_of(key.2)).await;
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        let slot = slots.entry(*key).or_default();
        if let Some(now) = now {
            slot.holds = Some((id, now));
        }
        slot.holds.filter(|(i, _)| *i == id).map(|(_, h)| h)
    }

    /// Whether the instance `id` holds a database password, as this process last heard.
    fn heard(&self, key: &Key, id: InstanceId) -> Option<bool> {
        let slots = self.slots.lock().expect("sandbox slots lock");
        let (of, holds) = slots.get(key)?.holds?;
        (of == id).then_some(holds)
    }

    /// Whether the instance `id` that scaled to zero is too old to be woken, since its database
    /// password ends (card DB-RENEW). `None`: not known, so it is not woken now.
    async fn too_old_to_wake(
        &self,
        key: &Key,
        id: InstanceId,
        row: &DeploymentRow,
    ) -> Option<bool> {
        match &self.renewal {
            Some((ages, holds)) if self.spec.is_some() && ages.wake_due(id, crate::now()) => {
                self.holds_password(holds, key, id, row).await
            }
            _ => Some(false),
        }
    }

    /// Whether the running instance `id` is past the last age of a replacement and may hold a
    /// database password: not known counts as yes (card DB-RENEW).
    async fn past_last_age(&self, key: &Key, id: InstanceId, row: &DeploymentRow) -> bool {
        match &self.renewal {
            Some((ages, holds)) if self.spec.is_some() && ages.last_due(id, crate::now()) => {
                // Each request of an old app without a database comes here: the answer that the
                // sweep hears again and again is enough for those.
                self.heard(key, id) != Some(false)
                    && self.holds_password(holds, key, id, row).await != Some(false)
            }
            _ => false,
        }
    }

    /// Stops a running instance that is replaced before its database password ends (card
    /// DB-RENEW). While the runtime cannot stop it, it serves until the last age.
    async fn stop_for_renewal(&self, tenant: TenantId, id: InstanceId) -> ForRenewal {
        if self.stop_expiring(tenant, id).await {
            return ForRenewal::Stopped;
        }
        match &self.renewal {
            Some((ages, _)) if ages.last_due(id, crate::now()) => ForRenewal::Wait,
            _ => ForRenewal::Serve,
        }
    }

    /// Replaces the running instance `id` when its database password ends soon (card DB-RENEW), in
    /// the background: the key's flight stops it and starts a new one, so the requests of now
    /// wait for the same start. False when it is not due, or when another flight of the key runs
    /// (the next sweep tries again, as after a stop that fails).
    async fn renew_running(
        self: &Arc<Self>,
        key: Key,
        id: InstanceId,
        row: &DeploymentRow,
    ) -> bool {
        let Some((ages, holds)) = &self.renewal else {
            return false;
        };
        if self.spec.is_none() {
            return false;
        }
        if !ages.run_due(id, crate::now()) {
            // Asked once while there is time.
            if self.heard(&key, id).is_none() {
                self.holds_password(holds, &key, id, row).await;
            }
            return false;
        }
        match self.holds_password(holds, &key, id, row).await {
            Some(true) => {}
            Some(false) => return false,
            // Never heard, and no time left to ask again: as if it holds one.
            None if ages.last_due(id, crate::now()) => {}
            None => {
                tracing::warn!(target: "ruum::apps", tenant = %key.0, deployment = %key.1, "it is not known whether an old instance holds a database password; the next sweep asks again");
                return false;
            }
        }
        let epoch = {
            let mut slots = self.slots.lock().expect("sandbox slots lock");
            match slots.get_mut(&key) {
                Some(slot) if slot.instance == Some(id) && slot.flight.is_none() => {
                    slot.renew_tried = Some((id, tokio::time::Instant::now()));
                    slot.epoch
                }
                // Replaced since the sweep read the map, or woken, polled or replaced now.
                _ => return false,
            }
        };
        // A flight that began since then runs instead; this one's result is for its requests.
        let _flight = self.clone().flight(key, epoch, Action::Renew(id), row);
        true
    }

    /// Stops an instance whose database password ends (card DB-RENEW). False when the stop
    /// failed.
    async fn stop_expiring(&self, tenant: TenantId, id: InstanceId) -> bool {
        tracing::info!(target: "ruum::apps", %tenant, "an instance is replaced before its database password ends");
        match self.driver.stop(tenant, id).await {
            Ok(()) | Err(RuntimeError::NotFound { .. }) => true,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop an instance whose database password ends");
                false
            }
        }
    }

    /// Stops the live instances of the key's deployment that the shared slot replaced (card
    /// I6-15; Kimi re-checks 2 and 3): the IDs in its `retired` list that it names neither as
    /// its instance nor as its pending start. Such an instance is stale: a start that stalled
    /// past its lease went on after its takeover, and its replica then crashed or could not
    /// stop it. An instance the slot never named (one of a release before I6-15, during a
    /// rolling deploy) is left alone. With `all` (the deployment no longer serves), every live
    /// instance of the deployment stops. The count of stopped instances, and whether the
    /// cleanup is complete (the list and the slot were read and every stop succeeded).
    async fn reconcile(
        &self,
        key: &Key,
        identity: &crate::runtime::WorkloadIdentity,
        all: bool,
    ) -> (usize, bool) {
        let (tenant, deployment, env) = *key;
        if identity.tenant != tenant
            || identity.deployment != deployment
            || identity.environment != env
        {
            return (0, false);
        }
        let listed = match self.driver.instances_of(identity).await {
            Ok(l) => l,
            Err(e) => {
                tracing::debug!(target: "ruum::apps", code = e.code(), "the runtime does not list the instances of a deployment");
                return (0, false);
            }
        };
        if listed.is_empty() {
            return (0, true);
        }
        let stale: Vec<InstanceId> = if all {
            listed
        } else {
            let slot = match self
                .store
                .sandbox_slot(tenant, deployment, record_env_of(env))
                .await
            {
                Ok(Some(slot)) => slot,
                // No slot: it replaced nothing.
                Ok(None) => return (0, true),
                // A store error decides nothing.
                Err(_) => return (0, false),
            };
            listed
                .into_iter()
                .filter(|id| {
                    slot.retired.contains(&id.0)
                        && slot.instance != Some(id.0)
                        && slot.pending != Some(id.0)
                })
                .collect()
        };
        let (mut stopped, mut complete) = (0, true);
        for id in stale {
            tracing::warn!(target: "ruum::apps", "a stale instance of a sandbox deployment is stopped (card I6-15)");
            match self.driver.stop(tenant, id).await {
                Ok(()) => stopped += 1,
                Err(e) => {
                    complete = false;
                    tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop a stale sandbox instance; the next sweep tries again")
                }
            }
        }
        (stopped, complete)
    }

    /// Stops `id`, then the other instances that [`Self::reconcile`] names (`all`: the deployment no
    /// longer serves; otherwise those that a start after a secret change replaced). The key and the
    /// slot keep the instance until all of that is done, so the next sweep tries again. The count
    /// of stopped instances, and whether all is done.
    async fn retire(
        &self,
        key: &Key,
        identity: &crate::runtime::WorkloadIdentity,
        id: InstanceId,
        all: bool,
    ) -> (usize, bool) {
        if let Err(e) = self.driver.stop(key.0, id).await {
            tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop the instance of a retired deployment; the next sweep tries again");
            return (0, false);
        }
        let (n, complete) = self.reconcile(key, identity, all).await;
        if complete {
            self.drop_instance(key, id);
            self.clear_shared(key, id).await;
        }
        (n + 1, complete)
    }

    /// Takes the next [`RETIRED_PAGE`] slots of retired deployments from the store into the map,
    /// where the sweep finds them (card LR-4, backlog I613-12): the process that started their
    /// instances may be gone. It goes on after the last slot it read, so slots whose stop always
    /// fails never hide the next ones. A store error adds nothing. What a start left whose process
    /// is gone stops here ([`Self::end_abandoned`]).
    async fn adopt_retired(&self) {
        let after = *self.retired_after.lock().expect("retired slots lock");
        let page = match self
            .store
            .retired_sandbox_slots(after, crate::now(), RETIRED_PAGE)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", error = %e, "could not read the slots of retired deployments");
                return;
            }
        };
        *self.retired_after.lock().expect("retired slots lock") = page
            .last()
            .filter(|_| page.len() >= RETIRED_PAGE as usize)
            .map(RetiredSandboxSlot::key);
        for s in page {
            let key = (s.tenant_id, s.deployment_id, runtime_env_of(s.environment));
            let epoch = self.current(&key).1;
            let id = InstanceId(s.instance_id);
            if s.pending {
                self.end_abandoned(&key, id, s.app_node_id).await;
            } else {
                self.adopt(&key, epoch, id, s.secrets_rev, s.app_node_id);
            }
        }
    }

    /// Stops what the starts before a release left ([`AppStore::stray_release_starts`]): their
    /// deployment has no row, so no slot names the instance. The record of one that expired ends once
    /// nothing of it runs, and not before a start under way can have made its instance (the lease of a
    /// start); until then the next sweep looks again. The count of stopped instances.
    async fn stop_stray_release_starts(&self) -> usize {
        let after = *self.strays_after.lock().expect("stray starts lock");
        let now = crate::now();
        let page = match self
            .store
            .stray_release_starts(after, now, RETIRED_PAGE)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", error = %e, "could not read the starts before a release");
                return 0;
            }
        };
        *self.strays_after.lock().expect("stray starts lock") = page
            .last()
            .filter(|_| page.len() == RETIRED_PAGE as usize)
            .map(StrayReleaseStart::key);
        let mut stopped = 0;
        for s in page {
            let (n, complete) = self.stop_stray_release_start(&s).await;
            stopped += n;
            if complete
                && s.until + self.lease <= now
                && let Err(e) = self
                    .store
                    .end_release_start(s.tenant_id, s.deployment_id)
                    .await
            {
                tracing::warn!(target: "ruum::apps", error = %e, "could not end the record of a release start; the next sweep tries again");
            }
        }
        stopped
    }

    /// The count of stopped instances of one start, and whether nothing of it runs any more.
    async fn stop_stray_release_start(&self, s: &StrayReleaseStart) -> (usize, bool) {
        let identity = crate::runtime::WorkloadIdentity {
            tenant: s.tenant_id,
            app: s.app_node_id,
            deployment: s.deployment_id,
            environment: Environment::Live,
        };
        let listed = match self.driver.instances_of(&identity).await {
            Ok(l) => l,
            Err(e) => {
                tracing::debug!(target: "ruum::apps", code = e.code(), "the runtime does not list the instances of a deployment");
                return (0, false);
            }
        };
        // The release can write its deployment at any time, and what serves starts after that. So
        // only what was listed while the deployment has no row yet is of the start before it.
        match self
            .store
            .get_deployment(s.tenant_id, s.app_node_id, s.deployment_id)
            .await
        {
            Ok(None) => {}
            Ok(Some(_)) | Err(_) => return (0, false),
        }
        let (mut stopped, mut complete) = (0, true);
        for id in listed {
            match self.driver.stop(s.tenant_id, id).await {
                Ok(()) => stopped += 1,
                Err(RuntimeError::NotFound { .. }) => {}
                Err(e) => {
                    complete = false;
                    tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop the instance of a start before a release; the next sweep tries again");
                }
            }
        }
        (stopped, complete)
    }

    /// [`Self::draining`] for a deployment of `app`: only one that a publish or a person's
    /// rollback replaced. The one that an automatic rollback replaced is broken (`rolled_back`).
    /// At most [`RELEASE_DRAIN`] from the first time that this process asked: each further release
    /// has a later time.
    async fn draining_for(
        &self,
        app: &AppRow,
        dep: &DeploymentRow,
        now: time::OffsetDateTime,
    ) -> bool {
        if dep.environment != RecordEnv::Live || dep.state != DeploymentState::Superseded {
            return false;
        }
        let Some(live) = app.live_deployment_id else {
            return false;
        };
        match self
            .store
            .get_deployment(app.tenant_id, app.node_id, live)
            .await
        {
            Ok(Some(live)) => {
                let key = (dep.tenant_id, dep.id, Environment::Live);
                let since = {
                    let mut slots = self.slots.lock().expect("sandbox slots lock");
                    let slot = slots.entry(key).or_default();
                    *slot
                        .drains_since
                        .get_or_insert_with(tokio::time::Instant::now)
                };
                since.elapsed() < self.drain.0 && self.draining(&live, now).await
            }
            Ok(None) => false,
            // A store error stops nothing.
            Err(_) => true,
        }
    }

    /// Whether the instance that the release of `live` replaced still runs on (card LR-4): until
    /// the new instance is healthy, but at most [`RELEASE_DRAIN`] after the release, and at most
    /// [`RELEASE_START_WAIT`] while the new one is only starting: on a node without room for two
    /// it waits for the old one's place.
    async fn draining(&self, live: &DeploymentRow, now: time::OffsetDateTime) -> bool {
        let (drain, start_wait) = self.drain;
        let Some(published) = live.published_at else {
            return false;
        };
        let age = now - published;
        if age >= drain || !is_sandbox(live.manifest.as_ref()) {
            return false;
        }
        let key: Key = (live.tenant_id, live.id, Environment::Live);
        let slot = match self
            .store
            .sandbox_slot(live.tenant_id, live.id, RecordEnv::Live)
            .await
        {
            Ok(slot) => slot,
            Err(_) => return true,
        };
        let Some(id) = slot.and_then(|s| s.instance.or(s.pending)) else {
            return true;
        };
        match self.driver.status(live.tenant_id, InstanceId(id)).await {
            Ok(st) if names_key(&st, &key, live.app_node_id) => match st.state {
                InstanceState::Running => st.warming || st.health == Health::Unhealthy,
                InstanceState::Starting => age < start_wait,
                _ => true,
            },
            _ => true,
        }
    }

    /// Hands a released app over from the instance of `old` to one of `live` (card LR-4): starts
    /// the new one when the old one runs (an app that sleeps stays asleep), and stops the old one
    /// when it is no longer [`Self::draining`]. In a full workspace the old one stops first, and
    /// the new one takes its place. What this leaves undone (an error, the end of the process) the
    /// sweep of any server process does.
    ///
    /// `old` never serves again: a rollback to it makes a new deployment.
    async fn hand_over(self: Arc<Self>, old: Uuid, live: DeploymentRow) {
        let (tenant, app) = (live.tenant_id, live.app_node_id);
        let key: Key = (tenant, old, Environment::Live);
        let id = loop {
            let Ok(Some(slot)) = self.store.sandbox_slot(tenant, old, RecordEnv::Live).await else {
                return;
            };
            match slot.instance {
                Some(id) => break InstanceId(id),
                // It still starts: the lease bounds that.
                None if slot.pending.is_some() && slot.lease_live => {
                    tokio::time::sleep(SLOT_POLL).await;
                }
                None => return,
            }
        };
        match self.driver.status(tenant, id).await {
            Ok(st)
                if names_key(&st, &key, app)
                    && matches!(st.state, InstanceState::Running | InstanceState::Starting) => {}
            _ => return,
        }
        let mut start = self.start_released(&live).await;
        let mut full = false;
        while !full && self.draining(&live, crate::now()).await {
            tokio::time::sleep(SLOT_POLL).await;
            if let Some(out) = start.as_ref().and_then(|f| f.clone().now_or_never()) {
                full = matches!(out, Flight::OverLimit);
                start = None;
            }
        }
        let identity = crate::runtime::WorkloadIdentity {
            tenant,
            app,
            deployment: old,
            environment: Environment::Live,
        };
        let (_, complete) = self.retire(&key, &identity, id, true).await;
        if full && complete {
            self.start_released(&live).await;
        }
    }

    /// Starts the instance of the new live deployment `row` in the background, as its first request
    /// does. `None` when it is live no more, a usage cap stops the space, or nothing starts here.
    async fn start_released(self: &Arc<Self>, row: &DeploymentRow) -> Option<SharedFlight> {
        if self.spec.is_none() || !is_sandbox(row.manifest.as_ref()) {
            return None;
        }
        match self.store.get_app(row.tenant_id, row.app_node_id).await {
            Ok(Some(a)) if a.live_deployment_id == Some(row.id) => {}
            _ => return None,
        }
        // The space can reach its cap after the check of the publish, and the app can go to the trash.
        let ask = self
            .gate
            .ask(row.tenant_id, row.app_node_id, RecordEnv::Live);
        if !matches!(ask.await, Ok(Ok(()))) {
            return None;
        }
        let key: Key = (row.tenant_id, row.id, Environment::Live);
        let (held, epoch) = self.current(&key);
        match held {
            // A request was here first.
            Some(_) => None,
            None => self.clone().flight(key, epoch, Action::Start(None), row),
        }
    }

    /// Clears the shared slot when it still names `id` (card I6-15). A store error leaves it:
    /// the next replica finds the instance stopped or gone and replaces it.
    async fn clear_shared(&self, key: &Key, id: InstanceId) {
        if let Err(e) = self
            .store
            .clear_sandbox_instance(key.0, key.1, record_env_of(key.2), id.0)
            .await
        {
            tracing::warn!(target: "ruum::apps", error = %e, "could not clear a sandbox slot");
        }
    }

    /// Moves the running time of the key's slot on for its instance `id` (card LIM-1), unless the
    /// store did so for this process within the refresh time. False when the slot names another
    /// instance or none, or when its time ran out and the workspace has no free place. Only an answer of the store counts: a write that failed, was given up or
    /// still runs in another call holds nothing back (card LR-2).
    async fn mark_active(&self, key: &Key, id: InstanceId) -> Result<bool> {
        let Some(limit) = self.limit else {
            return Ok(true);
        };
        if self.marked_within(key, limit.refresh) {
            return Ok(true);
        }
        let now = tokio::time::Instant::now();
        let (tenant, deployment, env) = (key.0, key.1, record_env_of(key.2));
        let done = self
            .store
            .mark_sandbox_active(tenant, deployment, env, id.0, limit.max, limit.active_for)
            .await?;
        match done {
            Some(crate::apps::store::Admission::Admitted) => {
                self.set_marked(key, Some(now));
                Ok(true)
            }
            Some(crate::apps::store::Admission::Full { limit }) => {
                tracing::info!(target: "ruum::apps", %tenant, %deployment, limit, "a running sandbox lost its place in a full workspace");
                Ok(false)
            }
            None => Ok(false),
        }
    }

    /// [`Self::mark_active`] for a report (card REVIEW-46): within the refresh time it reads the shared
    /// slot instead of writing it. Another replica may have cleared or replaced the instance since the
    /// mark of this process. A slot without a running time is marked again, and the store decides.
    async fn holds_place(&self, key: &Key, id: InstanceId) -> Result<bool> {
        let recent = self
            .limit
            .is_some_and(|limit| self.marked_within(key, limit.refresh));
        if recent {
            let (tenant, deployment, env) = (key.0, key.1, record_env_of(key.2));
            let slot = self.store.sandbox_slot(tenant, deployment, env).await?;
            if !slot
                .as_ref()
                .is_some_and(|s| s.instance == Some(id.0) && s.activity.is_some())
            {
                self.set_marked(key, None);
            }
        }
        self.mark_active(key, id).await
    }

    /// [`Self::mark_active`] for a request, which is answered all the same: at most one try in
    /// [`MARK_RETRY`], so the requests of a busy app do not all wait for one slow write.
    async fn mark_requested(&self, key: &Key, id: InstanceId) {
        let Some(limit) = self.limit else {
            return;
        };
        if self.marked_within(key, limit.refresh) {
            return;
        }
        let now = tokio::time::Instant::now();
        {
            let mut slots = self.slots.lock().expect("sandbox slots lock");
            let tried = &mut slots.entry(*key).or_default().mark_tried;
            if tried.is_some_and(|t| now.duration_since(t) < MARK_RETRY.min(limit.refresh)) {
                return;
            }
            *tried = Some(now);
        }
        if let Err(e) = self.mark_active(key, id).await {
            tracing::warn!(target: "ruum::apps", error = %e, "could not move the running time of a sandbox slot on");
        }
    }

    /// Whether the store moved the running time of the key's slot on for this process within
    /// `refresh`.
    fn marked_within(&self, key: &Key, refresh: Duration) -> bool {
        let slots = self.slots.lock().expect("sandbox slots lock");
        let marked = slots.get(key).and_then(|s| s.marked);
        marked.is_some_and(|t| t.elapsed() < refresh)
    }

    /// Marks the key's instance `id` idle in the shared slot (card LIM-1): it scaled to zero,
    /// stopped or ended. Only the version `seen` of its running time is cleared.
    async fn mark_idle(&self, key: &Key, id: InstanceId, seen: i64) {
        if self.limit.is_none() {
            return;
        }
        match self
            .store
            .mark_sandbox_idle(key.0, key.1, record_env_of(key.2), id.0, seen)
            .await
        {
            Ok(()) => self.set_marked(key, None),
            Err(e) => {
                tracing::warn!(target: "ruum::apps", error = %e, "could not mark a sandbox slot idle; its time runs out");
            }
        }
    }

    fn set_marked(&self, key: &Key, at: Option<tokio::time::Instant>) {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        slots.entry(*key).or_default().marked = at;
    }

    /// Asks the store for a place under the workspace limit before a start or a wake (card
    /// LIM-1). True without a limit. A store error refuses (fail closed).
    async fn admit(&self, key: &Key) -> std::result::Result<(), Flight> {
        let Some(limit) = self.limit else {
            return Ok(());
        };
        match self
            .store
            .admit_sandbox(
                key.0,
                key.1,
                record_env_of(key.2),
                limit.max,
                limit.active_for,
            )
            .await
        {
            Ok(crate::apps::store::Admission::Admitted) => {
                self.note_admitted(key);
                Ok(())
            }
            Ok(crate::apps::store::Admission::Full { limit }) => Err(self.note_full(key, limit)),
            Err(e) => {
                tracing::warn!(target: "ruum::apps", error = %e, "a sandbox admission failed");
                Err(Flight::NotRunning)
            }
        }
    }

    /// Claims the key's slot for a start (card I6-15). With a workspace limit, the claim takes a
    /// place under it in the same store transaction ([`AppStore::claim_sandbox_slot_within`],
    /// card LIM-1): a claim that would win at the limit changes nothing and refuses; a claim that
    /// loses needs no place. `Ok(None)`: claimed; `Ok(Some(slot))`: lost, with the slot as it is.
    /// A store error refuses (fail closed).
    async fn claim_slot(
        &self,
        key: &Key,
        claim: SlotClaim,
    ) -> std::result::Result<Option<SandboxSlot>, Flight> {
        let (tenant, deployment, env) = *key;
        let renv = record_env_of(env);
        let claimed = match self.limit {
            None => self
                .store
                .claim_sandbox_slot(tenant, deployment, renv, claim)
                .await
                .map(|lost| lost.map_or(SlotClaimed::Claimed, SlotClaimed::Lost)),
            Some(limit) => {
                self.store
                    .claim_sandbox_slot_within(
                        tenant,
                        deployment,
                        renv,
                        claim,
                        limit.max,
                        limit.active_for,
                    )
                    .await
            }
        };
        match claimed {
            Ok(SlotClaimed::Claimed) => {
                if self.limit.is_some() {
                    self.note_admitted(key);
                }
                Ok(None)
            }
            Ok(SlotClaimed::Lost(slot)) => Ok(Some(slot)),
            Ok(SlotClaimed::Full { limit }) => Err(self.note_full(key, limit)),
            Err(e) => {
                tracing::warn!(target: "ruum::apps", error = %e, "a sandbox slot claim failed");
                Err(Flight::NotRunning)
            }
        }
    }

    /// An admission of the key: its time was moved on, and it is not refused any more.
    fn note_admitted(&self, key: &Key) {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        let slot = slots.entry(*key).or_default();
        slot.marked = Some(tokio::time::Instant::now());
        slot.refused_until = None;
    }

    /// A refusal of the key at the workspace limit: remembered for [`OVER_LIMIT_CACHE`].
    fn note_full(&self, key: &Key, limit: u32) -> Flight {
        tracing::info!(target: "ruum::apps", tenant = %key.0, limit, "a sandbox start waits for a free place in its workspace");
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        slots.entry(*key).or_default().refused_until =
            Some(tokio::time::Instant::now() + OVER_LIMIT_CACHE);
        Flight::OverLimit
    }

    /// Whether the key's image is being rebuilt, as this process last heard within
    /// [`HEALING_CACHE`] (card APP-HEAL).
    fn healing(&self, key: &Key) -> bool {
        let slots = self.slots.lock().expect("sandbox slots lock");
        slots
            .get(key)
            .and_then(|s| s.healing_until)
            .is_some_and(|t| t > tokio::time::Instant::now())
    }

    fn note_healing(&self, key: &Key) -> Flight {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        slots.entry(*key).or_default().healing_until =
            Some(tokio::time::Instant::now() + HEALING_CACHE);
        Flight::Healing
    }

    /// Whether a start of the key failed in this process within [`RestartPolicy::platform`]
    /// (card SANDBOX-2; Kimi review, finding 4). The restart of an ended instance is admitted
    /// once, so without this a start that always fails makes a pod for every request.
    fn start_failed(&self, key: &Key) -> bool {
        let slots = self.slots.lock().expect("sandbox slots lock");
        slots
            .get(key)
            .and_then(|s| s.failed_until)
            .is_some_and(|t| t > tokio::time::Instant::now())
    }

    fn note_failed_start(&self, key: &Key) -> Flight {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        slots.entry(*key).or_default().failed_until =
            Some(tokio::time::Instant::now() + self.restarts.platform);
        Flight::NotRunning
    }

    /// Whether the image that `row` names is lost and not rebuilt, as this process last heard
    /// ([`ImageLostAnswer::NotRunning`], card APP-HEAL).
    fn lost(&self, key: &Key, row: &DeploymentRow) -> bool {
        let slots = self.slots.lock().expect("sandbox slots lock");
        slots
            .get(key)
            .and_then(|s| s.lost_until.as_ref())
            .is_some_and(|(t, image)| {
                *t > tokio::time::Instant::now() && *image == row.image_digest
            })
    }

    fn note_lost(&self, key: &Key, row: &DeploymentRow, retry: Duration) -> Flight {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        slots.entry(*key).or_default().lost_until = Some((
            tokio::time::Instant::now() + retry,
            row.image_digest.clone(),
        ));
        Flight::NotRunning
    }

    /// Whether the key was refused by the workspace limit within [`OVER_LIMIT_CACHE`].
    fn refused(&self, key: &Key) -> bool {
        let slots = self.slots.lock().expect("sandbox slots lock");
        slots
            .get(key)
            .and_then(|s| s.refused_until)
            .is_some_and(|t| t > tokio::time::Instant::now())
    }

    fn drop_instance(&self, key: &Key, id: InstanceId) {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        if let Some(slot) = slots.get_mut(key)
            && slot.instance == Some(id)
        {
            slot.instance = None;
            slot.epoch += 1;
        }
    }

    /// This process learns the instance that the shared slot names (card LR-2), so its sweep sees
    /// it too. `epoch` is from before the slot was read: when a wake or a start ended since, or one
    /// runs now, the map knows better.
    fn adopt(
        &self,
        key: &Key,
        epoch: u64,
        id: InstanceId,
        secrets_rev: Option<i64>,
        app: crate::ids::NodeId,
    ) {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        let slot = slots.entry(*key).or_default();
        if slot.instance == Some(id) || slot.epoch != epoch || slot.flight.is_some() {
            return;
        }
        slot.instance = Some(id);
        slot.secrets_rev = secrets_rev;
        slot.app = Some(app);
        slot.epoch += 1;
    }

    /// A running instance: touched, then located.
    async fn ready(&self, q: &UpstreamQuery, st: &InstanceStatus) -> UpstreamAnswer {
        self.touch(q.tenant_id, st.id).await;
        let key = (q.tenant_id, q.deployment_id, runtime_env(q.environment));
        self.mark_requested(&key, st.id).await;
        self.address(st)
    }

    async fn touch(&self, tenant: TenantId, id: InstanceId) {
        if let Err(e) = self.driver.touch(tenant, id).await {
            tracing::debug!(target: "ruum::apps", code = e.code(), "a sandbox touch failed");
        }
    }

    fn address(&self, st: &InstanceStatus) -> UpstreamAnswer {
        match (self.locator)(st) {
            Some(u) => UpstreamAnswer::Ready { url: u.url() },
            None => {
                tracing::warn!(target: "ruum::apps", "the locator has no address for an instance");
                UpstreamAnswer::NotRunning
            }
        }
    }

    /// The running wake or start of `key`, or a new one. `None` when the slot changed since the
    /// caller read it at `epoch` (the caller looks again).
    fn flight(
        self: Arc<Self>,
        key: Key,
        epoch: u64,
        action: Action,
        row: &DeploymentRow,
    ) -> Option<SharedFlight> {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        let slot = slots.entry(key).or_default();
        if let Some(f) = &slot.flight {
            return Some(f.clone());
        }
        if slot.epoch != epoch {
            return None;
        }
        let me = self.clone();
        let row = row.clone();
        struct FlightGuard {
            me: Arc<Inner>,
            key: Key,
            app: crate::ids::NodeId,
            landed: bool,
        }
        impl Drop for FlightGuard {
            fn drop(&mut self) {
                if !self.landed {
                    self.me.land(&self.key, None, self.app);
                }
            }
        }
        let task = tokio::spawn(async move {
            let mut guard = FlightGuard {
                me: me.clone(),
                key,
                app: row.app_node_id,
                landed: false,
            };
            let warm_by = tokio::time::Instant::now() + HEALTH_UNTIL;
            let run = me.run(key, action, &row, warm_by);
            let (out, started) = tokio::time::timeout(FLIGHT_LIMIT, run)
                .await
                .unwrap_or((Flight::NotRunning, None));
            me.land(&key, started, row.app_node_id);
            guard.landed = true;
            out
        });
        let shared = async move { task.await.unwrap_or(Flight::NotRunning) }
            .boxed()
            .shared();
        slot.flight = Some(shared.clone());
        Some(shared)
    }

    /// Ends a flight: a started instance becomes the slot's instance, with the secret
    /// revision read before its spec.
    fn land(&self, key: &Key, started: Option<(InstanceId, Option<i64>)>, app: crate::ids::NodeId) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = slots.entry(*key).or_default();
        if let Some((id, rev)) = started {
            slot.instance = Some(id);
            slot.secrets_rev = rev;
        }
        slot.app = Some(app);
        slot.epoch += 1;
        slot.flight = None;
    }

    /// Waits while an instance is starting, and then until `warm_by` ([`HEALTH_UNTIL`] of the
    /// flight) for the first result of its health check (backlog P-91). So an instance that runs
    /// always ends the flight with its status, however long its start took.
    async fn settle(
        &self,
        tenant: TenantId,
        mut st: InstanceStatus,
        warm_by: tokio::time::Instant,
    ) -> Flight {
        loop {
            if st.warming {
                if tokio::time::Instant::now() >= warm_by {
                    break;
                }
            } else if st.state != InstanceState::Starting {
                break;
            }
            tokio::time::sleep(POLL).await;
            let poll = self.driver.status(tenant, st.id);
            let next = match st.warming {
                // A status call without an answer must not hold the flight past its limit: the
                // last status stands.
                true => match tokio::time::timeout_at(warm_by, poll).await {
                    Ok(next) => next,
                    Err(_) => break,
                },
                false => poll.await,
            };
            st = match next {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", code = e.code(), "a sandbox status failed");
                    return Flight::NotRunning;
                }
            };
        }
        Flight::Status(Box::new(st))
    }

    /// One wake, poll or start. Returns the result, and the ID of a started instance with the
    /// secret revision read before its spec.
    async fn run(
        &self,
        key: Key,
        action: Action,
        row: &DeploymentRow,
        warm_by: tokio::time::Instant,
    ) -> (Flight, Option<(InstanceId, Option<i64>)>) {
        let tenant = key.0;
        if let Action::Wake(id) = action {
            match self.too_old_to_wake(&key, id, row).await {
                Some(false) => {}
                Some(true) if self.stop_expiring(tenant, id).await => {
                    return self.acquire(key, Some(id), row, warm_by).await;
                }
                _ => return (Flight::Later, None),
            }
        }
        // A start is admitted in `acquire`, only when it really starts or wakes an instance:
        // a request to an instance that runs (also one this process does not know) is never
        // refused (Kimi review of LIM-1).
        if matches!(action, Action::Wake(_))
            && let Err(refused) = self.admit(&key).await
        {
            return (refused, None);
        }
        match action {
            Action::Wake(id) => match self.driver.wake(tenant, id).await {
                Ok(st) => {
                    self.note_run(row, true);
                    (self.settle(tenant, st, warm_by).await, None)
                }
                // Its image is gone: a new start instead (card APP-HEAL), which uses the
                // digest the deployment names now or has the image rebuilt.
                Err(RuntimeError::ImageNotFound { .. }) => {
                    if self.stop_imageless(tenant, id).await {
                        self.acquire(key, Some(id), row, warm_by).await
                    } else {
                        (self.note_lost(&key, row, HEALING_CACHE), None)
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", code = e.code(), "a sandbox wake failed");
                    (Flight::NotRunning, None)
                }
            },
            Action::Poll(id) => match self.driver.status(tenant, id).await {
                Ok(st) => (self.settle(tenant, st, warm_by).await, None),
                Err(_) => (Flight::NotRunning, None),
            },
            Action::Renew(id) => match self.stop_for_renewal(tenant, id).await {
                ForRenewal::Stopped => self.acquire(key, Some(id), row, warm_by).await,
                ForRenewal::Wait => (Flight::Later, None),
                ForRenewal::Serve => match self.driver.status(tenant, id).await {
                    Ok(st) => (Flight::Status(Box::new(st)), None),
                    Err(_) => (Flight::Later, None),
                },
            },
            Action::Start(dead) => self.acquire(key, dead, row, warm_by).await,
        }
    }

    /// Uses the shared slot's instance, or claims the slot and starts one (card I6-15; see the
    /// module docs). Runs until it has an outcome; the flight's limit bounds it.
    async fn acquire(
        &self,
        key: Key,
        mut dead: Option<InstanceId>,
        row: &DeploymentRow,
        warm_by: tokio::time::Instant,
    ) -> Outcome {
        let mut abandoned: Option<InstanceId> = None;
        loop {
            // The workspace limit (card LIM-1) is asked by every claim that would win, in the
            // claim's own transaction: no admission is kept from one try to the next, since a
            // write between them could have freed its place (Kimi review of LIM-1, run 24,
            // finding 1). A claim that loses to an instance this flight has not found stopped or
            // gone uses it (woken only after an admission).
            let claim = SlotClaim {
                pending: Uuid::now_v7(),
                token: Uuid::now_v7(),
                lease: self.lease,
                replaces: dead.map(|i| i.0),
                abandoned: abandoned.map(|i| i.0),
            };
            let slot = match self.claim_slot(&key, claim).await {
                Ok(None) => return self.start_claimed(key, claim, row, warm_by).await,
                Ok(Some(slot)) => slot,
                Err(refused) => return (refused, None),
            };
            if let Some(id) = slot.instance.map(InstanceId) {
                // Another replica's instance (or one this process does not know yet).
                match self
                    .use_instance(key, id, slot.secrets_rev, row, warm_by)
                    .await
                {
                    Some(out) => return out,
                    None => {
                        dead = Some(id);
                        continue;
                    }
                }
            }
            let Some(pending) = slot.pending.map(InstanceId) else {
                // Freed in between: claim again.
                tokio::time::sleep(SLOT_POLL).await;
                continue;
            };
            if slot.lease_live {
                // Another replica is starting it, or a start check keeps it until it is healthy
                // (card W-3f1), which can take longer than a flight: wait for its outcome.
                if warm_by <= tokio::time::Instant::now() {
                    return (Flight::Later, None);
                }
                tokio::time::sleep(SLOT_POLL).await;
                continue;
            }
            // An abandoned start (Kimi re-check of I6-15): its lease ran out, so no live start
            // owns it any more (the lease outlasts the flight, and a flight gives the slot up
            // only when its start has ended). Its instance, made or half made, is never
            // adopted: a Kubernetes run can read `running` before its seal is written, and an
            // unsealed run is killed later. It is stopped, and the slot is taken over.
            if !self.stop_abandoned(&key, pending, row.app_node_id).await {
                return (Flight::NotRunning, None);
            }
            abandoned = Some(pending);
        }
    }

    /// Stops the instance `pending` of a start of `key` whose lease ran out, when there is one of
    /// that deployment. False when that is not sure.
    async fn stop_abandoned(
        &self,
        key: &Key,
        pending: InstanceId,
        app: crate::ids::NodeId,
    ) -> bool {
        match self.driver.status(key.0, pending).await {
            Ok(st) if names_key(&st, key, app) => {
                if !matches!(st.state, InstanceState::Stopped | InstanceState::Exited(_))
                    && let Err(e) = self.driver.stop(key.0, pending).await
                {
                    tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop the instance of an abandoned sandbox start");
                    return false;
                }
                true
            }
            Ok(_) => {
                tracing::warn!(
                    target: "ruum::security",
                    event = "sandbox.identity_mismatch",
                    "the pending instance of a sandbox slot does not belong to its deployment"
                );
                true
            }
            Err(RuntimeError::NotFound { .. }) => true,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", code = e.code(), "a sandbox status failed");
                false
            }
        }
    }

    /// Stops what an abandoned start of the retired deployment of `key` left, and frees its slot
    /// (card LR-4): no request comes that would take the slot over ([`Self::acquire`]).
    async fn end_abandoned(&self, key: &Key, pending: InstanceId, app: crate::ids::NodeId) {
        let (tenant, deployment, env) = *key;
        let identity = crate::runtime::WorkloadIdentity {
            tenant,
            app,
            deployment,
            environment: env,
        };
        if !self.stop_abandoned(key, pending, app).await
            || !self.reconcile(key, &identity, true).await.1
        {
            return;
        }
        // The claim of a start that ends at once: it takes the slot only from this start.
        let claim = SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: self.lease,
            replaces: None,
            abandoned: Some(pending.0),
        };
        let env = record_env_of(env);
        let store = &self.store;
        let freed = match store
            .claim_sandbox_slot(tenant, deployment, env, claim)
            .await
        {
            Ok(None) => store
                .end_sandbox_start(tenant, deployment, env, claim.token, None, None)
                .await
                .map(drop),
            other => other.map(drop),
        };
        if let Err(e) = freed {
            tracing::warn!(target: "ruum::apps", error = %e, "could not free a sandbox slot; the next sweep tries again");
        }
    }

    /// Counts a start or a wake of an always-on app: each one costs money (card LR-5a).
    fn note_run(&self, row: &DeploymentRow, wake: bool) {
        if row.environment != RecordEnv::Live || !asks_always_on(row.manifest.as_ref()) {
            return;
        }
        let runs = {
            let mut runs = self.always_on.lock().expect("always-on runs lock");
            match wake {
                true => runs.wakes += 1,
                false => runs.starts += 1,
            }
            *runs
        };
        tracing::info!(target: "ruum::apps", tenant = %row.tenant_id, app = %row.app_node_id, deployment = %row.id, wake, starts = runs.starts, wakes = runs.wakes, "an always-on app started");
    }

    /// Whether the deployment of `row` still serves; not when the store does not answer.
    async fn still_serves(&self, row: &DeploymentRow) -> bool {
        let (tenant, app) = (row.tenant_id, row.app_node_id);
        match (
            self.store.get_app(tenant, app).await,
            self.store.get_deployment(tenant, app, row.id).await,
        ) {
            (Ok(Some(a)), Ok(Some(d))) => matches!(self.gate.serves(&a, &d).await, Ok(Ok(()))),
            _ => false,
        }
    }

    /// Whether the gate says now that `app` may not run in `env`. Not when the store does not answer:
    /// a fault stops nothing.
    async fn refused_now(
        &self,
        tenant: TenantId,
        app: crate::ids::NodeId,
        env: Environment,
    ) -> bool {
        matches!(
            self.gate.ask(tenant, app, record_env_of(env)).await,
            Ok(Err(_))
        )
    }

    /// The record of the key's deployment when the gate let a request of `app` through within
    /// [`KNOWN_FOR`].
    fn known(&self, key: &Key, app: crate::ids::NodeId) -> Option<Arc<DeploymentRow>> {
        let slots = self.slots.lock().expect("sandbox slots lock");
        let (row, at) = slots.get(key)?.known.as_ref()?;
        (row.app_node_id == app && at.elapsed() < KNOWN_FOR).then(|| row.clone())
    }

    /// Keeps the "yes" of the gate for [`Self::known`], or drops it after a "no".
    fn know(&self, key: &Key, row: Option<Arc<DeploymentRow>>) {
        let mut slots = self.slots.lock().expect("sandbox slots lock");
        match row {
            Some(row) => {
                slots.entry(*key).or_default().known = Some((row, tokio::time::Instant::now()));
            }
            None => {
                if let Some(slot) = slots.get_mut(key) {
                    slot.known = None;
                }
            }
        }
    }

    /// Stops an instance that scaled to zero and whose image the registry lost (card APP-HEAL):
    /// it can never run again, also not after a rebuild, which gives the deployment another
    /// digest. False when the stop failed (a request after [`HEALING_CACHE`] tries again).
    async fn stop_imageless(&self, tenant: TenantId, id: InstanceId) -> bool {
        tracing::warn!(target: "ruum::apps", "the image of a sandbox that scaled to zero is gone; its deployment starts anew");
        match self.driver.stop(tenant, id).await {
            Ok(()) | Err(RuntimeError::NotFound { .. }) => true,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop a sandbox whose image is gone");
                false
            }
        }
    }

    /// The slot's instance `id`: settled, woken, or reported. `None` when it is stopped, gone,
    /// not the key's, or ended by itself and due for its restart (the slot may replace it).
    async fn use_instance(
        &self,
        key: Key,
        id: InstanceId,
        rev: Option<i64>,
        row: &DeploymentRow,
        warm_by: tokio::time::Instant,
    ) -> Option<Outcome> {
        let tenant = key.0;
        let st = match self.driver.status(tenant, id).await {
            Ok(st) => st,
            Err(RuntimeError::NotFound { .. }) => return None,
            Err(e) => {
                tracing::warn!(target: "ruum::apps", code = e.code(), "a sandbox status failed");
                return Some((Flight::NotRunning, None));
            }
        };
        if !names_key(&st, &key, row.app_node_id) {
            tracing::warn!(
                target: "ruum::security",
                event = "sandbox.identity_mismatch",
                "the instance of a sandbox slot does not belong to its deployment"
            );
            return None;
        }
        Some(match st.state {
            InstanceState::Stopped => return None,
            InstanceState::ScaledToZero => {
                match self.too_old_to_wake(&key, id, row).await {
                    Some(false) => {}
                    // Stopped, so the slot may replace it.
                    Some(true) if self.stop_expiring(tenant, id).await => return None,
                    _ => return Some((Flight::Later, None)),
                }
                // A wake needs a place under the workspace limit (card LIM-1), asked right
                // before it (never kept from an earlier try).
                if let Err(refused) = self.admit(&key).await {
                    return Some((refused, None));
                }
                match self.driver.wake(tenant, id).await {
                    Ok(st) => {
                        self.note_run(row, true);
                        (self.settle(tenant, st, warm_by).await, Some((id, rev)))
                    }
                    // Its image is gone (card APP-HEAL): stopped, so the slot may replace it.
                    Err(RuntimeError::ImageNotFound { .. }) => {
                        if self.stop_imageless(tenant, id).await {
                            return None;
                        }
                        (self.note_lost(&key, row, HEALING_CACHE), None)
                    }
                    Err(e) => {
                        tracing::warn!(target: "ruum::apps", code = e.code(), "a sandbox wake failed");
                        (Flight::NotRunning, None)
                    }
                }
            }
            InstanceState::Running | InstanceState::Starting => {
                if st.state == InstanceState::Running && self.past_last_age(&key, id, row).await {
                    match self.stop_for_renewal(tenant, id).await {
                        ForRenewal::Serve => {}
                        ForRenewal::Stopped => return None,
                        ForRenewal::Wait => return Some((Flight::Later, Some((id, rev)))),
                    }
                }
                (self.settle(tenant, st, warm_by).await, Some((id, rev)))
            }
            InstanceState::Exited(exit) => match self.may_replace(&key, id, exit).await {
                Ok(true) => return None,
                Ok(false) => (Flight::Status(Box::new(st)), Some((id, rev))),
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", error = %e, "the restart of a sandbox cannot be asked for");
                    (Flight::NotRunning, None)
                }
            },
        })
    }

    /// The spec of the start that holds `claim`, and the app's secret revision from before it was
    /// made. `None`: no start now.
    async fn claimed_spec(
        &self,
        key: Key,
        claim: &SlotClaim,
        row: &DeploymentRow,
    ) -> Option<(WorkloadSpec, Option<i64>)> {
        let (tenant, _, env) = key;
        // Before the spec maker reads the app's secrets (card W-4): a change after this
        // read moves the revision, also when it commits while the spec is made.
        let rev = match &self.secret_changes {
            // Without the revision the sweep could never tell that the values went
            // stale: no start (Kimi re-check of W-4); the next request tries again.
            Some(changes) => Some(changes(tenant, row.app_node_id).await?),
            None => None,
        };
        let spec = match self.spec.as_ref() {
            Some(f) => START_CLAIM.scope(claim.pending, f(row.clone())).await,
            None => None,
        }?;
        let id = spec.identity;
        if id.tenant != tenant
            || id.app != row.app_node_id
            || id.deployment != row.id
            || id.environment != env
        {
            tracing::warn!(
                target: "ruum::security",
                event = "sandbox.spec_mismatch",
                "a sandbox spec does not belong to its deployment"
            );
            return None;
        }
        // The spec can take a while: a release meanwhile retired this version (card LR-4). One
        // that comes later still is the sweep's.
        if !self.still_serves(row).await {
            return None;
        }
        Some((spec, rev))
    }

    /// The start of a claimed slot: the instance gets the claim's pending ID.
    async fn start_claimed(
        &self,
        key: Key,
        claim: SlotClaim,
        row: &DeploymentRow,
        warm_by: tokio::time::Instant,
    ) -> Outcome {
        let (tenant, deployment, env) = key;
        let renv = record_env_of(env);
        let mut guard = LeaseGuard {
            store: self.store.clone(),
            key,
            token: claim.token,
            armed: true,
        };
        // Nothing was made: the slot is free again.
        let give_up = |guard: &mut LeaseGuard| {
            guard.armed = false;
            let store = self.store.clone();
            async move {
                if let Err(e) = store
                    .end_sandbox_start(tenant, deployment, renv, claim.token, None, None)
                    .await
                {
                    tracing::warn!(target: "ruum::apps", error = %e, "could not free a sandbox slot; its lease runs out");
                }
                (Flight::NotRunning, None)
            }
        };
        let Some((spec, rev)) = self.claimed_spec(key, &claim, row).await else {
            return give_up(&mut guard).await;
        };
        let st = match self.driver.start_as(spec, InstanceId(claim.pending)).await {
            Ok(st) => st,
            Err(e) => {
                // The guard gives the slot up; the next replica asks the driver.
                tracing::warn!(target: "ruum::apps", code = e.code(), "a sandbox start failed");
                // A lost image of a release is rebuilt by the platform (card APP-HEAL): the
                // hook checks the registry itself before anything begins.
                if matches!(e, RuntimeError::ImageNotFound { .. })
                    && let Some(lost) = &self.image_lost
                {
                    let out = match lost(row.clone()).await {
                        ImageLostAnswer::Rebuilding => self.note_healing(&key),
                        ImageLostAnswer::NotRunning(retry) => self.note_lost(&key, row, retry),
                    };
                    return (out, None);
                }
                return (self.note_failed_start(&key), None);
            }
        };
        let started = st.id;
        if started.0 != claim.pending {
            // A driver that does not honour the chosen ID: after a crash nobody could find
            // this instance (Kimi review of I6-15, finding 1). It stops; the slot is freed.
            tracing::warn!(target: "ruum::apps", "the runtime started a sandbox under another ID than the slot's; it stops");
            if let Err(e) = self.driver.stop(tenant, started).await {
                tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop a sandbox instance");
            }
            return give_up(&mut guard).await;
        }
        match self
            .store
            .end_sandbox_start(tenant, deployment, renv, claim.token, Some(started.0), rev)
            .await
        {
            Ok(true) => {
                guard.armed = false;
                self.note_run(row, false);
                // The app can go to the trash, or its space reach a cap, while the instance starts:
                // whoever stopped its instances did not see this one (card TRASHSTOP). When the store
                // does not answer, the sweep asks.
                if self.refused_now(tenant, row.app_node_id, env).await {
                    tracing::info!(target: "ruum::apps", %tenant, %deployment, "an app that may not run any more started; its instance stops");
                    if let Err(e) = self.driver.stop(tenant, started).await {
                        tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop a sandbox instance; the next sweep tries again");
                        return (Flight::NotRunning, Some((started, rev)));
                    }
                    self.clear_shared(&key, started).await;
                    return (Flight::NotRunning, None);
                }
                (self.settle(tenant, st, warm_by).await, Some((started, rev)))
            }
            Ok(false) => {
                guard.armed = false;
                // The lease ran out and another replica took the slot over.
                tracing::warn!(target: "ruum::apps", "a sandbox start ended after its slot was taken over; its instance stops");
                if let Err(e) = self.driver.stop(tenant, started).await {
                    tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop a sandbox instance that lost its slot");
                }
                (Flight::NotRunning, None)
            }
            Err(e) => {
                // Not known whether the slot names it: it stops, and the guard gives the slot
                // up, so the next replica finds the pending instance stopped and replaces it.
                tracing::warn!(target: "ruum::apps", error = %e, "could not end a sandbox start; its instance stops");
                if let Err(e) = self.driver.stop(tenant, started).await {
                    tracing::warn!(target: "ruum::apps", code = e.code(), "could not stop a sandbox instance");
                }
                // A pod was made for nothing: as a start that failed, not again at once
                // (independent Kimi review of SANDBOX-2, finding 4).
                (self.note_failed_start(&key), None)
            }
        }
    }
}

impl crate::apps::deployments::SandboxReleaseNotice for SandboxDirectory {
    fn released(&self, old: Uuid, live: DeploymentRow) {
        tokio::spawn(self.inner.clone().hand_over(old, live));
    }
}

// ------------------------------------------------------------------- the tokens of runs

/// The [`crate::runtime::RunTokens`] of the server (card RT-TOKEN): a new workload token of
/// the issuer for a run of a deployment that may run, read from the store with the identity's
/// tenant, app and deployment: the deployment's environment is the identity's, it runs in a
/// sandbox, and it serves ([`SandboxDirectory`]'s rule) or is a preview whose stages run (card
/// PREV-START, [`may_run`]: the stage `start` launches a new preview before it is ready, so
/// without this no new preview could start). A live identity whose deployment has no row gets
/// a token only as the start before a release in progress, while the release's record of that
/// start is open (card RT-SEC, backlog T-307; [`AppStore::open_release_start`]). For any other
/// identity (a failed, superseded, expired or retired deployment, a deployment of another app,
/// an unknown one) the answer is `Ok(None)`: no token. The same for an app that may not run now
/// ([`RunGate`], card TRASHSTOP), also for the start before a release. A store error is an error, so
/// the driver decides nothing on it: the token that the run has holds on.
pub struct ServingRunTokens {
    gate: RunGate,
    store: Arc<dyn AppStore>,
    issuer: Arc<crate::apps::workload_tokens::WorkloadTokenIssuer>,
}

impl ServingRunTokens {
    pub fn new(
        gate: RunGate,
        issuer: Arc<crate::apps::workload_tokens::WorkloadTokenIssuer>,
    ) -> Self {
        Self {
            store: gate.store().clone(),
            gate,
            issuer,
        }
    }

    /// Whether the deployment of `identity` may run now (see the type docs).
    async fn serves(&self, identity: &crate::runtime::WorkloadIdentity) -> Result<bool> {
        if !self.recorded(identity).await? {
            return Ok(false);
        }
        let env = record_env_of(identity.environment);
        let verdict = self.gate.ask(identity.tenant, identity.app, env).await?;
        Ok(verdict.is_ok())
    }

    /// Whether the records name the deployment of `identity` as one that runs.
    async fn recorded(&self, identity: &crate::runtime::WorkloadIdentity) -> Result<bool> {
        let Some(app) = self.store.get_app(identity.tenant, identity.app).await? else {
            return Ok(false);
        };
        let now = crate::now();
        let Some(dep) = self
            .store
            .get_deployment(identity.tenant, identity.app, identity.deployment)
            .await?
        else {
            // The start before a release runs as the live environment of a deployment that has
            // no row yet (card PREV-START): only while the release's record of that start is
            // open (card RT-SEC, backlog T-307; [`AppStore::open_release_start`]).
            if identity.environment != Environment::Live
                || app.live_deployment_id == Some(identity.deployment)
            {
                return Ok(false);
            }
            if self
                .store
                .release_start_open(identity.tenant, identity.app, identity.deployment, now)
                .await?
            {
                return Ok(true);
            }
            // A core of the previous release makes the start without a record during the
            // rolling deploy that brings the records (expand, then contract: design 12.7).
            let compat = self.store.release_start_compat_until().await?;
            return Ok(release_start_compat(compat, identity.deployment, now));
        };
        Ok(dep.tenant_id == identity.tenant
            && dep.app_node_id == identity.app
            && dep.environment == record_env_of(identity.environment)
            && may_run(&app, &dep, now)
            && is_sandbox(dep.manifest.as_ref()))
    }
}

#[async_trait::async_trait]
impl crate::runtime::RunTokens for ServingRunTokens {
    async fn mint(
        &self,
        identity: &crate::runtime::WorkloadIdentity,
    ) -> std::result::Result<Option<crate::runtime::SecretValue>, RuntimeError> {
        let serves = self
            .serves(identity)
            .await
            .map_err(|e| RuntimeError::Unavailable {
                reason: format!("the deployment record cannot be read: {e}"),
            })?;
        if !serves {
            tracing::info!(target: "ruum::runtime", tenant = %identity.tenant, deployment = %identity.deployment, "a run of a deployment that does not serve gets no new workload token");
            return Ok(None);
        }
        self.issuer
            .issue(identity)
            .map(Some)
            .map_err(|e| RuntimeError::Internal {
                reason: format!("a workload token could not be made: {e}"),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use crate::actor::{Actor, Context};
    use crate::apps::run_gate::CapCheck;

    mod check;
    mod keeper;
    mod trash;

    use crate::apps::store::{
        Archive, DeploymentSource, NewDeployment, Release, ReleaseKind, RollbackDetails,
        RollbackReason,
    };
    use crate::identity::VerifiedLogin;
    use crate::nodes::OnConflict;
    use crate::runtime::images::{ImageRegistry, ImageRepo};
    use crate::runtime::{
        HealthCheck, ImageRef, Limits, MemoryDriver, MemoryRegistry, MemoryUsage, OciDigest,
        SecretValue, ServiceSpec, WorkloadIdentity, WorkloadKind,
    };
    use crate::{NodeId, UserId};
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The memory driver with counters of starts and wakes. With `hold_first`, the next start
    /// waits after `entered` until `release` (card I6-15: a start in progress).
    struct Counting {
        inner: MemoryDriver,
        starts: AtomicUsize,
        wakes: AtomicUsize,
        touches: AtomicUsize,
        hold_first: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        /// Starts under an ID of its own (a driver that does not honour the chosen ID).
        ignore_ids: std::sync::atomic::AtomicBool,
        /// Every start under a chosen ID fails (a runtime error).
        failing_starts: std::sync::atomic::AtomicBool,
        /// A stop of this instance fails (a runtime error).
        failing_stop: Mutex<Option<InstanceId>>,
        /// From its first status on, an instance is `starting` for the first time and then
        /// `warming` until the second one (tokio's clock, which a test can pause).
        slow: Mutex<Option<(Duration, Duration)>>,
        slow_since: Mutex<Option<tokio::time::Instant>>,
        /// A status call of a warming instance gets no answer.
        silent_warming: std::sync::atomic::AtomicBool,
        /// So does a stop of each of these.
        failing_stops: Mutex<Vec<InstanceId>>,
        /// No stop gets an answer (card TRASHSTOP).
        hanging_stops: std::sync::atomic::AtomicBool,
        /// This instance reads as starting this many times more.
        starting: Mutex<Option<(InstanceId, u32)>>,
        /// The instances of this deployment read as starting: their pods wait for room (card LR-4).
        no_room: Mutex<Option<Uuid>>,
        /// Happens right after the next status (card LR-2: a change by another replica).
        after_status: Mutex<Option<BoxFuture<'static, ()>>>,
        /// Happens right before the next list of the instances of a deployment (card PROVSAFE).
        before_list: Mutex<Option<BoxFuture<'static, ()>>>,
        /// The next wake panics to verify single-flight cleanup on task unwind.
        panic_next_wake: std::sync::atomic::AtomicBool,
    }

    impl Counting {
        fn new(registry: Arc<MemoryRegistry>) -> Self {
            Self {
                inner: MemoryDriver::new(registry, Arc::new(MemoryUsage::new())),
                starts: AtomicUsize::new(0),
                wakes: AtomicUsize::new(0),
                touches: AtomicUsize::new(0),
                hold_first: std::sync::atomic::AtomicBool::new(false),
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
                ignore_ids: std::sync::atomic::AtomicBool::new(false),
                failing_starts: std::sync::atomic::AtomicBool::new(false),
                failing_stop: Mutex::new(None),
                slow: Mutex::new(None),
                slow_since: Mutex::new(None),
                silent_warming: std::sync::atomic::AtomicBool::new(false),
                failing_stops: Mutex::new(Vec::new()),
                hanging_stops: std::sync::atomic::AtomicBool::new(false),
                starting: Mutex::new(None),
                no_room: Mutex::new(None),
                after_status: Mutex::new(None),
                before_list: Mutex::new(None),
                panic_next_wake: std::sync::atomic::AtomicBool::new(false),
            }
        }

        fn slowed(&self, mut st: InstanceStatus) -> InstanceStatus {
            if let Some((starting, warming)) = *self.slow.lock().unwrap() {
                let now = tokio::time::Instant::now();
                let since = *self.slow_since.lock().unwrap().get_or_insert(now);
                let age = now - since;
                st.warming = age >= starting && age < warming;
                st.state = if age < starting {
                    InstanceState::Starting
                } else {
                    InstanceState::Running
                };
            }
            st
        }
    }

    #[async_trait]
    impl RuntimeDriver for Counting {
        fn name(&self) -> &str {
            "counting"
        }
        async fn start(
            &self,
            spec: WorkloadSpec,
        ) -> std::result::Result<InstanceStatus, RuntimeError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.inner.start(spec).await
        }
        async fn start_as(
            &self,
            spec: WorkloadSpec,
            id: InstanceId,
        ) -> std::result::Result<InstanceStatus, RuntimeError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.hold_first.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            if self.failing_starts.load(Ordering::SeqCst) {
                return Err(RuntimeError::Unavailable {
                    reason: "test fault".into(),
                });
            }
            if self.ignore_ids.load(Ordering::SeqCst) {
                return self.inner.start(spec).await;
            }
            self.inner
                .start_as(spec, id)
                .await
                .map(|st| self.slowed(st))
        }
        async fn status(
            &self,
            t: TenantId,
            i: InstanceId,
        ) -> std::result::Result<InstanceStatus, RuntimeError> {
            let mut st = self.slowed(self.inner.status(t, i).await?);
            if st.warming && self.silent_warming.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if *self.no_room.lock().unwrap() == Some(st.identity.deployment) {
                st.state = InstanceState::Starting;
            }
            if let Some((id, left)) = self.starting.lock().unwrap().as_mut()
                && *id == i
                && *left > 0
            {
                *left -= 1;
                st.state = InstanceState::Starting;
            }
            let then = self.after_status.lock().unwrap().take();
            if let Some(then) = then {
                then.await;
            }
            Ok(st)
        }
        async fn stop(&self, t: TenantId, i: InstanceId) -> std::result::Result<(), RuntimeError> {
            if self.hanging_stops.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if *self.failing_stop.lock().unwrap() == Some(i)
                || self.failing_stops.lock().unwrap().contains(&i)
            {
                return Err(RuntimeError::Unavailable {
                    reason: "test fault".into(),
                });
            }
            self.inner.stop(t, i).await
        }
        async fn instances_of(
            &self,
            identity: &WorkloadIdentity,
        ) -> std::result::Result<Vec<InstanceId>, RuntimeError> {
            let first = self.before_list.lock().unwrap().take();
            if let Some(first) = first {
                first.await;
            }
            self.inner.instances_of(identity).await
        }
        async fn touch(&self, t: TenantId, i: InstanceId) -> std::result::Result<(), RuntimeError> {
            self.touches.fetch_add(1, Ordering::SeqCst);
            self.inner.touch(t, i).await
        }
        async fn wake(
            &self,
            t: TenantId,
            i: InstanceId,
        ) -> std::result::Result<InstanceStatus, RuntimeError> {
            self.wakes.fetch_add(1, Ordering::SeqCst);
            if self.panic_next_wake.swap(false, Ordering::SeqCst) {
                panic!("simulated wake panic");
            }
            self.inner.wake(t, i).await
        }
        async fn logs(
            &self,
            t: TenantId,
            i: InstanceId,
            after: Option<u64>,
            limit: usize,
        ) -> std::result::Result<Vec<crate::runtime::LogLine>, RuntimeError> {
            self.inner.logs(t, i, after, limit).await
        }
        async fn rotate_token(
            &self,
            t: TenantId,
            i: InstanceId,
            token: SecretValue,
        ) -> std::result::Result<(), RuntimeError> {
            self.inner.rotate_token(t, i, token).await
        }
    }

    struct World {
        s: Services,
        registry: Arc<MemoryRegistry>,
        driver: Arc<Counting>,
    }

    struct Seeded {
        tenant: TenantId,
        app: NodeId,
    }

    fn digest() -> OciDigest {
        OciDigest::of(b"g1b test image")
    }

    fn spec_for(identity: WorkloadIdentity, command: Vec<String>) -> WorkloadSpec {
        WorkloadSpec {
            identity,
            kind: WorkloadKind::Service(ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: ImageRef::Oci(digest()),
            command,
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("g1b-token"),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 64 << 20,
                disk_bytes: 64 << 20,
            },
            routes: Vec::new(),
            egress_allow: None,
        }
    }

    fn identity_of(row: &DeploymentRow) -> WorkloadIdentity {
        WorkloadIdentity {
            tenant: row.tenant_id,
            app: row.app_node_id,
            deployment: row.id,
            environment: match row.environment {
                RecordEnv::Live => Environment::Live,
                RecordEnv::Preview => Environment::Preview,
            },
        }
    }

    async fn world() -> World {
        let registry = MemoryRegistry::new();
        let driver = Arc::new(Counting::new(registry.clone()));
        World {
            s: Services::in_memory(),
            registry,
            driver,
        }
    }

    impl World {
        async fn tenant_app(&self, slug: &str) -> (Seeded, UserId) {
            let run = Uuid::now_v7().simple().to_string();
            let owner = self
                .s
                .identity
                .upsert_from_login(&VerifiedLogin {
                    issuer: "https://issuer.g1b.test".into(),
                    subject: format!("{slug}-{run}"),
                    email: Some(format!("{slug}-{run}@example.test")),
                    email_verified: true,
                    name: None,
                    id_token: None,
                })
                .await
                .unwrap();
            let t = self
                .s
                .tenants
                .create_team(&Actor::user(owner.id), slug.into())
                .await
                .unwrap();
            self.s
                .apps
                .store()
                .ensure_tenant_settings(t.id, &[slug.to_string()])
                .await
                .unwrap();
            let ctx = Context {
                tenant: t.id,
                actor: Actor::user(owner.id),
                scope: None,
                idempotency_key: None,
            };
            let app = self
                .s
                .apps
                .create(
                    &ctx,
                    crate::apps::CreateApp {
                        reuse_retired_address: false,
                        parent_id: t.root_node_id,
                        name: "garden".into(),
                        settings: None,
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value;
            (
                Seeded {
                    tenant: t.id,
                    app: app.node.id,
                },
                owner.id,
            )
        }

        async fn deployment(
            &self,
            seeded: &Seeded,
            owner: UserId,
            environment: RecordEnv,
            state: DeploymentState,
            runtime: &str,
        ) -> DeploymentRow {
            self.deployment_until(seeded, owner, environment, state, runtime, None)
                .await
        }

        /// [`World::deployment`] with an expiry time.
        async fn deployment_until(
            &self,
            seeded: &Seeded,
            owner: UserId,
            environment: RecordEnv,
            state: DeploymentState,
            runtime: &str,
            expires_at: Option<time::OffsetDateTime>,
        ) -> DeploymentRow {
            let id = Uuid::now_v7();
            let ctx = Context {
                tenant: seeded.tenant,
                actor: Actor::user(owner),
                scope: None,
                idempotency_key: None,
            };
            let archive = format!("{id} archive");
            let row = self
                .s
                .apps
                .store()
                .insert_deployment(
                    &ctx,
                    NewDeployment {
                        image_digest: None,
                        id,
                        app_node_id: seeded.app,
                        environment,
                        state,
                        short_id: crate::apps::slugs::short_id(),
                        label: None,
                        draft: None,
                        new_chunks: Vec::new(),
                        source: DeploymentSource {
                            kind: "folder".into(),
                            node_id: None,
                            version_id: None,
                            files: Some(Vec::new()),
                        },
                        archive: Archive {
                            content_hash: *blake3::hash(archive.as_bytes()).as_bytes(),
                            size: archive.len() as i64,
                            chunks: Vec::new(),
                        },
                        manifest: Some(serde_json::json!({ "runtime": runtime, "start": "x" })),
                        stages: serde_json::json!([]),
                        migrations: serde_json::json!([]),
                        published_from: None,
                        expires_at,
                    },
                )
                .await
                .unwrap();
            self.registry.push(&identity_of(&row), &digest());
            row
        }

        fn directory(&self, spec: Option<SpecMaker>) -> SandboxDirectory {
            let locator: Locator = Arc::new(|st: &InstanceStatus| {
                Some(Upstream {
                    host: format!("sandbox-{}.internal", st.identity.deployment.simple()),
                    port: 3000,
                })
            });
            let d = SandboxDirectory::new(self.s.run_gate(), self.driver.clone(), locator)
                .with_wait(Duration::from_secs(2));
            match spec {
                Some(s) => d.with_spec_maker(s),
                None => d,
            }
        }
    }

    fn query(row: &DeploymentRow, env: AppEnv) -> UpstreamQuery {
        UpstreamQuery {
            tenant_id: row.tenant_id,
            app_id: row.app_node_id,
            deployment_id: row.id,
            environment: env,
        }
    }

    fn counting_spec(calls: Arc<AtomicUsize>) -> SpecMaker {
        Arc::new(move |row: DeploymentRow| {
            calls.fetch_add(1, Ordering::SeqCst);
            let spec = Some(spec_for(identity_of(&row), Vec::new()));
            Box::pin(async move { spec })
        })
    }

    #[tokio::test]
    async fn the_locator_result_is_used_as_is_and_a_running_instance_is_touched() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let st = w
            .driver
            .start(spec_for(identity_of(&row), Vec::new()))
            .await
            .unwrap();
        let d = w.directory(None);
        d.register(a.tenant, st.id).await.unwrap();
        let answer = d.upstream(&query(&row, AppEnv::Preview)).await.unwrap();
        assert_eq!(
            answer,
            UpstreamAnswer::Ready {
                url: format!("http://sandbox-{}.internal:3000", row.id.simple())
            }
        );
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
        assert_eq!(w.driver.wakes.load(Ordering::SeqCst), 0);
        // The environment is part of the key and is checked against the record.
        assert_eq!(
            d.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        assert_eq!(
            Upstream {
                host: "fd00::1".into(),
                port: 8080
            }
            .url(),
            "http://[fd00::1]:8080"
        );
    }

    #[tokio::test]
    async fn the_sweep_stops_the_instance_of_a_retired_deployment_only() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let keep = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let retired = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let d = w.directory(None);
        let mut ids = Vec::new();
        for row in [&keep, &retired] {
            let st = w
                .driver
                .start(spec_for(identity_of(row), Vec::new()))
                .await
                .unwrap();
            d.register(a.tenant, st.id).await.unwrap();
            ids.push(st.id);
        }
        assert_eq!(d.sweep().await, 0, "both serve");
        // A newer draft preview supersedes it, or it expires: it no longer serves.
        assert!(
            w.s.apps
                .store()
                .set_deployment_state(a.tenant, retired.id, DeploymentState::Superseded)
                .await
                .unwrap()
        );
        assert_eq!(d.sweep().await, 1);
        assert_eq!(
            w.driver.status(a.tenant, ids[1]).await.unwrap().state,
            InstanceState::Stopped
        );
        assert_ne!(
            w.driver.status(a.tenant, ids[0]).await.unwrap().state,
            InstanceState::Stopped
        );
        assert_eq!(d.instance_of(&query(&retired, AppEnv::Preview)), None);
        assert_eq!(d.instance_of(&query(&keep, AppEnv::Preview)), Some(ids[0]));
        assert_eq!(d.sweep().await, 0);
    }

    /// Card W-4: an instance made before a change of its app's secrets stops at the next sweep
    /// (the next request starts it with the new values); one the directory starts after the
    /// change stays, and an instance of another app (without secrets) is not touched.
    #[tokio::test]
    async fn the_sweep_stops_an_instance_older_than_a_secret_change() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let (b, owner_b) = w.tenant_app("other").await;
        let live = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let other = w
            .deployment(
                &b,
                owner_b,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let d = w
            .directory(None)
            .with_secret_changes(w.s.apps.secret_changes());
        let first = w
            .driver
            .start(spec_for(identity_of(&live), Vec::new()))
            .await
            .unwrap();
        d.register(a.tenant, first.id).await.unwrap();
        let theirs = w
            .driver
            .start(spec_for(identity_of(&other), Vec::new()))
            .await
            .unwrap();
        d.register(b.tenant, theirs.id).await.unwrap();
        assert_eq!(d.sweep().await, 0, "no secret changed");
        tokio::time::sleep(Duration::from_millis(5)).await;
        let ctx = Context {
            tenant: a.tenant,
            actor: Actor::user(owner),
            scope: None,
            idempotency_key: None,
        };
        w.s.apps
            .set_app_secret(
                &ctx,
                a.app,
                "STRIPE_KEY",
                crate::apps::secrets::SetSecretInput::parse(
                    serde_json::json!({ "value": "sk_test_sweep" }),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(d.sweep().await, 1);
        assert_eq!(
            w.driver.status(a.tenant, first.id).await.unwrap().state,
            InstanceState::Stopped
        );
        assert_ne!(
            w.driver.status(b.tenant, theirs.id).await.unwrap().state,
            InstanceState::Stopped
        );
        assert_eq!(d.instance_of(&query(&live, AppEnv::Preview)), None);
        // A registered instance (its spec's revision unknown) stops too, once the app has
        // secrets: the conservative rule.
        let second = w
            .driver
            .start(spec_for(identity_of(&live), Vec::new()))
            .await
            .unwrap();
        d.register(a.tenant, second.id).await.unwrap();
        assert_eq!(d.sweep().await, 1);
        // An instance the directory starts after the change records the revision and stays.
        let calls = Arc::new(AtomicUsize::new(0));
        let d = w
            .directory(Some(counting_spec(calls.clone())))
            .with_secret_changes(w.s.apps.secret_changes());
        d.upstream(&query(&live, AppEnv::Preview)).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(d.instance_of(&query(&live, AppEnv::Preview)).is_some());
        assert_eq!(d.sweep().await, 0);
    }

    /// Card W-4 (Kimi review, finding 2): a start whose spec was made before a secret change
    /// but whose instance the driver records after it is still stopped by the next sweep.
    #[tokio::test]
    async fn a_start_in_flight_during_a_secret_change_is_stopped_after_it_lands() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        // The spec maker reads (here: is asked) first, then takes a while before the start.
        let slow: SpecMaker = Arc::new(move |row: DeploymentRow| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Some(spec_for(identity_of(&row), Vec::new()))
            })
        });
        let d = w
            .directory(Some(slow))
            .with_secret_changes(w.s.apps.secret_changes());
        let d2 = d.clone();
        let q = query(&row, AppEnv::Preview);
        let request = tokio::spawn(async move { d2.upstream(&q).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let ctx = Context {
            tenant: a.tenant,
            actor: Actor::user(owner),
            scope: None,
            idempotency_key: None,
        };
        w.s.apps
            .set_app_secret(
                &ctx,
                a.app,
                "STRIPE_KEY",
                crate::apps::secrets::SetSecretInput::parse(
                    serde_json::json!({ "value": "sk_test_flight" }),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        request.await.unwrap().unwrap();
        let id = d
            .instance_of(&query(&row, AppEnv::Preview))
            .expect("the start landed");
        assert!(
            w.driver.status(a.tenant, id).await.unwrap().started_at
                > crate::now() - time::Duration::seconds(5)
        );
        assert_eq!(
            d.sweep().await,
            1,
            "the instance holds the values from before the change"
        );
        assert_eq!(d.instance_of(&query(&row, AppEnv::Preview)), None);
    }

    #[tokio::test]
    async fn lookups_are_tenant_bound() {
        let w = world().await;
        let (a, owner_a) = w.tenant_app("acme").await;
        let (b, _) = w.tenant_app("other").await;
        let row = w
            .deployment(
                &a,
                owner_a,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let st = w
            .driver
            .start(spec_for(identity_of(&row), Vec::new()))
            .await
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let d = w.directory(Some(counting_spec(calls.clone())));
        d.register(a.tenant, st.id).await.unwrap();
        // Positive control: the owner's tenant reaches the instance.
        assert!(matches!(
            d.upstream(&query(&row, AppEnv::Preview)).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        // Another tenant with the same app and deployment IDs, another tenant's app, a forged
        // deployment ID: no upstream, no start.
        for q in [
            UpstreamQuery {
                tenant_id: b.tenant,
                ..query(&row, AppEnv::Preview)
            },
            UpstreamQuery {
                app_id: b.app,
                ..query(&row, AppEnv::Preview)
            },
            UpstreamQuery {
                tenant_id: b.tenant,
                app_id: b.app,
                ..query(&row, AppEnv::Preview)
            },
            UpstreamQuery {
                deployment_id: Uuid::now_v7(),
                ..query(&row, AppEnv::Preview)
            },
        ] {
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_static_or_not_serving_deployment_never_starts_an_instance() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let d = w.directory(Some(counting_spec(calls.clone())));
        let cases = [
            (RecordEnv::Preview, DeploymentState::Ready, "static"),
            (RecordEnv::Preview, DeploymentState::Pending, "node22"),
            (RecordEnv::Preview, DeploymentState::Failed, "node22"),
            (RecordEnv::Preview, DeploymentState::Expired, "node22"),
            // A live row that is not the app's live deployment.
            (RecordEnv::Live, DeploymentState::Superseded, "node22"),
        ];
        for (env, state, runtime) in cases {
            let row = w.deployment(&a, owner, env, state, runtime).await;
            let e = match env {
                RecordEnv::Live => AppEnv::Live,
                RecordEnv::Preview => AppEnv::Preview,
            };
            assert_eq!(
                d.upstream(&query(&row, e)).await.unwrap(),
                UpstreamAnswer::NotRunning,
                "{env:?} {state:?} {runtime}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 0);
        // Positive control: a ready node22 preview starts.
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        assert!(matches!(
            d.upstream(&query(&row, AppEnv::Preview)).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
        // Without a spec maker nothing starts.
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        assert_eq!(
            w.directory(None)
                .upstream(&query(&row, AppEnv::Preview))
                .await
                .unwrap(),
            UpstreamAnswer::NotRunning
        );
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_instance_of_another_tenant_is_refused() {
        let w = world().await;
        let (a, owner_a) = w.tenant_app("acme").await;
        let (b, owner_b) = w.tenant_app("other").await;
        let row_a = w
            .deployment(
                &a,
                owner_a,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let row_b = w
            .deployment(
                &b,
                owner_b,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let st_b = w
            .driver
            .start(spec_for(identity_of(&row_b), Vec::new()))
            .await
            .unwrap();
        let d = w.directory(None);
        // B's instance under A's tenant: the driver does not find it.
        assert!(d.register(a.tenant, st_b.id).await.is_err());
        assert_eq!(d.instance_of(&query(&row_a, AppEnv::Preview)), None);
        assert_eq!(
            d.upstream(&query(&row_a, AppEnv::Preview)).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        // A spec maker that names another tenant's deployment is refused before the driver.
        let bad: SpecMaker = {
            let other = identity_of(&row_b);
            Arc::new(move |_row: DeploymentRow| {
                let spec = Some(spec_for(other, Vec::new()));
                Box::pin(async move { spec })
            })
        };
        let d = w.directory(Some(bad));
        assert_eq!(
            d.upstream(&query(&row_a, AppEnv::Preview)).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
        // The driver refuses a wake across tenants too (the second line).
        assert!(matches!(
            w.driver.wake(a.tenant, st_b.id).await,
            Err(RuntimeError::NotFound { .. })
        ));
        // Positive control: B's own registration works.
        d.register(b.tenant, st_b.id).await.unwrap();
        assert!(matches!(
            d.upstream(&query(&row_b, AppEnv::Preview)).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
    }

    /// Card APP-HEAL: a start that finds the image gone asks the image-lost hook. While the
    /// hook says a rebuild runs, the answer is `starting` (never `not_running`, which the
    /// automatic rollback would count), and for [`HEALING_CACHE`] the next requests start
    /// nothing and ask nothing. A hook that rebuilds nothing leaves `not_running`; without a
    /// hook it is `not_running` as before.
    #[tokio::test]
    async fn a_lost_image_answers_starting_while_it_is_rebuilt() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
            .await;
        // The image is lost.
        assert!(
            w.registry
                .delete(
                    ImageRepo {
                        tenant: a.tenant,
                        app: a.app
                    },
                    &digest()
                )
                .await
                .unwrap()
        );
        let asked = Arc::new(AtomicUsize::new(0));
        let hook = |answer: ImageLostAnswer| -> ImageLost {
            let asked = asked.clone();
            let want = row.id;
            Arc::new(move |r: DeploymentRow| {
                assert_eq!(
                    r.id, want,
                    "the hook gets the deployment whose start failed"
                );
                asked.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { answer })
            })
        };
        // Without a hook: not running.
        let calls = Arc::new(AtomicUsize::new(0));
        let plain = w.directory(Some(counting_spec(calls.clone())));
        assert_eq!(
            plain.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        // A hook that rebuilds nothing: not running. The next requests start nothing and ask
        // nothing until its time ends.
        let retry = Duration::from_millis(500);
        let none = w
            .directory(Some(counting_spec(calls.clone())))
            .with_image_lost(hook(ImageLostAnswer::NotRunning(retry)));
        let starts = w.driver.starts.load(Ordering::SeqCst);
        for _ in 0..3 {
            assert_eq!(
                none.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
                UpstreamAnswer::NotRunning
            );
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), starts + 1);
        tokio::time::sleep(retry + Duration::from_millis(50)).await;
        assert_eq!(
            none.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        // The answer holds for the image it was about: a deployment that names another image is
        // tried at once.
        let named = |image: &str| {
            let mut r = row.clone();
            r.image_digest = Some(image.to_owned());
            r
        };
        let (key, old, new) = (
            (row.tenant_id, row.id, Environment::Live),
            named("sha256:old"),
            named("sha256:new"),
        );
        none.inner.note_lost(&key, &old, Duration::from_secs(60));
        assert!(none.inner.lost(&key, &old));
        assert!(!none.inner.lost(&key, &new));
        asked.store(1, Ordering::SeqCst);
        // A hook that rebuilds: starting, and the next requests within the cache start nothing.
        let healing = w
            .directory(Some(counting_spec(calls.clone())))
            .with_image_lost(hook(ImageLostAnswer::Rebuilding));
        assert_eq!(
            healing.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
            UpstreamAnswer::Starting
        );
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let starts = w.driver.starts.load(Ordering::SeqCst);
        for _ in 0..3 {
            assert_eq!(
                healing.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
                UpstreamAnswer::Starting
            );
        }
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), starts);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        // The image is back: after the cache the next request starts it.
        w.registry.push(&identity_of(&row), &digest());
        tokio::time::sleep(HEALING_CACHE + Duration::from_millis(100)).await;
        assert!(matches!(
            healing.upstream(&query(&row, AppEnv::Live)).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    /// Card APP-HEAL (Kimi review): the image of an instance that scaled to zero is lost. The
    /// request does not end as a crash and does not wake for ever: the instance stops, and the
    /// start in its place asks the image-lost hook. Once the image is back the app runs again
    /// under a new instance. So also for a replica that finds the instance in the shared slot.
    #[tokio::test]
    async fn a_lost_image_of_a_sleeping_instance_is_rebuilt_too() {
        for known in [true, false] {
            let w = world().await;
            let (a, owner) = w.tenant_app("acme").await;
            let row = w
                .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
                .await;
            let maker: SpecMaker = Arc::new(|row: DeploymentRow| {
                let mut spec = spec_for(identity_of(&row), Vec::new());
                spec.kind = WorkloadKind::Service(ServiceSpec {
                    port: 3000,
                    health: None,
                    idle_timeout: Some(Duration::from_millis(200)),
                });
                Box::pin(async move { Some(spec) })
            });
            let asked = Arc::new(AtomicUsize::new(0));
            let lost: ImageLost = {
                let asked = asked.clone();
                Arc::new(move |_| {
                    asked.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async { ImageLostAnswer::Rebuilding })
                })
            };
            let first = w
                .directory(Some(maker.clone()))
                .with_image_lost(lost.clone());
            let q = query(&row, AppEnv::Live);
            assert!(matches!(
                first.upstream(&q).await.unwrap(),
                UpstreamAnswer::Ready { .. }
            ));
            let slept = first.instance_of(&q).expect("an instance");
            for _ in 0..500 {
                if w.driver.status(a.tenant, slept).await.unwrap().state
                    == InstanceState::ScaledToZero
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                w.driver.status(a.tenant, slept).await.unwrap().state,
                InstanceState::ScaledToZero
            );
            let repo = ImageRepo {
                tenant: a.tenant,
                app: a.app,
            };
            assert!(w.registry.delete(repo, &digest()).await.unwrap());
            // This process knows the instance, or finds it in the shared slot.
            let d = if known {
                first
            } else {
                w.directory(Some(maker)).with_image_lost(lost)
            };
            // Its stop fails: not running, and the next requests do not wake it (so do not ask
            // the registry) again until the cache ends (Kimi re-check of the fixes).
            *w.driver.failing_stop.lock().unwrap() = Some(slept);
            let wakes = w.driver.wakes.load(Ordering::SeqCst);
            for _ in 0..3 {
                assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
            }
            assert_eq!(w.driver.wakes.load(Ordering::SeqCst), wakes + 1);
            assert_eq!(asked.load(Ordering::SeqCst), 0);
            *w.driver.failing_stop.lock().unwrap() = None;
            tokio::time::sleep(HEALING_CACHE + Duration::from_millis(100)).await;
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
            assert_eq!(asked.load(Ordering::SeqCst), 1, "known: {known}");
            assert!(
                matches!(
                    w.driver.status(a.tenant, slept).await,
                    Ok(InstanceStatus {
                        state: InstanceState::Stopped,
                        ..
                    }) | Err(RuntimeError::NotFound { .. })
                ),
                "the instance without an image stops"
            );
            // Within the cache nothing starts and nothing is asked.
            let starts = w.driver.starts.load(Ordering::SeqCst);
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
            assert_eq!(w.driver.starts.load(Ordering::SeqCst), starts);
            w.registry.push(&identity_of(&row), &digest());
            tokio::time::sleep(HEALING_CACHE + Duration::from_millis(100)).await;
            assert!(matches!(
                d.upstream(&q).await.unwrap(),
                UpstreamAnswer::Ready { .. }
            ));
            assert_ne!(d.instance_of(&q), Some(slept));
            assert_eq!(asked.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn a_stopped_instance_starts_once_for_many_requests_and_a_crash_is_reported() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let d = w.directory(Some(counting_spec(calls.clone())));
        let st = w
            .driver
            .start(spec_for(identity_of(&row), Vec::new()))
            .await
            .unwrap();
        d.register(a.tenant, st.id).await.unwrap();
        w.driver.stop(a.tenant, st.id).await.unwrap();
        let q = query(&row, AppEnv::Preview);
        let answers = futures::future::join_all((0..20).map(|_| d.upstream(&q))).await;
        for a in answers {
            assert!(matches!(a.unwrap(), UpstreamAnswer::Ready { .. }));
        }
        // One start at seeding, one for the twenty requests.
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_ne!(d.instance_of(&q), Some(st.id));
        // A crashed instance is replaced by the next request (card SANDBOX-2, RUNTIME-2: design
        // 9.10 asks for "restart on crash with backoff"; before, this test held `crashed` and no
        // restart). The second crash in a row waits: `crashed`, and nothing starts.
        let crashing = w
            .driver
            .start(spec_for(identity_of(&row), vec!["exit:1".into()]))
            .await
            .unwrap();
        d.register(a.tenant, crashing.id).await.unwrap();
        for _ in 0..100 {
            if matches!(
                w.driver.status(a.tenant, crashing.id).await.unwrap().state,
                InstanceState::Exited(_)
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let answers = futures::future::join_all((0..20).map(|_| d.upstream(&q))).await;
        for a in answers {
            assert!(matches!(a.unwrap(), UpstreamAnswer::Ready { .. }));
        }
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 4, "one restart");
        assert_ne!(d.instance_of(&q), Some(crashing.id));
        let again = w
            .driver
            .start(spec_for(identity_of(&row), vec!["exit:1".into()]))
            .await
            .unwrap();
        d.register(a.tenant, again.id).await.unwrap();
        wait_exited(&w.driver, a.tenant, again.id).await;
        for _ in 0..3 {
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Crashed);
        }
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 5, "no restart yet");
        // RELIABILITY-6: the app ended itself, so the gateway counts it; "not running" is the
        // platform's and is not counted.
        assert_eq!(
            d.upstream_told(&q).await.unwrap(),
            UpstreamAnswer::Crashed.into()
        );
        let other = query(&row, AppEnv::Live);
        assert_eq!(
            d.upstream_told(&other).await.unwrap(),
            UpstreamTold {
                answer: UpstreamAnswer::NotRunning,
                platform_fault: true
            }
        );
    }

    /// A spec with a health check and `steps` (backlog P-91).
    fn checked_spec(identity: WorkloadIdentity, steps: &[&str]) -> WorkloadSpec {
        let mut spec = spec_for(identity, steps.iter().map(|s| (*s).to_owned()).collect());
        if let WorkloadKind::Service(s) = &mut spec.kind {
            s.health = Some(crate::runtime::HealthCheck {
                path: "/healthz".into(),
                interval: Duration::from_millis(100),
                failure_threshold: 3,
            });
        }
        spec
    }

    /// Backlog P-91: an app that runs but has not passed its health check gets no request, after
    /// a start and at a replica that finds it running; the request waits as at a wake. A request
    /// whose wait ends first gets `starting`.
    #[tokio::test]
    async fn a_start_waits_for_the_health_check() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let q = query(&row, AppEnv::Preview);
        let spec: SpecMaker = Arc::new(|row: DeploymentRow| {
            let spec = Some(checked_spec(identity_of(&row), &["sleep:1000", "serve"]));
            Box::pin(async move { spec })
        });
        let d = w.directory(Some(spec.clone()));
        let hasty = w
            .directory(Some(spec))
            .with_wait(Duration::from_millis(100));
        let began = std::time::Instant::now();
        assert_eq!(hasty.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        // It runs now (the program sleeps). A server that knows the instance holds it too.
        let running = w.driver.instances_of(&identity_of(&row)).await.unwrap();
        assert_eq!(running.len(), 1);
        let knows = w.directory(None).with_wait(Duration::from_millis(100));
        knows.register(a.tenant, running[0]).await.unwrap();
        assert_eq!(knows.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        // And so does one that finds it by the shared slot.
        assert!(matches!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        assert!(began.elapsed() >= Duration::from_millis(1000), "sent early");
        let id = d.instance_of(&q).unwrap();
        let st = w.driver.status(a.tenant, id).await.unwrap();
        assert_eq!(st.health, crate::runtime::Health::Healthy);
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
    }

    /// Backlog P-91: the wait ends with the driver's first result, also a bad one: an app whose
    /// check fails gets requests as before (its visitors see the app's own answer), and an
    /// instance without a health check is never held.
    #[tokio::test]
    async fn an_unhealthy_app_and_one_without_a_check_are_not_held() {
        for (steps, checked) in [("unhealthy", true), ("serve", false)] {
            let w = world().await;
            let (a, owner) = w.tenant_app("acme").await;
            let row = w
                .deployment(
                    &a,
                    owner,
                    RecordEnv::Preview,
                    DeploymentState::Ready,
                    "node22",
                )
                .await;
            let spec: SpecMaker = Arc::new(move |row: DeploymentRow| {
                let id = identity_of(&row);
                let spec = Some(if checked {
                    checked_spec(id, &[steps])
                } else {
                    spec_for(id, vec!["sleep:60000".into()])
                });
                Box::pin(async move { spec })
            });
            let d = w.directory(Some(spec));
            assert!(
                matches!(
                    d.upstream(&query(&row, AppEnv::Preview)).await.unwrap(),
                    UpstreamAnswer::Ready { .. }
                ),
                "{steps}"
            );
        }
    }

    /// Review of APP-KEYS: a start that takes most of a flight leaves its health check less time,
    /// never an answer `not running`: the flight ends with the instance, so the slot keeps it and
    /// the next request waits for the same one.
    #[tokio::test]
    async fn a_slow_start_and_a_slow_health_check_are_never_not_running() {
        // Also when the runtime stops answering while the health check runs.
        for (starting, silent) in [(35, false), (57, false), (0, true)] {
            let w = world().await;
            let (a, owner) = w.tenant_app("acme").await;
            let row = w
                .deployment(
                    &a,
                    owner,
                    RecordEnv::Preview,
                    DeploymentState::Ready,
                    "node22",
                )
                .await;
            let q = query(&row, AppEnv::Preview);
            let spec: SpecMaker = Arc::new(|row: DeploymentRow| {
                let spec = Some(checked_spec(identity_of(&row), &["serve"]));
                Box::pin(async move { spec })
            });
            // A request that waits for the whole flight sees its outcome.
            let d = w.directory(Some(spec)).with_wait(FLIGHT_LIMIT * 2);
            *w.driver.slow.lock().unwrap() =
                Some((Duration::from_secs(starting), Duration::from_secs(100)));
            w.driver.silent_warming.store(silent, Ordering::SeqCst);
            tokio::time::pause();
            assert_eq!(
                d.upstream(&q).await.unwrap(),
                UpstreamAnswer::Starting,
                "running after {starting} s, no health result yet, silent: {silent}"
            );
            w.driver.silent_warming.store(false, Ordering::SeqCst);
            let id = d.instance_of(&q).expect("the slot keeps the instance");
            assert!(matches!(
                d.upstream(&q).await.unwrap(),
                UpstreamAnswer::Ready { .. }
            ));
            assert_eq!(d.instance_of(&q), Some(id));
            assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
            tokio::time::resume();
        }
    }

    /// Waits until the instance ended by itself.
    async fn wait_exited(driver: &Counting, tenant: TenantId, id: InstanceId) {
        for _ in 0..500 {
            if matches!(
                driver.status(tenant, id).await.unwrap().state,
                InstanceState::Exited(_)
            ) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the instance did not end");
    }

    /// Card SANDBOX-2 (RUNTIME-2): an app that crashes at every start follows the backoff,
    /// whichever replica gets the request: the first crash is replaced at once, the next one
    /// only after its wait; and a replica that does not know the instance yet follows the same
    /// state.
    #[tokio::test]
    async fn a_crash_loop_follows_the_backoff_on_every_replica() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
            .await;
        let wait = Duration::from_millis(1500);
        let policy = RestartPolicy {
            crash: [wait; 4],
            platform: Duration::ZERO,
            quiet: Duration::from_secs(600),
        };
        // Crashes right after its start.
        let maker: SpecMaker = Arc::new(|row: DeploymentRow| {
            let spec = spec_for(identity_of(&row), vec!["exit:1".into()]);
            Box::pin(async move { Some(spec) })
        });
        let q = query(&row, AppEnv::Live);
        let one = w.directory(Some(maker.clone())).with_restarts(policy);
        let two = w.directory(Some(maker.clone())).with_restarts(policy);
        let starts = || w.driver.starts.load(Ordering::SeqCst);
        // The first start, and its crash.
        one.upstream(&q).await.unwrap();
        let first = one.instance_of(&q).expect("the first instance");
        wait_exited(&w.driver, a.tenant, first).await;
        assert_eq!(starts(), 1);
        // Another replica replaces it at once.
        two.upstream(&q).await.unwrap();
        let restarted = tokio::time::Instant::now();
        assert_eq!(starts(), 2, "the first crash is replaced at once");
        let second = two.instance_of(&q).expect("the second instance");
        assert_ne!(second, first);
        wait_exited(&w.driver, a.tenant, second).await;
        // Now every replica waits, one that never saw the app too.
        let three = w.directory(Some(maker)).with_restarts(policy);
        for d in [&one, &two, &three] {
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Crashed);
        }
        assert!(
            restarted.elapsed() < wait,
            "the machine is too slow for this test's wait"
        );
        assert_eq!(starts(), 2, "a restart before its time");
        tokio::time::sleep_until(restarted + wait + Duration::from_millis(100)).await;
        three.upstream(&q).await.unwrap();
        assert_eq!(starts(), 3, "no restart after the wait");
    }

    /// Card SANDBOX-2 (Kimi review, finding 4): the restart of a crashed app is admitted once, so
    /// a start that fails after it must not be tried again by every request.
    #[tokio::test]
    async fn a_start_that_fails_is_not_tried_again_at_every_request() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
            .await;
        let wait = Duration::from_millis(1500);
        let d = w
            .directory(Some(counting_spec(Arc::new(AtomicUsize::new(0)))))
            .with_restarts(RestartPolicy {
                platform: wait,
                ..RestartPolicy::default()
            });
        let q = query(&row, AppEnv::Live);
        let crashed = w
            .driver
            .start(spec_for(identity_of(&row), vec!["exit:1".into()]))
            .await
            .unwrap();
        d.register(a.tenant, crashed.id).await.unwrap();
        wait_exited(&w.driver, a.tenant, crashed.id).await;
        w.driver.failing_starts.store(true, Ordering::SeqCst);
        assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
        let failed = tokio::time::Instant::now();
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 2);
        for _ in 0..10 {
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        }
        assert!(failed.elapsed() < wait, "the machine is too slow");
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 2, "a start storm");
        w.driver.failing_starts.store(false, Ordering::SeqCst);
        tokio::time::sleep_until(failed + wait + Duration::from_millis(100)).await;
        assert!(matches!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
    }

    /// Card SANDBOX-2 (independent Kimi review, finding 4): a start whose instance ran but whose
    /// end the store did not take is a failed start too: its instance stops, and the next
    /// requests start nothing until the wait has passed.
    #[tokio::test]
    async fn a_start_that_cannot_be_recorded_is_not_tried_again_at_every_request() {
        let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let w = Replicas::new(
            vec![store.clone()],
            TenantId::new(),
            UserId::new(),
            NodeId::new(),
        )
        .await;
        let row = w.row().await;
        let wait = Duration::from_millis(1500);
        let d = w.replica(0, None).with_restarts(RestartPolicy {
            platform: wait,
            ..RestartPolicy::default()
        });
        let q = query(&row, AppEnv::Preview);
        store.fail_sandbox_start_ends(1);
        assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
        let failed = tokio::time::Instant::now();
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1);
        for _ in 0..10 {
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        }
        assert!(failed.elapsed() < wait, "the machine is too slow");
        assert_eq!(w.driver.starts.load(Ordering::SeqCst), 1, "a start storm");
        tokio::time::sleep_until(failed + wait + Duration::from_millis(100)).await;
        assert!(matches!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
    }

    /// Card SANDBOX-2 (RUNTIME-2): an end that the platform caused (here a job limit, which the
    /// memory driver reports as `TimedOut`) is no crash: the answer is never `crashed`, the next
    /// request starts the app again also right after a crash, and it is not recorded as one.
    #[tokio::test]
    async fn an_end_that_the_platform_caused_starts_again_and_is_no_crash() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
            .await;
        let hour = Duration::from_secs(3600);
        let policy = RestartPolicy {
            crash: [hour; 4],
            platform: Duration::ZERO,
            quiet: hour,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let d = w
            .directory(Some(counting_spec(calls)))
            .with_restarts(policy);
        let q = query(&row, AppEnv::Live);
        let ended = |job: bool| {
            let w = &w;
            let d = d.clone();
            let row = row.clone();
            async move {
                let mut spec = spec_for(identity_of(&row), vec!["exit:1".into()]);
                if job {
                    spec.command = vec!["sleep:5000".into()];
                    spec.kind = WorkloadKind::Job(crate::runtime::JobSpec {
                        timeout: Duration::from_millis(20),
                    });
                }
                let id = w.driver.start(spec).await.unwrap().id;
                d.register(row.tenant_id, id).await.unwrap();
                wait_exited(&w.driver, row.tenant_id, id).await;
                id
            }
        };
        let crashed = ended(false).await;
        assert!(matches!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        // Right after that restart: a crash would wait an hour, this end does not.
        let killed = ended(true).await;
        assert!(matches!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        assert_ne!(d.instance_of(&q), Some(killed));
        let last =
            w.s.apps
                .store()
                .last_sandbox_crash(a.tenant, row.id, RecordEnv::Live)
                .await
                .unwrap();
        assert_eq!(last.map(|c| c.0), Some(crashed.0));
        // Not yet due: `starting`, never `crashed`.
        let d = w
            .directory(Some(counting_spec(Arc::new(AtomicUsize::new(0)))))
            .with_restarts(RestartPolicy {
                platform: hour,
                ..policy
            });
        let waiting = {
            let mut spec = spec_for(identity_of(&row), vec!["sleep:5000".into()]);
            spec.kind = WorkloadKind::Job(crate::runtime::JobSpec {
                timeout: Duration::from_millis(20),
            });
            w.driver.start(spec).await.unwrap().id
        };
        d.register(a.tenant, waiting).await.unwrap();
        wait_exited(&w.driver, a.tenant, waiting).await;
        assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
    }

    #[tokio::test]
    async fn an_instance_that_scaled_to_zero_is_woken_once() {
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let mut spec = spec_for(identity_of(&row), Vec::new());
        spec.kind = WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: None,
            idle_timeout: Some(Duration::from_millis(200)),
        });
        let st = w.driver.start(spec).await.unwrap();
        let d = w.directory(None);
        d.register(a.tenant, st.id).await.unwrap();
        for _ in 0..200 {
            if w.driver.status(a.tenant, st.id).await.unwrap().state == InstanceState::ScaledToZero
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            w.driver.status(a.tenant, st.id).await.unwrap().state,
            InstanceState::ScaledToZero
        );
        let q = query(&row, AppEnv::Preview);
        let answers = futures::future::join_all((0..10).map(|_| d.upstream(&q))).await;
        for a in answers {
            assert!(matches!(a.unwrap(), UpstreamAnswer::Ready { .. }));
        }
        assert_eq!(w.driver.wakes.load(Ordering::SeqCst), 1);
        assert_eq!(d.instance_of(&q), Some(st.id));
    }

    // ---------------------------------------------------------------- card I6-15: replicas

    /// Server replicas over one store and one runtime: each has its own directory (its own
    /// map), as each server process does.
    struct Replicas {
        stores: Vec<Arc<dyn AppStore>>,
        registry: Arc<MemoryRegistry>,
        driver: Arc<Counting>,
        tenant: TenantId,
        user: UserId,
        app: NodeId,
        /// The usage caps that every directory of [`Self::replica`] asks; `None`: no caps.
        caps: Arc<Mutex<Option<CapCheck>>>,
    }

    impl Replicas {
        async fn new(
            stores: Vec<Arc<dyn AppStore>>,
            tenant: TenantId,
            user: UserId,
            app: NodeId,
        ) -> Self {
            let registry = MemoryRegistry::new();
            let ctx = Context {
                tenant,
                actor: Actor::user(user),
                scope: None,
                idempotency_key: None,
            };
            let slug = format!("one-{}", &Uuid::now_v7().simple().to_string()[20..]);
            stores[0]
                .insert_app(&ctx, crate::apps::store::conformance::app(app, &slug))
                .await
                .unwrap()
                .unwrap();
            Self {
                stores,
                driver: Arc::new(Counting::new(registry.clone())),
                registry,
                tenant,
                user,
                app,
                caps: Arc::default(),
            }
        }

        /// A ready node22 preview.
        async fn row(&self) -> DeploymentRow {
            let ctx = Context {
                tenant: self.tenant,
                actor: Actor::user(self.user),
                scope: None,
                idempotency_key: None,
            };
            let mut d = crate::apps::store::conformance::deployment(
                self.app,
                RecordEnv::Preview,
                DeploymentState::Ready,
            );
            d.manifest = Some(serde_json::json!({ "runtime": "node22", "start": "x" }));
            let row = self.stores[0].insert_deployment(&ctx, d).await.unwrap();
            self.registry.push(&identity_of(&row), &digest());
            row
        }

        /// Publishes or rolls back a node22 live deployment on `self.app`.
        async fn release(
            &self,
            expected_live: Option<Uuid>,
            kind: ReleaseKind,
            rollback: Option<RollbackDetails>,
        ) -> DeploymentRow {
            let ctx = Context {
                tenant: self.tenant,
                actor: Actor::user(self.user),
                scope: None,
                idempotency_key: None,
            };
            let mut d = crate::apps::store::conformance::deployment(
                self.app,
                RecordEnv::Live,
                DeploymentState::Live,
            );
            d.manifest = Some(serde_json::json!({ "runtime": "node22", "start": "x" }));
            let row = self.stores[0]
                .release(
                    &ctx,
                    d,
                    Release {
                        kind,
                        expected_live,
                        restored_from: None,
                        rollback_of: if kind == ReleaseKind::Rollback {
                            expected_live
                        } else {
                            None
                        },
                        approval_id: None,
                        migrations_applied: 0,
                        rollback,
                    },
                )
                .await
                .unwrap()
                .deployment;
            self.registry.push(&identity_of(&row), &digest());
            row
        }

        /// Replica `n`; its starts scale to zero after `idle`.
        fn replica(&self, n: usize, idle: Option<Duration>) -> SandboxDirectory {
            let spec: SpecMaker = Arc::new(move |row: DeploymentRow| {
                let mut spec = spec_for(identity_of(&row), Vec::new());
                spec.kind = WorkloadKind::Service(ServiceSpec {
                    port: 3000,
                    health: None,
                    idle_timeout: idle,
                });
                Box::pin(async move { Some(spec) })
            });
            self.replica_of(n, spec)
        }

        /// The gate of replica `n`, with the caps of the test.
        fn gate(&self, n: usize) -> RunGate {
            let caps = self.caps.clone();
            RunGate::new(
                self.stores[n % self.stores.len()].clone(),
                Arc::new(move |tenant, env| {
                    let caps = caps.lock().unwrap();
                    caps.as_ref().is_some_and(|c| c(tenant, env))
                }),
            )
        }

        /// Replica `n` that starts what `spec` makes.
        fn replica_of(&self, n: usize, spec: SpecMaker) -> SandboxDirectory {
            let locator: Locator = Arc::new(|st: &InstanceStatus| {
                Some(Upstream {
                    host: format!("sandbox-{}.internal", st.id.0.simple()),
                    port: 3000,
                })
            });
            SandboxDirectory::new(self.gate(n), self.driver.clone(), locator)
                .with_wait(Duration::from_secs(10))
                .with_spec_maker(spec)
        }

        fn starts(&self) -> usize {
            self.driver.starts.load(Ordering::SeqCst)
        }

        /// The instance the shared slot names.
        async fn running(&self, row: &DeploymentRow) -> Vec<InstanceId> {
            let mut ids = Vec::new();
            if let Some(slot) = self.stores[0]
                .sandbox_slot(self.tenant, row.id, RecordEnv::Preview)
                .await
                .unwrap()
            {
                ids.extend(slot.instance.map(InstanceId));
            }
            ids
        }
    }

    fn ready_url(id: InstanceId) -> UpstreamAnswer {
        UpstreamAnswer::Ready {
            url: format!("http://sandbox-{}.internal:3000", id.0.simple()),
        }
    }

    /// Card I6-15: two replicas racing to start one deployment end with one instance; a
    /// replica that loses uses the winner's; a restarted replica and a crashed start leave
    /// one; a start that ends after its slot was taken over stops its own instance; scale to
    /// zero and wake work across replicas.
    async fn one_instance_across_replicas(r: Replicas) {
        let q = |row: &DeploymentRow| query(row, AppEnv::Preview);

        // 1. A start in progress on replica 1: replica 2 waits for it and starts nothing,
        //    then uses the winner's instance.
        let row = r.row().await;
        let (d1, d2) = (r.replica(0, None), r.replica(1, None));
        let before = r.starts();
        r.driver.hold_first.store(true, Ordering::SeqCst);
        let first = tokio::spawn({
            let (d1, q) = (d1.clone(), q(&row));
            async move { d1.upstream(&q).await }
        });
        r.driver.entered.notified().await;
        let d2_short = r.replica(1, None).with_wait(Duration::from_millis(300));
        assert_eq!(
            d2_short.upstream(&q(&row)).await.unwrap(),
            UpstreamAnswer::Starting
        );
        assert_eq!(r.starts(), before + 1, "replica 2 started nothing");
        r.driver.release.notify_one();
        let won = first.await.unwrap().unwrap();
        let id = d1
            .instance_of(&q(&row))
            .expect("replica 1 holds the instance");
        assert_eq!(won, ready_url(id));
        assert_eq!(d2.upstream(&q(&row)).await.unwrap(), ready_url(id));
        assert_eq!(d2_short.upstream(&q(&row)).await.unwrap(), ready_url(id));
        assert_eq!(d2.instance_of(&q(&row)), Some(id));
        assert_eq!(r.starts(), before + 1);
        assert_eq!(r.running(&row).await, vec![id]);

        // 2. Many requests at once over both replicas: one start.
        let row = r.row().await;
        let before = r.starts();
        let answers = futures::future::join_all((0..20).map(|i| {
            let d = if i % 2 == 0 { d1.clone() } else { d2.clone() };
            let q = q(&row);
            async move { d.upstream(&q).await.unwrap() }
        }))
        .await;
        let id = d1.instance_of(&q(&row)).expect("one instance");
        assert_eq!(d2.instance_of(&q(&row)), Some(id));
        for a in answers {
            assert_eq!(a, ready_url(id));
        }
        assert_eq!(r.starts(), before + 1);

        // 3. A restarted replica (an empty map) uses the slot's instance.
        let d3 = r.replica(0, None);
        assert_eq!(d3.instance_of(&q(&row)), None);
        assert_eq!(d3.upstream(&q(&row)).await.unwrap(), ready_url(id));
        assert_eq!(r.starts(), before + 1);

        // 4. A stopped instance is replaced once, whichever replica sees it first; the other
        //    replica follows the slot.
        r.driver.stop(r.tenant, id).await.unwrap();
        let answers = futures::future::join_all([d1.clone(), d2.clone(), d3.clone()].map(|d| {
            let q = q(&row);
            async move { d.upstream(&q).await.unwrap() }
        }))
        .await;
        let next = d1.instance_of(&q(&row)).expect("replaced");
        assert_ne!(next, id);
        assert!(answers.iter().all(|a| *a == ready_url(next)), "{answers:?}");
        assert_eq!(r.starts(), before + 2);

        // 5. A replica crashed after it claimed the slot and before it made the instance (its
        //    lease ran out): another replica finds the instance not made and starts one.
        let row = r.row().await;
        let crashed = SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: Duration::ZERO,
            replaces: None,
            abandoned: None,
        };
        assert_eq!(
            r.stores[0]
                .claim_sandbox_slot(r.tenant, row.id, RecordEnv::Preview, crashed)
                .await
                .unwrap(),
            None
        );
        let before = r.starts();
        let answer = d2.upstream(&q(&row)).await.unwrap();
        let id = d2.instance_of(&q(&row)).expect("started");
        assert_ne!(id.0, crashed.pending);
        assert_eq!(answer, ready_url(id));
        assert_eq!(r.starts(), before + 1);
        assert_eq!(r.running(&row).await, vec![id]);

        // 6. A replica crashed after it made the instance (Kimi re-check: a half-made run
        //    can look running): another replica stops it and starts one of its own.
        let row = r.row().await;
        let crashed = SlotClaim {
            pending: Uuid::now_v7(),
            ..crashed
        };
        r.stores[0]
            .claim_sandbox_slot(r.tenant, row.id, RecordEnv::Preview, crashed)
            .await
            .unwrap();
        r.driver
            .start_as(
                spec_for(identity_of(&row), Vec::new()),
                InstanceId(crashed.pending),
            )
            .await
            .unwrap();
        let before = r.starts();
        let answer = d1.upstream(&q(&row)).await.unwrap();
        let id = d1.instance_of(&q(&row)).expect("taken over");
        assert_ne!(id.0, crashed.pending);
        assert_eq!(answer, ready_url(id));
        assert_eq!(r.starts(), before + 1);
        assert_eq!(
            r.driver
                .status(r.tenant, InstanceId(crashed.pending))
                .await
                .unwrap()
                .state,
            InstanceState::Stopped,
            "the abandoned instance does not run beside the new one"
        );
        assert_eq!(r.running(&row).await, vec![id]);
        // The driver refuses a second start with the same ID.
        assert!(
            r.driver
                .start_as(
                    spec_for(identity_of(&row), Vec::new()),
                    InstanceId(crashed.pending),
                )
                .await
                .is_err()
        );

        // 6b. A crashed start whose instance was made but failed (Kimi review of I6-15,
        //     finding 2): it is replaced, never adopted as the slot's instance.
        let row = r.row().await;
        let crashed = SlotClaim {
            pending: Uuid::now_v7(),
            ..crashed
        };
        r.stores[0]
            .claim_sandbox_slot(r.tenant, row.id, RecordEnv::Preview, crashed)
            .await
            .unwrap();
        let failed = InstanceId(crashed.pending);
        r.driver
            .start_as(spec_for(identity_of(&row), vec!["exit:1".into()]), failed)
            .await
            .unwrap();
        for _ in 0..300 {
            if matches!(
                r.driver.status(r.tenant, failed).await.unwrap().state,
                InstanceState::Exited(_)
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let before = r.starts();
        let answer = d2.upstream(&q(&row)).await.unwrap();
        let id = d2.instance_of(&q(&row)).expect("replaced");
        assert_ne!(id, failed);
        assert_eq!(answer, ready_url(id));
        assert_eq!(r.starts(), before + 1);
        assert_eq!(r.running(&row).await, vec![id]);

        // 7. A start that outlives its lease: another replica takes the slot over (the
        //    instance was not made yet), and the late start stops its own instance.
        let row = r.row().await;
        let late = r.replica(0, None).with_lease(Duration::ZERO);
        r.driver.hold_first.store(true, Ordering::SeqCst);
        let slow = tokio::spawn({
            let (late, q) = (late.clone(), q(&row));
            async move { late.upstream(&q).await }
        });
        r.driver.entered.notified().await;
        let pending = r.stores[0]
            .sandbox_slot(r.tenant, row.id, RecordEnv::Preview)
            .await
            .unwrap()
            .and_then(|s| s.pending)
            .map(InstanceId)
            .expect("the late start's pending instance");
        let answer = d2.upstream(&q(&row)).await.unwrap();
        let winner = d2.instance_of(&q(&row)).expect("taken over");
        assert_ne!(winner, pending);
        assert_eq!(answer, ready_url(winner));
        r.driver.release.notify_one();
        assert_eq!(slow.await.unwrap().unwrap(), UpstreamAnswer::NotRunning);
        assert_eq!(
            r.driver.status(r.tenant, pending).await.unwrap().state,
            InstanceState::Stopped
        );
        assert_eq!(r.running(&row).await, vec![winner]);
        assert_eq!(late.upstream(&q(&row)).await.unwrap(), ready_url(winner));

        // 8. Scale to zero and wake across replicas: one wake, no second start.
        let row = r.row().await;
        let (z1, z2) = (
            r.replica(0, Some(Duration::from_millis(200))),
            r.replica(1, Some(Duration::from_millis(200))),
        );
        z1.upstream(&q(&row)).await.unwrap();
        let id = z1.instance_of(&q(&row)).expect("started");
        for _ in 0..300 {
            if r.driver.status(r.tenant, id).await.unwrap().state == InstanceState::ScaledToZero {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            r.driver.status(r.tenant, id).await.unwrap().state,
            InstanceState::ScaledToZero
        );
        let (starts, wakes) = (r.starts(), r.driver.wakes.load(Ordering::SeqCst));
        assert_eq!(z2.upstream(&q(&row)).await.unwrap(), ready_url(id));
        assert_eq!(z2.instance_of(&q(&row)), Some(id));
        assert_eq!(r.starts(), starts);
        assert_eq!(r.driver.wakes.load(Ordering::SeqCst), wakes + 1);
        assert_eq!(z1.upstream(&q(&row)).await.unwrap(), ready_url(id));

        // 9. A driver that does not honour the chosen ID (Kimi review of I6-15, finding 1):
        //    its instance stops and the slot stays free, so no instance hides from the slot.
        let row = r.row().await;
        r.driver.ignore_ids.store(true, Ordering::SeqCst);
        let before = r.starts();
        assert_eq!(
            d1.upstream(&q(&row)).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        r.driver.ignore_ids.store(false, Ordering::SeqCst);
        assert_eq!(r.starts(), before + 1);
        let slot = r.stores[0]
            .sandbox_slot(r.tenant, row.id, RecordEnv::Preview)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((slot.instance, slot.pending), (None, None));
        let id = match d1.upstream(&q(&row)).await.unwrap() {
            UpstreamAnswer::Ready { .. } => d1.instance_of(&q(&row)).unwrap(),
            other => panic!("{other:?}"),
        };
        assert_eq!(r.running(&row).await, vec![id]);

        // 10. Reconciliation (Kimi re-checks 2 and 3): a stalled replica's start that went on
        //     after its takeover (its replica then crashed) is stopped by the sweep; an
        //     instance the slot never named (the previous release's) is left alone until its
        //     deployment no longer serves; a pending start the slot names is not stopped.
        let row10 = r.row().await;
        let stalled = SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: Duration::ZERO,
            replaces: None,
            abandoned: None,
        };
        r.stores[0]
            .claim_sandbox_slot(r.tenant, row10.id, RecordEnv::Preview, stalled)
            .await
            .unwrap();
        // The takeover finds nothing made yet and starts its own instance.
        d1.upstream(&q(&row10)).await.unwrap();
        let current = d1.instance_of(&q(&row10)).expect("taken over");
        // The stalled start goes on and makes its instance; its replica crashes.
        let stale = r
            .driver
            .start_as(
                spec_for(identity_of(&row10), Vec::new()),
                InstanceId(stalled.pending),
            )
            .await
            .unwrap()
            .id;
        let unnamed = r
            .driver
            .start_as(spec_for(identity_of(&row10), Vec::new()), InstanceId::new())
            .await
            .unwrap()
            .id;
        assert_eq!(d1.sweep().await, 1, "the stale instance only");
        let state = |i: InstanceId| {
            let d = r.driver.clone();
            let t = r.tenant;
            async move { d.status(t, i).await.unwrap().state }
        };
        assert_eq!(state(stale).await, InstanceState::Stopped);
        assert_ne!(state(current).await, InstanceState::Stopped);
        assert_ne!(state(unnamed).await, InstanceState::Stopped);
        assert_ne!(state(id).await, InstanceState::Stopped);
        // The deployment no longer serves: every live instance of it stops.
        assert!(
            r.stores[0]
                .set_deployment_state(r.tenant, row10.id, DeploymentState::Superseded)
                .await
                .unwrap()
        );
        assert_eq!(d1.sweep().await, 2, "its instance and the unnamed one");
        assert_eq!(state(current).await, InstanceState::Stopped);
        assert_eq!(state(unnamed).await, InstanceState::Stopped);
        assert_ne!(state(id).await, InstanceState::Stopped);
        // 10b. Kimi re-check 4: a holder that already ended still cleans up when its
        //      deployment no longer serves (an unnamed instance too), and a failed stop keeps
        //      the key so that the next sweep tries again, without a request.
        let row11 = r.row().await;
        d1.upstream(&q(&row11)).await.unwrap();
        let ended = d1.instance_of(&q(&row11)).expect("started");
        r.driver.stop(r.tenant, ended).await.unwrap();
        let unnamed = r
            .driver
            .start_as(spec_for(identity_of(&row11), Vec::new()), InstanceId::new())
            .await
            .unwrap()
            .id;
        assert_eq!(
            d1.sweep().await,
            0,
            "it still serves: the unnamed one is left"
        );
        assert!(
            r.stores[0]
                .set_deployment_state(r.tenant, row11.id, DeploymentState::Superseded)
                .await
                .unwrap()
        );
        *r.driver.failing_stop.lock().unwrap() = Some(unnamed);
        assert_eq!(d1.sweep().await, 0, "the stop failed");
        assert_ne!(state(unnamed).await, InstanceState::Stopped);
        assert_eq!(
            d1.instance_of(&q(&row11)),
            Some(ended),
            "kept for the next sweep"
        );
        *r.driver.failing_stop.lock().unwrap() = None;
        assert_eq!(d1.sweep().await, 1);
        assert_eq!(state(unnamed).await, InstanceState::Stopped);
        assert_eq!(d1.instance_of(&q(&row11)), None, "cleaned up: the key goes");
        assert_eq!(d1.sweep().await, 0);

        let pending = SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: Duration::from_secs(60),
            replaces: Some(id.0),
            abandoned: None,
        };
        let other = r.row().await;
        r.stores[0]
            .claim_sandbox_slot(r.tenant, other.id, RecordEnv::Preview, pending)
            .await
            .unwrap();
        r.driver
            .start_as(
                spec_for(identity_of(&other), Vec::new()),
                InstanceId(pending.pending),
            )
            .await
            .unwrap();
        let held = r.replica(1, None);
        held.register(r.tenant, InstanceId(pending.pending))
            .await
            .unwrap();
        r.stores[0]
            .claim_sandbox_slot(
                r.tenant,
                other.id,
                RecordEnv::Preview,
                SlotClaim {
                    replaces: Some(pending.pending),
                    ..pending
                },
            )
            .await
            .unwrap();
        let before = r.starts();
        // The other deployment's slot names its instance as pending (a start in progress):
        // the sweep leaves it.
        assert_eq!(held.sweep().await, 0);
        assert_ne!(
            r.driver
                .status(r.tenant, InstanceId(pending.pending))
                .await
                .unwrap()
                .state,
            InstanceState::Stopped
        );
        assert_eq!(r.starts(), before);
        let starts = r.starts();

        // 11. Another tenant reaches no slot: same deployment ID, its own tenant.
        let other = UpstreamQuery {
            tenant_id: TenantId::new(),
            ..q(&row)
        };
        assert_eq!(
            d1.upstream(&other).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
        assert_eq!(r.starts(), starts);
    }

    /// Card LIM-1: the workspace limit across replicas. Two replicas racing for the last place
    /// start one instance; a wake needs a place too; an instance that scaled to zero still
    /// counts until a sweep sees it idle (or its time runs out), then frees its place; a running
    /// instance keeps serving at the limit; another tenant's instances never count.
    async fn workspace_limit_across_replicas(r: Replicas) {
        let q = |row: &DeploymentRow| query(row, AppEnv::Preview);
        let limit = SandboxLimit {
            max: 1,
            active_for: Duration::from_secs(600),
            refresh: Duration::from_millis(50),
        };
        let idle = Some(Duration::from_millis(200));
        let (d1, d2) = (
            r.replica(0, idle).with_limit(limit),
            r.replica(1, idle).with_limit(limit),
        );
        let (a, b) = (r.row().await, r.row().await);
        let before = r.starts();

        // 1. A race for the last place: one starts, the other is refused, nothing else starts.
        let (qa, qb) = (q(&a), q(&b));
        let (ra, rb) = tokio::join!(d1.upstream(&qa), d2.upstream(&qb));
        let (ra, rb) = (ra.unwrap(), rb.unwrap());
        let ready = |x: &UpstreamAnswer| matches!(x, UpstreamAnswer::Ready { .. });
        assert!(
            ready(&ra) ^ ready(&rb),
            "exactly one of the two starts: {ra:?} {rb:?}"
        );
        let refused = if ready(&ra) { &rb } else { &ra };
        assert_eq!(refused, &UpstreamAnswer::OverLimit);
        assert_eq!(r.starts(), before + 1);
        let (running, waiting, d_run, d_wait) = if ready(&ra) {
            (&a, &b, &d1, &d2)
        } else {
            (&b, &a, &d2, &d1)
        };
        // The running one keeps serving at the limit; the other is refused again.
        assert!(ready(&d_run.upstream(&q(running)).await.unwrap()));
        assert_eq!(
            d_wait.upstream(&q(waiting)).await.unwrap(),
            UpstreamAnswer::OverLimit
        );

        // 2. It scales to zero: it still counts until a sweep sees it idle.
        let id = r.running(running).await[0];
        for _ in 0..300 {
            if r.driver.status(r.tenant, id).await.unwrap().state == InstanceState::ScaledToZero {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            r.driver.status(r.tenant, id).await.unwrap().state,
            InstanceState::ScaledToZero
        );
        assert_eq!(
            d_wait.upstream(&q(waiting)).await.unwrap(),
            UpstreamAnswer::OverLimit
        );
        d1.sweep().await;
        d2.sweep().await;
        // A refusal is remembered for a moment in the process (no lock for every reload).
        assert_eq!(
            d_wait.upstream(&q(waiting)).await.unwrap(),
            UpstreamAnswer::OverLimit
        );
        tokio::time::sleep(OVER_LIMIT_CACHE + Duration::from_millis(100)).await;
        assert!(ready(&d_wait.upstream(&q(waiting)).await.unwrap()));
        assert_eq!(r.starts(), before + 2);

        // 3. A wake needs a place: the first one, scaled to zero, is refused now.
        let wakes = r.driver.wakes.load(Ordering::SeqCst);
        assert_eq!(
            d_run.upstream(&q(running)).await.unwrap(),
            UpstreamAnswer::OverLimit
        );
        assert_eq!(r.driver.wakes.load(Ordering::SeqCst), wakes);
        assert_eq!(r.starts(), before + 2);

        // 4. Another tenant's deployment is not counted: it is refused only by its own record.
        let other = UpstreamQuery {
            tenant_id: TenantId::new(),
            ..q(waiting)
        };
        assert_eq!(
            d_run.upstream(&other).await.unwrap(),
            UpstreamAnswer::NotRunning
        );
    }

    #[tokio::test]
    async fn the_workspace_limit_holds_across_replicas_in_memory() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        workspace_limit_across_replicas(r).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_workspace_limit_holds_across_replicas_in_postgres(pool: sqlx::PgPool) {
        use crate::apps::store::conformance::tests::{pg_app_node, pg_tenant};
        use crate::apps::store::postgres::PgAppStore;
        let second = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let stores: Vec<Arc<dyn AppStore>> = vec![
            Arc::new(PgAppStore::new(pool.clone())),
            Arc::new(PgAppStore::new(second)),
        ];
        let r = Replicas::new(stores, t, u, n).await;
        workspace_limit_across_replicas(r).await;
    }

    /// What the directory hears about the database of an app (card DB-RENEW).
    type Holds = Arc<Mutex<Option<bool>>>;

    /// Card DB-RENEW: an instance with a database password is not woken once it is too old, on
    /// either path that wakes (the replica that knows it, and one that finds it in the shared
    /// slot), and a running one is replaced by the sweep. Two replicas make one replacement. An
    /// instance without a database is woken and left alone. While the answer is not known, a sleeping
    /// one is not woken, and a running one goes on until the last age only.
    async fn an_old_instance_is_replaced_across_replicas(r: Replicas) {
        let old = Duration::from_millis(1500);
        let holds: Holds = Arc::new(Mutex::new(Some(true)));
        let replica = |n: usize, idle: Option<Duration>| {
            let holds = holds.clone();
            r.replica(n, idle).with_renewal(
                RenewalAges {
                    wake: old,
                    spread: Duration::ZERO,
                },
                Arc::new(move |_, _, _, _| {
                    let now = *holds.lock().unwrap();
                    Box::pin(async move { now })
                }),
            )
        };
        let asleep = async |id: InstanceId| {
            for _ in 0..500 {
                let st = r.driver.status(r.tenant, id).await.unwrap().state;
                if st == InstanceState::ScaledToZero {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the instance never slept");
        };
        let state = async |id: InstanceId| r.driver.status(r.tenant, id).await.unwrap().state;
        let stopped = async |id: InstanceId| {
            for _ in 0..500 {
                if state(id).await == InstanceState::Stopped {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the instance was not stopped");
        };
        let wakes = || r.driver.wakes.load(Ordering::SeqCst);
        let idle = Some(Duration::from_millis(100));

        // 1. Asleep. A young one is woken.
        let row = r.row().await;
        let q = query(&row, AppEnv::Preview);
        let (d1, d2) = (replica(0, idle), replica(1, idle));
        let (starts, woken) = (r.starts(), wakes());
        let first = d1.upstream(&q).await.unwrap();
        let id = d1.instance_of(&q).unwrap();
        assert_eq!(first, ready_url(id));
        asleep(id).await;
        assert_eq!(d1.upstream(&q).await.unwrap(), ready_url(id));
        assert_eq!((r.starts(), wakes()), (starts + 1, woken + 1));
        asleep(id).await;
        tokio::time::sleep(old).await;
        // Whether it has a database is not known: it stays as it is, on both paths.
        *holds.lock().unwrap() = None;
        for d in [&d1, &d2] {
            assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        }
        assert_eq!(state(id).await, InstanceState::ScaledToZero);
        // No database: woken, whatever its age, on both paths.
        *holds.lock().unwrap() = Some(false);
        assert_eq!(d1.upstream(&q).await.unwrap(), ready_url(id));
        asleep(id).await;
        assert_eq!(d2.upstream(&q).await.unwrap(), ready_url(id));
        assert_eq!((r.starts(), wakes()), (starts + 1, woken + 3));
        asleep(id).await;
        // A stop that fails: not woken either.
        *holds.lock().unwrap() = Some(true);
        *r.driver.failing_stop.lock().unwrap() = Some(id);
        assert_eq!(d1.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        *r.driver.failing_stop.lock().unwrap() = None;
        // Too old, asked on both replicas at once.
        let (a, b) = tokio::join!(d1.upstream(&q), d2.upstream(&q));
        let new = d1.instance_of(&q).unwrap();
        assert_ne!(new, id);
        assert_eq!((a.unwrap(), b.unwrap()), (ready_url(new), ready_url(new)));
        assert_eq!(r.starts(), starts + 2);
        assert_eq!(state(id).await, InstanceState::Stopped);
        // The path of the shared slot alone: a replica that never saw the app.
        asleep(new).await;
        tokio::time::sleep(old).await;
        let d3 = replica(1, idle);
        let woken = wakes();
        let answer = d3.upstream(&q).await.unwrap();
        let third = d3.instance_of(&q).unwrap();
        assert_ne!(third, new);
        // Stopped as it was: a wake only to stop it after would run the app with an ended password.
        assert_eq!(wakes(), woken);
        assert_eq!(answer, ready_url(third));
        assert_eq!(r.starts(), starts + 3);
        assert_eq!(state(new).await, InstanceState::Stopped);

        // 2. Running, held by two replicas.
        let row = r.row().await;
        let q = query(&row, AppEnv::Preview);
        let (d1, d2) = (replica(0, None), replica(1, None));
        d1.upstream(&q).await.unwrap();
        let id = d1.instance_of(&q).unwrap();
        assert_eq!(d2.upstream(&q).await.unwrap(), ready_url(id));
        let starts = r.starts();
        tokio::time::sleep(old).await;
        // No database; then a missing answer after that one.
        for answer in [Some(false), None] {
            *holds.lock().unwrap() = answer;
            assert_eq!((d1.sweep().await, d2.sweep().await), (0, 0), "{answer:?}");
        }
        *holds.lock().unwrap() = Some(true);
        *r.driver.failing_stop.lock().unwrap() = Some(id);
        // The runtime cannot stop it: past the last age no request goes to it, at a server that
        // knows it and at one that finds it in the slot.
        d1.sweep().await;
        for d in [&d1, &replica(1, None)] {
            for _ in 0..2 {
                assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
            }
        }
        assert_eq!(state(id).await, InstanceState::Running);
        *r.driver.failing_stop.lock().unwrap() = None;
        tokio::join!(d1.sweep(), d2.sweep());
        // It starts without a request, once.
        let mut new = id;
        for _ in 0..200 {
            if let [now] = r.running(&row).await[..]
                && now != id
            {
                new = now;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_ne!(new, id, "no new instance without a request");
        assert_eq!(state(id).await, InstanceState::Stopped);
        for d in [&d1, &d2] {
            assert_eq!(d.upstream(&q).await.unwrap(), ready_url(new));
            assert_eq!(d.sweep().await, 0, "the new one is young");
        }
        assert_eq!(r.starts(), starts + 1);
        // Heard while it was young: an answer that is missing now does not keep it running.
        *holds.lock().unwrap() = None;
        tokio::time::sleep(old).await;
        assert_eq!(d1.sweep().await, 1);
        stopped(new).await;
        // Never heard an answer, past the last age: the sweep replaces it, and so does a request
        // that comes before the sweep, at the server that knows it and at one that came up a
        // moment ago.
        for how in ["sweep", "request", "another server"] {
            let row = r.row().await;
            let q = query(&row, AppEnv::Preview);
            d1.upstream(&q).await.unwrap();
            let id = d1.instance_of(&q).unwrap();
            tokio::time::sleep(old).await;
            let server = match how {
                "another server" => replica(1, None),
                _ => d1.clone(),
            };
            if how == "sweep" {
                server.sweep().await;
            } else {
                let answer = server.upstream(&q).await.unwrap();
                let new = server.instance_of(&q).unwrap();
                assert_ne!(new, id, "{how}");
                assert_eq!(answer, ready_url(new), "{how}");
            }
            stopped(id).await;
        }
        // A flight of the key runs when the sweep comes (Kimi's fresh review, finding 1): the
        // instance is not stopped under it, and the sweep after it replaces it, without a request.
        *holds.lock().unwrap() = Some(true);
        let own = replica(0, None);
        let row = r.row().await;
        let q = query(&row, AppEnv::Preview);
        own.upstream(&q).await.unwrap();
        let id = own.instance_of(&q).unwrap();
        tokio::time::sleep(old).await;
        let key = (r.tenant, row.id, Environment::Preview);
        let set = |f: Option<SharedFlight>| {
            let mut slots = own.inner.slots.lock().unwrap();
            slots.get_mut(&key).unwrap().flight = f;
        };
        let st = r.driver.status(r.tenant, id).await.unwrap();
        let poll = async move { Flight::Status(Box::new(st)) }.boxed().shared();
        set(Some(poll));
        assert_eq!(own.sweep().await, 0);
        assert_eq!(
            state(id).await,
            InstanceState::Running,
            "stopped under a poll"
        );
        set(None);
        let starts = r.starts();
        assert_eq!(own.sweep().await, 1);
        stopped(id).await;
        for _ in 0..500 {
            if r.starts() > starts {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(r.starts(), starts + 1, "stopped without a new start");
        // A request that polls a start, and one that joins the poll of another request: an
        // instance past the last age that runs at the end of it is replaced, not given out
        // (Kimi's independent review, finding 3).
        for (how, polls) in [("known", 2), ("from the slot", 2), ("joined", 0)] {
            let own = replica(0, None);
            let row = r.row().await;
            let q = query(&row, AppEnv::Preview);
            own.upstream(&q).await.unwrap();
            let id = own.instance_of(&q).unwrap();
            tokio::time::sleep(old).await;
            *r.driver.starting.lock().unwrap() = Some((id, polls));
            let server = match how {
                "from the slot" => replica(1, None),
                _ => own.clone(),
            };
            if how == "joined" {
                let st = r.driver.status(r.tenant, id).await.unwrap();
                let (inner, app) = (own.inner.clone(), row.app_node_id);
                let key = (r.tenant, row.id, Environment::Preview);
                let poll = async move {
                    inner.land(&key, None, app);
                    Flight::Status(Box::new(st))
                };
                own.inner
                    .slots
                    .lock()
                    .unwrap()
                    .get_mut(&key)
                    .unwrap()
                    .flight = Some(poll.boxed().shared());
            }
            let answer = server.upstream(&q).await.unwrap();
            let new = server.instance_of(&q).unwrap();
            assert_ne!(new, id, "{how}");
            assert_eq!(answer, ready_url(new), "{how}");
            assert_eq!(state(id).await, InstanceState::Stopped, "{how}");
        }
    }

    /// Card LR-2: data on an open connection keeps an app awake and its place under the
    /// workspace limit, also when the report reaches a replica that never saw the app. A report
    /// wakes, starts and touches nothing else.
    async fn an_active_connection_keeps_its_app_awake_across_replicas(r: Replicas) {
        // Backlog T-551: 2 s idle / active_for gives enough headroom for slow Postgres queries
        // without changing what is proved (the keep-awake loop runs past both idle and
        // active_for, and the second half's non-idle instance never races a 500 ms timer).
        let idle_len = Duration::from_secs(2);
        let limit = SandboxLimit {
            max: 1,
            active_for: idle_len,
            refresh: Duration::from_millis(100),
        };
        let idle = Some(idle_len);
        let (d1, d2) = (
            r.replica(0, idle).with_limit(limit),
            r.replica(1, idle).with_limit(limit),
        );
        let state = async |id: InstanceId| r.driver.status(r.tenant, id).await.unwrap().state;
        let (row, other) = (r.row().await, r.row().await);
        let (q, qo) = (query(&row, AppEnv::Preview), query(&other, AppEnv::Preview));
        // Nothing runs yet: a report starts nothing.
        assert!(!d2.active(&q).await.unwrap());
        assert_eq!(r.starts(), 0);

        // Past both the idle timeout and active_for without a request, reported to the other
        // replica only.
        assert!(matches!(
            d1.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        let id = d1.instance_of(&q).unwrap();
        assert_eq!(d2.instance_of(&q), None);
        let kept_since = tokio::time::Instant::now();
        let keep_for = idle_len + Duration::from_millis(500);
        while kept_since.elapsed() < keep_for {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(d2.active(&q).await.unwrap());
        }
        assert_eq!(state(id).await, InstanceState::Running);
        // Its place is taken all the time.
        assert_eq!(d1.upstream(&qo).await.unwrap(), UpstreamAnswer::OverLimit);
        let over_limit_at = tokio::time::Instant::now();
        // That replica knows the instance now, so its sweep sees it.
        assert_eq!(d2.instance_of(&q), Some(id));

        // Names that do not fit: nothing is touched.
        for bad in [
            UpstreamQuery {
                tenant_id: TenantId::new(),
                ..q.clone()
            },
            UpstreamQuery {
                app_id: NodeId::new(),
                ..q.clone()
            },
            UpstreamQuery {
                deployment_id: Uuid::now_v7(),
                ..q.clone()
            },
            UpstreamQuery {
                environment: AppEnv::Live,
                ..q.clone()
            },
        ] {
            assert!(!d2.active(&bad).await.unwrap(), "{bad:?}");
        }

        // No data any more: it sleeps, and a late report leaves it asleep and frees its place.
        let sleep_deadline = tokio::time::Instant::now() + idle_len * 5;
        while state(id).await != InstanceState::ScaledToZero {
            assert!(
                tokio::time::Instant::now() < sleep_deadline,
                "instance did not scale to zero after idle timeout"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(state(id).await, InstanceState::ScaledToZero);
        for d in [&d1, &d2] {
            assert!(!d.active(&q).await.unwrap());
        }
        assert_eq!(state(id).await, InstanceState::ScaledToZero);
        assert_eq!(r.driver.wakes.load(Ordering::SeqCst), 0);
        assert_eq!(r.starts(), 1);
        let cache_until = OVER_LIMIT_CACHE + Duration::from_millis(100);
        if let Some(left) = cache_until.checked_sub(over_limit_at.elapsed()) {
            tokio::time::sleep(left).await;
        }
        assert!(matches!(
            d1.upstream(&qo).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));

        // Another replica replaced the instance that this one knows: the report goes to the new
        // one, and the map follows the slot. The replica that replaces it knows the old instance, too;
        // it has no idle timeout, so the checks below do not race a timer (backlog T-551).
        let second = d1.instance_of(&qo).unwrap();
        let d1_stay = r.replica(0, None).with_limit(limit);
        assert!(d2.active(&qo).await.unwrap());
        assert!(d1_stay.active(&qo).await.unwrap());
        assert_eq!(d1_stay.instance_of(&qo), Some(second));
        r.driver.stop(r.tenant, second).await.unwrap();
        assert!(!d2.active(&qo).await.unwrap());
        assert!(matches!(
            d1_stay.upstream(&qo).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        let third = d1_stay.instance_of(&qo).unwrap();
        assert_ne!(third, second);
        assert_eq!(d2.instance_of(&qo), Some(second));
        assert!(d2.active(&qo).await.unwrap());
        assert_eq!(d2.instance_of(&qo), Some(third));

        // Another replica clears the slot between the status and the mark: the empty slot holds no
        // place, and this replica does not keep the instance.
        tokio::time::sleep(limit.refresh * 2).await;
        let d3 = r.replica(1, idle).with_limit(limit);
        let (store, tenant, dep) = (r.stores[0].clone(), r.tenant, other.id);
        *r.driver.after_status.lock().unwrap() = Some(Box::pin(async move {
            store
                .clear_sandbox_instance(tenant, dep, RecordEnv::Preview, third.0)
                .await
                .unwrap();
        }));
        assert!(!d3.active(&qo).await.unwrap());
        assert_eq!(d3.instance_of(&qo), None);
        let slot = r.stores[0]
            .sandbox_slot(r.tenant, other.id, RecordEnv::Preview)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((slot.instance, slot.activity), (None, None));
        // The same at a replica that moved the time of the slot on a moment ago (card REVIEW-46): what
        // it remembers does not stand in for the slot.
        r.stores[0]
            .put_sandbox_instance(r.tenant, other.id, RecordEnv::Preview, third.0, None)
            .await
            .unwrap();
        let d4 = r.replica(1, idle).with_limit(SandboxLimit {
            refresh: Duration::from_secs(600),
            ..limit
        });
        assert!(d4.active(&qo).await.unwrap());
        let (store, tenant, dep) = (r.stores[0].clone(), r.tenant, other.id);
        *r.driver.after_status.lock().unwrap() = Some(Box::pin(async move {
            store
                .clear_sandbox_instance(tenant, dep, RecordEnv::Preview, third.0)
                .await
                .unwrap();
        }));
        assert!(!d4.active(&qo).await.unwrap());
        // The slot names the instance again, for the next part.
        r.stores[0]
            .put_sandbox_instance(r.tenant, other.id, RecordEnv::Preview, third.0, None)
            .await
            .unwrap();
        assert!(d2.active(&qo).await.unwrap());

        // The deployment serves no more (a newer version): no report keeps it.
        assert!(
            r.stores[0]
                .set_deployment_state(r.tenant, other.id, DeploymentState::Superseded)
                .await
                .unwrap()
        );
        assert!(!d2.active(&qo).await.unwrap());
        d2.sweep().await;
        assert_eq!(state(third).await, InstanceState::Stopped);
    }

    #[tokio::test]
    async fn an_active_connection_keeps_its_app_awake_in_memory() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        an_active_connection_keeps_its_app_awake_across_replicas(r).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn an_active_connection_keeps_its_app_awake_in_postgres(pool: sqlx::PgPool) {
        an_active_connection_keeps_its_app_awake_across_replicas(pg_replicas(pool).await).await;
    }

    /// A report whose slot cannot be written fails (card LR-2), so the gateway sends it again; the
    /// next one is not held back by the refresh time. Such reports keep nothing awake: the app does
    /// not run on beside another one that got its place.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_report_that_cannot_be_recorded_fails(pool: sqlx::PgPool) {
        let r = pg_replicas(pool.clone()).await;
        let limit = SandboxLimit {
            max: 1,
            active_for: Duration::from_millis(1500),
            refresh: Duration::from_millis(100),
        };
        let idle = Some(Duration::from_secs(1));
        let (d1, d2) = (
            r.replica(0, idle).with_limit(limit),
            r.replica(1, idle).with_limit(limit),
        );
        let (row, other) = (r.row().await, r.row().await);
        let (q, qo) = (query(&row, AppEnv::Preview), query(&other, AppEnv::Preview));
        d1.upstream(&q).await.unwrap();
        let id = d1.instance_of(&q).unwrap();
        // Only the slot of this app cannot be written.
        let trigger = format!(
            "create trigger lr2_fault before update on sandbox_slots for each row \
             when (old.deployment_id = '{}') execute function lr2_fault()",
            row.id
        );
        for sql in [
            "create function lr2_fault() returns trigger language plpgsql as \
             $$ begin raise exception 'test fault'; end $$",
            trigger.as_str(),
        ] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
                .execute(&pool)
                .await
                .unwrap();
        }
        assert!(d2.active(&q).await.is_err());
        assert!(d2.active(&q).await.is_err());
        // A request is answered all the same.
        assert!(matches!(
            d2.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        let set = async |sql: &'static str| sqlx::query(sql).execute(&pool).await.unwrap();
        set("alter table sandbox_slots disable trigger lr2_fault").await;
        assert!(d2.active(&q).await.unwrap());
        // The fault stays, and so do the reports: the app sleeps, and only then another one runs.
        set("alter table sandbox_slots enable trigger lr2_fault").await;
        tokio::time::sleep(limit.refresh * 2).await;
        let state = async || r.driver.status(r.tenant, id).await.unwrap().state;
        for _ in 0..18 {
            assert!(!matches!(d2.active(&q).await, Ok(true)));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(state().await, InstanceState::ScaledToZero);
        set("alter table sandbox_slots disable trigger lr2_fault").await;
        assert!(matches!(
            d1.upstream(&qo).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        assert_eq!(state().await, InstanceState::ScaledToZero);
    }

    /// Card LR-2 (independent Kimi review, finding 2): the place of a running app ended (its slot
    /// could not be written for a while) and another app has it. A report does not take it back
    /// over the limit and does not touch the app; with a free place it does.
    async fn a_report_takes_no_place_over_the_limit(r: Replicas) {
        let limit = SandboxLimit {
            max: 1,
            active_for: Duration::from_millis(1500),
            refresh: Duration::from_millis(100),
        };
        let (d1, d2) = (
            r.replica(0, None).with_limit(limit),
            r.replica(1, None).with_limit(limit),
        );
        let (row, other) = (r.row().await, r.row().await);
        let (q, qo) = (query(&row, AppEnv::Preview), query(&other, AppEnv::Preview));
        let counts = async || {
            let slot = r.stores[0].sandbox_slot(r.tenant, row.id, RecordEnv::Preview);
            slot.await.unwrap().unwrap().activity
        };
        let ready = |a: UpstreamAnswer| matches!(a, UpstreamAnswer::Ready { .. });
        assert!(ready(d1.upstream(&q).await.unwrap()));
        let before = counts().await;
        tokio::time::sleep(limit.active_for + Duration::from_millis(100)).await;
        assert!(ready(d1.upstream(&qo).await.unwrap()));
        let ended = counts().await;
        let touches = r.driver.touches.load(Ordering::SeqCst);
        for d in [&d1, &d2] {
            assert!(!d.active(&q).await.unwrap());
        }
        assert_eq!(r.driver.touches.load(Ordering::SeqCst), touches);
        assert_eq!(counts().await, ended, "the place was taken back");
        // The other one ends: the next report has a place again.
        let second = d1.instance_of(&qo).unwrap();
        r.driver.stop(r.tenant, second).await.unwrap();
        tokio::time::sleep(limit.active_for + Duration::from_millis(100)).await;
        assert!(d2.active(&q).await.unwrap());
        assert_eq!(r.driver.touches.load(Ordering::SeqCst), touches + 1);
        assert!(counts().await.is_some() && counts().await != before);
        assert_eq!(d1.upstream(&qo).await.unwrap(), UpstreamAnswer::OverLimit);
    }

    #[tokio::test]
    async fn a_report_takes_no_place_over_the_limit_in_memory() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        a_report_takes_no_place_over_the_limit(r).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_report_takes_no_place_over_the_limit_in_postgres(pool: sqlx::PgPool) {
        a_report_takes_no_place_over_the_limit(pg_replicas(pool).await).await;
    }

    /// Card LR-2 (independent Kimi review, finding 1): an instance past the last age of its database
    /// password that the runtime cannot stop gets no request, and the data on its open
    /// connections does not keep it awake.
    #[tokio::test]
    async fn a_report_keeps_no_instance_past_the_last_age_awake() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        let old = Duration::from_secs(3);
        let ages = RenewalAges {
            wake: old,
            spread: Duration::ZERO,
        };
        let replica = |n: usize| {
            r.replica(n, Some(Duration::from_secs(2)))
                .with_renewal(ages, Arc::new(|_, _, _, _| Box::pin(async { Some(true) })))
        };
        let (d1, d2) = (replica(0), replica(1));
        let q = query(&r.row().await, AppEnv::Preview);
        d1.upstream(&q).await.unwrap();
        let id = d1.instance_of(&q).unwrap();
        *r.driver.failing_stop.lock().unwrap() = Some(id);
        // Young: a report keeps it awake.
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(d2.active(&q).await.unwrap());
        }
        tokio::time::sleep(old - Duration::from_millis(1500)).await;
        let state = async || r.driver.status(r.tenant, id).await.unwrap().state;
        assert_eq!(state().await, InstanceState::Running);
        assert!(!matches!(
            d1.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
        for _ in 0..50 {
            assert!(!d2.active(&q).await.unwrap());
            if state().await == InstanceState::ScaledToZero {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(state().await, InstanceState::ScaledToZero);
    }

    /// Two replicas over Postgres, each with a connection pool of its own. The pool has room for the
    /// writes that a test gives up: each keeps its connection until Postgres answers.
    async fn pg_replicas(pool: sqlx::PgPool) -> Replicas {
        use crate::apps::store::conformance::tests::{pg_app_node, pg_tenant};
        use crate::apps::store::postgres::PgAppStore;
        let second = sqlx::postgres::PgPoolOptions::new()
            .max_connections(12)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let stores: Vec<Arc<dyn AppStore>> = vec![
            Arc::new(PgAppStore::new(pool)),
            Arc::new(PgAppStore::new(second)),
        ];
        Replicas::new(stores, t, u, n).await
    }

    /// A report that is given up while the store writes (card LR-2: the time limits of the route)
    /// does not count as recorded: the next one writes again.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_report_given_up_during_the_write_is_not_recorded(pool: sqlx::PgPool) {
        use futures::StreamExt;
        let r = pg_replicas(pool.clone()).await;
        let limit = SandboxLimit::new(10, Duration::from_secs(900));
        let (d1, d2) = (
            r.replica(0, None).with_limit(limit),
            r.replica(1, None).with_limit(limit),
        );
        let row = r.row().await;
        let q = query(&row, AppEnv::Preview);
        d1.upstream(&q).await.unwrap();
        let version = async || {
            let slot = r.stores[0].sandbox_slot(r.tenant, row.id, RecordEnv::Preview);
            slot.await.unwrap().unwrap().activity
        };
        let d3 = r.replica(1, None).with_limit(limit);
        let id = d1.instance_of(&q).unwrap();
        d3.register(r.tenant, id).await.unwrap();
        let before = version().await;
        let mut lock = pool.begin().await.unwrap();
        sqlx::query("lock table sandbox_slots in exclusive mode")
            .execute(&mut *lock)
            .await
            .unwrap();
        // How many writes wait for that lock. Postgres keeps those that were given up in its queue.
        let writes = async || -> i64 {
            sqlx::query_scalar(
                "select count(*) from pg_locks where not granted \
                 and database = (select oid from pg_database where datname = current_database()) \
                 and relation = 'sandbox_slots'::regclass",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let waiting = async |n: i64| {
            let all = async {
                while writes().await < n {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            let long = Duration::from_secs(60);
            tokio::time::timeout(long, all)
                .await
                .expect("no write waits");
        };
        // One after the other, and two at the same time (from two gateways). Each is given up when
        // its write waits.
        tokio::select! {
            r = d2.active(&q) => panic!("{r:?}"),
            () = waiting(1) => {}
        }
        tokio::select! {
            r = d2.active(&q) => panic!("{r:?}"),
            r = d2.active(&q) => panic!("{r:?}"),
            () = waiting(3) => {}
        }
        assert_eq!(version().await, before);
        // Of the requests of a second (`MARK_RETRY`), one waits for the store and the next is
        // answered. On a slow machine a second can pass between two of them: then that one waits too.
        let mut asks = futures::stream::FuturesUnordered::new();
        asks.push(d3.upstream(&q));
        let mut n = 4;
        tokio::select! {
            r = asks.next() => panic!("{r:?}"),
            () = waiting(n) => {}
        }
        loop {
            asks.push(d3.upstream(&q));
            tokio::select! {
                r = asks.next() => {
                    assert!(matches!(r, Some(Ok(UpstreamAnswer::Ready { .. }))), "{r:?}");
                    break;
                }
                () = waiting(n + 1) => n += 1,
            }
            assert!(n < 8, "every request waits for the store");
        }
        assert_eq!(writes().await, n);
        drop(asks);
        lock.rollback().await.unwrap();
        assert!(d2.active(&q).await.unwrap());
        assert_ne!(version().await, before);
    }

    /// The cost of a report (card LR-2): 256 active apps over Postgres, 8 at a time as the
    /// core's route does. Run it alone with `--ignored --nocapture`.
    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "a measurement"]
    async fn measure_a_report_of_256_active_apps(pool: sqlx::PgPool) {
        use futures::StreamExt;
        let r = pg_replicas(pool).await;
        let limit = SandboxLimit::new(1000, Duration::from_secs(900));
        let (d1, d2) = (
            r.replica(0, None).with_limit(limit),
            r.replica(1, None).with_limit(limit),
        );
        let mut all = Vec::new();
        for _ in 0..256 {
            let q = query(&r.row().await, AppEnv::Preview);
            assert!(matches!(
                d1.upstream(&q).await.unwrap(),
                UpstreamAnswer::Ready { .. }
            ));
            all.push(q);
        }
        for (what, d) in [
            ("a replica that never saw them", &d2),
            ("the same replica again", &d2),
        ] {
            let t = std::time::Instant::now();
            let n = futures::stream::iter(&all)
                .map(|q| async { usize::from(d.active(q).await.unwrap()) })
                .buffer_unordered(8)
                .fold(0, async |a, b| a + b)
                .await;
            println!("256 active apps, {what}: {:?}", t.elapsed());
            assert_eq!(n, 256);
        }
    }

    #[tokio::test]
    async fn an_old_instance_is_replaced_in_memory() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        an_old_instance_is_replaced_across_replicas(r).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn an_old_instance_is_replaced_in_postgres(pool: sqlx::PgPool) {
        use crate::apps::store::conformance::tests::{pg_app_node, pg_tenant};
        use crate::apps::store::postgres::PgAppStore;
        let second = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let stores: Vec<Arc<dyn AppStore>> = vec![
            Arc::new(PgAppStore::new(pool.clone())),
            Arc::new(PgAppStore::new(second)),
        ];
        let r = Replicas::new(stores, t, u, n).await;
        an_old_instance_is_replaced_across_replicas(r).await;
    }

    /// Card DB-RENEW: when all of them are due at once, a sweep replaces a few.
    #[tokio::test]
    async fn one_sweep_replaces_a_bounded_number() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        let ages = RenewalAges {
            wake: Duration::from_secs(2),
            spread: Duration::ZERO,
        };
        let d = r
            .replica(0, None)
            .with_renewal(ages, Arc::new(|_, _, _, _| Box::pin(async { Some(true) })));
        for _ in 0..MAX_PER_SWEEP + 2 {
            let row = r.row().await;
            d.upstream(&query(&row, AppEnv::Preview)).await.unwrap();
        }
        tokio::time::sleep(ages.wake).await;
        assert_eq!(d.sweep().await, MAX_PER_SWEEP);
        // All of them have landed: the new ones are young.
        for _ in 0..100 {
            if r.starts() == 2 * MAX_PER_SWEEP + 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(d.sweep().await, 2);
    }

    /// Card DB-RENEW (Kimi's independent review, finding 4): instances that cannot be stopped,
    /// as many as one sweep replaces, do not keep the others from their replacement.
    #[tokio::test]
    async fn instances_that_cannot_be_stopped_leave_room_in_the_next_sweep() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        let ages = RenewalAges {
            wake: Duration::from_secs(2),
            spread: Duration::ZERO,
        };
        let d = r
            .replica(0, None)
            .with_renewal(ages, Arc::new(|_, _, _, _| Box::pin(async { Some(true) })));
        let mut ids = Vec::new();
        for _ in 0..=MAX_PER_SWEEP {
            let row = r.row().await;
            let q = query(&row, AppEnv::Preview);
            d.upstream(&q).await.unwrap();
            ids.push(d.instance_of(&q).unwrap());
        }
        // The last one can be stopped; the older ones come before it.
        let healthy = ids.pop().unwrap();
        *r.driver.failing_stops.lock().unwrap() = ids.clone();
        tokio::time::sleep(ages.wake).await;
        let state = async |id: InstanceId| r.driver.status(r.tenant, id).await.unwrap().state;
        assert_eq!(d.sweep().await, MAX_PER_SWEEP);
        assert_eq!(state(healthy).await, InstanceState::Running);
        tokio::time::sleep(Duration::from_millis(200)).await;
        d.sweep().await;
        for _ in 0..200 {
            if state(healthy).await == InstanceState::Stopped {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(state(healthy).await, InstanceState::Stopped);
        // The others are tried again, and go once the runtime can stop them.
        r.driver.failing_stops.lock().unwrap().clear();
        for _ in 0..3 {
            d.sweep().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        for id in ids {
            assert_eq!(state(id).await, InstanceState::Stopped);
        }
    }

    #[tokio::test]
    async fn replicas_share_one_instance_in_memory() {
        let store: Arc<dyn AppStore> =
            Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let r = Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await;
        one_instance_across_replicas(r).await;
    }

    /// The same over Postgres, each replica with its own connection pool.
    #[sqlx::test(migrations = "../../migrations")]
    async fn replicas_share_one_instance_in_postgres(pool: sqlx::PgPool) {
        use crate::apps::store::conformance::tests::{pg_app_node, pg_tenant};
        use crate::apps::store::postgres::PgAppStore;
        let second = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let (t, u) = pg_tenant(&pool).await;
        let n = pg_app_node(&pool, t, u).await;
        let stores: Vec<Arc<dyn AppStore>> = vec![
            Arc::new(PgAppStore::new(pool.clone())),
            Arc::new(PgAppStore::new(second)),
        ];
        let r = Replicas::new(stores, t, u, n).await;
        one_instance_across_replicas(r).await;
    }

    /// Card RT-SEC (backlog T-307): without a record, the age of a release start's ID counts
    /// only within the compat window after the migration that brings the records, and then
    /// only for a UUIDv7 made at most RELEASE_START_WINDOW ago (a minute ahead allowed).
    #[test]
    fn a_release_start_without_a_record_counts_only_in_the_compat_window() {
        let now = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let at = |offset_s: i64| {
            Uuid::new_v7(uuid::Timestamp::from_unix(
                uuid::NoContext,
                (1_800_000_000 + offset_s) as u64,
                0,
            ))
        };
        let open = Some(now + time::Duration::minutes(1));
        assert!(release_start_compat(open, at(0), now));
        assert!(
            release_start_compat(open, at(-600), now),
            "at the end of the window"
        );
        assert!(
            !release_start_compat(open, at(-601), now),
            "past the window"
        );
        assert!(release_start_compat(open, at(60), now), "a minute ahead");
        assert!(!release_start_compat(open, at(61), now), "too far ahead");
        assert!(!release_start_compat(open, Uuid::nil(), now));
        assert!(!release_start_compat(
            open,
            uuid::Builder::from_random_bytes([7; 16]).into_uuid(),
            now
        ));
        // After the compat window, or without one (no migration record), never.
        assert!(
            !release_start_compat(Some(now), at(0), now),
            "the window ended"
        );
        assert!(!release_start_compat(
            Some(now - time::Duration::minutes(1)),
            at(0),
            now
        ));
        assert!(!release_start_compat(None, at(0), now));
    }

    /// Backlog T-308: the limit of a preview's start covers the longest start of a preview.
    #[test]
    fn the_preview_start_limit_covers_the_longest_start() {
        let longest = crate::apps::deployments::node22::Node22Settings::default().start_wait;
        assert!(longest * 2 < PREVIEW_START_LIMIT, "{longest:?}");
    }

    /// Card RT-TOKEN: the server's run tokens are fresh workload tokens of the issuer for a
    /// deployment that serves or a preview whose stages run (card PREV-START), and nothing for
    /// any other identity (the renewal bound).
    #[tokio::test]
    async fn run_tokens_only_for_a_deployment_that_serves() {
        use crate::apps::workload_tokens::WorkloadTokenIssuer;
        use crate::runtime::RunTokens;
        let w = world().await;
        let (a, owner) = w.tenant_app("acme").await;
        let (b, _) = w.tenant_app("beta").await;
        let issuer = Arc::new(WorkloadTokenIssuer::generate("https://ruum.test"));
        let tokens = ServingRunTokens::new(w.s.run_gate(), issuer.clone());
        let ready = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let id = identity_of(&ready);
        let first = tokens
            .mint(&id)
            .await
            .unwrap()
            .expect("a serving preview gets a token");
        let second = tokens
            .mint(&id)
            .await
            .unwrap()
            .expect("and a new one each time");
        assert_ne!(first.expose(), second.expose(), "every mint is a new token");
        let cred = issuer
            .verify(first.expose(), false)
            .expect("a valid workload token");
        let wl = cred.workload();
        assert_eq!(
            (wl.tenant, wl.app, wl.deployment),
            (id.tenant, id.app, id.deployment)
        );
        assert_eq!(wl.environment, AppEnv::Preview);
        // Not for the other environment of the same deployment.
        let live = WorkloadIdentity {
            environment: Environment::Live,
            ..id
        };
        assert!(tokens.mint(&live).await.unwrap().is_none());
        // Not under another tenant or another app (the store reads filter by both).
        let other_tenant = WorkloadIdentity {
            tenant: b.tenant,
            ..id
        };
        assert!(tokens.mint(&other_tenant).await.unwrap().is_none());
        let other_app = WorkloadIdentity { app: b.app, ..id };
        assert!(tokens.mint(&other_app).await.unwrap().is_none());
        // Not for an unknown deployment.
        let unknown = WorkloadIdentity {
            deployment: Uuid::now_v7(),
            ..id
        };
        assert!(tokens.mint(&unknown).await.unwrap().is_none());
        // Card PREV-START: the start before a release runs as the live environment of a new
        // deployment ID that has no row yet. Card RT-SEC (backlog T-307): it gets a token only
        // while the release's record of that start is open, however recent its ID is.
        let releasing = WorkloadIdentity {
            environment: Environment::Live,
            ..unknown
        };
        assert!(
            tokens.mint(&releasing).await.unwrap().is_none(),
            "a recent ID without a record of a release start"
        );
        let store = w.s.apps.store();
        let until = crate::now() + time::Duration::minutes(10);
        store
            .open_release_start(a.tenant, a.app, releasing.deployment, until)
            .await
            .unwrap();
        let t = tokens
            .mint(&releasing)
            .await
            .unwrap()
            .expect("the start before a release gets a token");
        let cred = issuer.verify(t.expose(), false).unwrap();
        assert_eq!(cred.workload().environment, AppEnv::Live);
        // Not as the preview environment, nor for another app or tenant of the same ID.
        let as_preview = WorkloadIdentity {
            environment: Environment::Preview,
            ..releasing
        };
        assert!(tokens.mint(&as_preview).await.unwrap().is_none());
        let other_app = WorkloadIdentity {
            app: b.app,
            ..releasing
        };
        assert!(tokens.mint(&other_app).await.unwrap().is_none());
        let elsewhere = WorkloadIdentity {
            tenant: b.tenant,
            ..releasing
        };
        assert!(tokens.mint(&elsewhere).await.unwrap().is_none());
        // Once the release ended the start (passed or failed): no token.
        store
            .end_release_start(a.tenant, releasing.deployment)
            .await
            .unwrap();
        assert!(
            tokens.mint(&releasing).await.unwrap().is_none(),
            "the start ended"
        );
        // A record that expired gives none either (a server process stopped mid-release).
        let stuck = WorkloadIdentity {
            deployment: Uuid::now_v7(),
            ..releasing
        };
        store
            .open_release_start(
                a.tenant,
                a.app,
                stuck.deployment,
                crate::now() - time::Duration::seconds(1),
            )
            .await
            .unwrap();
        assert!(tokens.mint(&stuck).await.unwrap().is_none(), "expired");
        // Card PREV-START: a new preview whose stages run (the pipeline's `start` stage
        // launches it, and the `check` stage records that start) gets a token too, and a new
        // one at each ask (the first launch and the renewals of that run).
        let soon = crate::now() + time::Duration::hours(1);
        let staging = w
            .deployment_until(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Running,
                "node22",
                Some(soon),
            )
            .await;
        let sid = identity_of(&staging);
        // Backlog T-308: only while its stage `start` runs, as the pipeline stores it before
        // the launch; before that stage, no token.
        assert!(
            tokens.mint(&sid).await.unwrap().is_none(),
            "a preview whose stage start has not begun"
        );
        let start_at = |state: &str, at: time::OffsetDateTime| {
            let at = at
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap();
            serde_json::json!([
                { "name": "image", "state": "done", "started_at": at, "finished_at": at },
                { "name": "start", "state": state, "started_at": at, "finished_at": null },
                { "name": "check", "state": "pending", "started_at": null, "finished_at": null },
            ])
        };
        assert!(
            store
                .update_stages(a.tenant, staging.id, &start_at("running", crate::now()))
                .await
                .unwrap()
        );
        let launch = tokens
            .mint(&sid)
            .await
            .unwrap()
            .expect("a preview whose stages run gets a token for its start");
        let renewed = tokens
            .mint(&sid)
            .await
            .unwrap()
            .expect("and a renewal while the start runs");
        assert_ne!(launch.expose(), renewed.expose());
        let cred = issuer.verify(launch.expose(), false).unwrap();
        let wl = cred.workload();
        assert_eq!(
            (wl.tenant, wl.app, wl.deployment, wl.environment),
            (sid.tenant, sid.app, sid.deployment, AppEnv::Preview)
        );
        // Not as the live environment, nor once the preview's stages ended without a ready
        // state (it failed, a newer draft superseded it, it expired).
        let sid_live = WorkloadIdentity {
            environment: Environment::Live,
            ..sid
        };
        assert!(tokens.mint(&sid_live).await.unwrap().is_none());
        // Backlog T-308: a preview stuck in `running` (its pipeline stopped) gets no token once
        // its stage `start` began more than PREVIEW_START_LIMIT ago, nor once that stage ended,
        // nor with a start time that does not parse; a start a minute ahead (another process's
        // clock) still does.
        let limit = time::Duration::try_from(PREVIEW_START_LIMIT).unwrap();
        for (stages, gets) in [
            (
                start_at("running", crate::now() - limit + time::Duration::seconds(5)),
                true,
            ),
            (
                start_at("running", crate::now() + time::Duration::seconds(55)),
                true,
            ),
            (
                start_at("running", crate::now() - limit - time::Duration::seconds(1)),
                false,
            ),
            (
                start_at("running", crate::now() + time::Duration::seconds(65)),
                false,
            ),
            (start_at("done", crate::now()), false),
            (start_at("pending", crate::now()), false),
            (
                serde_json::json!([{ "name": "start", "state": "running", "started_at": "soon" }]),
                false,
            ),
            (
                serde_json::json!([{ "name": "start", "state": "running", "started_at": null }]),
                false,
            ),
            (serde_json::json!([]), false),
        ] {
            assert!(
                store
                    .update_stages(a.tenant, staging.id, &stages)
                    .await
                    .unwrap()
            );
            assert_eq!(tokens.mint(&sid).await.unwrap().is_some(), gets, "{stages}");
        }
        assert!(
            store
                .update_stages(a.tenant, staging.id, &start_at("running", crate::now()))
                .await
                .unwrap()
        );
        // Backlog T-308: a preview with no expiry time (only a hand-made or legacy row; the
        // pipeline always sets it) gets no token, also while its stage start runs.
        let endless = w
            .deployment_until(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Running,
                "node22",
                None,
            )
            .await;
        assert!(
            store
                .update_stages(a.tenant, endless.id, &start_at("running", crate::now()))
                .await
                .unwrap()
        );
        assert!(
            tokens.mint(&identity_of(&endless)).await.unwrap().is_none(),
            "a running preview without an expiry time"
        );
        for state in [
            DeploymentState::Failed,
            DeploymentState::Superseded,
            DeploymentState::Expired,
        ] {
            assert!(
                store
                    .set_deployment_state(a.tenant, staging.id, state)
                    .await
                    .unwrap()
            );
            assert!(
                tokens.mint(&sid).await.unwrap().is_none(),
                "a preview that ended {state:?}"
            );
        }
        // Not for a preview whose stages run past its expiry time.
        let past = crate::now() - time::Duration::minutes(1);
        let late = w
            .deployment_until(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Running,
                "node22",
                Some(past),
            )
            .await;
        assert!(
            store
                .update_stages(a.tenant, late.id, &start_at("running", crate::now()))
                .await
                .unwrap()
        );
        assert!(tokens.mint(&identity_of(&late)).await.unwrap().is_none());
        // Not for a deployment that does not serve, nor for a static one.
        for (env, state, runtime) in [
            (RecordEnv::Preview, DeploymentState::Expired, "node22"),
            (RecordEnv::Preview, DeploymentState::Failed, "node22"),
            (RecordEnv::Preview, DeploymentState::Superseded, "node22"),
            (RecordEnv::Preview, DeploymentState::RolledBack, "node22"),
            (RecordEnv::Preview, DeploymentState::Pending, "node22"),
            (RecordEnv::Preview, DeploymentState::Ready, "static"),
            (RecordEnv::Preview, DeploymentState::Running, "static"),
            // A live row whose stages run is not the app's live deployment.
            (RecordEnv::Live, DeploymentState::Running, "node22"),
        ] {
            let row = w
                .deployment_until(&a, owner, env, state, runtime, Some(soon))
                .await;
            if state == DeploymentState::Running {
                // Its stage start runs, so only the rule of the case refuses it.
                assert!(
                    store
                        .update_stages(a.tenant, row.id, &start_at("running", crate::now()))
                        .await
                        .unwrap()
                );
            }
            assert!(
                tokens.mint(&identity_of(&row)).await.unwrap().is_none(),
                "{env:?} {state:?} {runtime}"
            );
        }
        // The app's live deployment gets a token; once another one is live, it gets none.
        let old_live = w
            .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
            .await;
        let live_token = tokens.mint(&identity_of(&old_live)).await.unwrap();
        assert!(live_token.is_some(), "the app's live deployment");
        let new_live = w
            .deployment(&a, owner, RecordEnv::Live, DeploymentState::Live, "node22")
            .await;
        let new_token = tokens.mint(&identity_of(&new_live)).await.unwrap();
        assert!(new_token.is_some(), "the app's new live deployment");
        let old_token = tokens.mint(&identity_of(&old_live)).await.unwrap();
        assert!(
            old_token.is_none(),
            "a live deployment that the app no longer names"
        );
    }

    // ------------------------------------------------------------- card LR-4: retired instances

    use crate::apps::deployments::SandboxReleaseNotice as _;

    async fn memory_replicas() -> Replicas {
        let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        Replicas::new(vec![store], TenantId::new(), UserId::new(), NodeId::new()).await
    }

    /// Each function as a test on the memory store and on Postgres (there two pools).
    macro_rules! on_both_stores {
        ($($name:ident),* $(,)?) => {$(
            mod $name {
                #[tokio::test]
                async fn in_memory() {
                    super::$name(super::memory_replicas().await).await;
                }

                #[sqlx::test(migrations = "../../migrations")]
                async fn in_postgres(pool: sqlx::PgPool) {
                    super::$name(super::pg_replicas(pool).await).await;
                }
            }
        )*};
    }

    on_both_stores!(
        a_release_hands_over_to_the_new_instance,
        an_old_instance_makes_room_for_the_new_one,
        a_release_in_a_capped_space_starts_nothing,
        another_replica_stops_the_instance_of_a_process_that_is_gone,
        a_crashed_start_of_a_retired_version_ends,
        a_version_that_a_release_retired_does_not_start,
        failing_stops_do_not_hide_the_next_retired_slot,
        the_sweep_leaves_every_other_instance_alone,
        a_rollback_during_a_sweep_keeps_its_instance,
    );

    impl Replicas {
        async fn state(&self, id: InstanceId) -> InstanceState {
            self.driver.status(self.tenant, id).await.unwrap().state
        }

        /// The time until `id` is stopped.
        async fn stopped_after(&self, id: InstanceId) -> Duration {
            let begun = tokio::time::Instant::now();
            while self.state(id).await != InstanceState::Stopped {
                assert!(begun.elapsed() < Duration::from_secs(20), "it still runs");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            begun.elapsed()
        }

        /// Answers a request for `row` with `d` and gives its instance.
        async fn serve(&self, d: &SandboxDirectory, row: &DeploymentRow) -> InstanceId {
            let env = match row.environment {
                RecordEnv::Live => AppEnv::Live,
                RecordEnv::Preview => AppEnv::Preview,
            };
            let q = query(row, env);
            let answer = d.upstream(&q).await.unwrap();
            assert!(matches!(answer, UpstreamAnswer::Ready { .. }), "{answer:?}");
            d.instance_of(&q).unwrap()
        }

        async fn slot_instance(&self, row: &DeploymentRow) -> Option<InstanceId> {
            self.stores[0]
                .sandbox_slot(self.tenant, row.id, row.environment)
                .await
                .unwrap()
                .and_then(|s| s.instance)
                .map(InstanceId)
        }

        async fn publish(&self, live: &DeploymentRow) -> DeploymentRow {
            self.release(Some(live.id), ReleaseKind::Publish, None)
                .await
        }

        /// A preview that ended, whose slot names `instance`, or one of its own that runs.
        async fn retired(&self, instance: Option<InstanceId>) -> (DeploymentRow, InstanceId) {
            let row = self.row().await;
            let id = match instance {
                Some(id) => id,
                None => {
                    let spec = spec_for(identity_of(&row), Vec::new());
                    self.driver
                        .start_as(spec, InstanceId::new())
                        .await
                        .unwrap()
                        .id
                }
            };
            self.stores[0]
                .put_sandbox_instance(self.tenant, row.id, RecordEnv::Preview, id.0, None)
                .await
                .unwrap();
            let done = self.stores[0]
                .set_deployment_state(self.tenant, row.id, DeploymentState::Superseded)
                .await
                .unwrap();
            assert!(done);
            (row, id)
        }
    }

    /// The times of the card: 70 s in the process that released, 120 s in another one.
    #[test]
    fn the_times_of_a_release_keep_the_bounds() {
        let (sweep, grace) = (Duration::from_secs(30), Duration::from_secs(10));
        assert!(RELEASE_DRAIN + grace <= Duration::from_secs(70));
        assert!(RELEASE_DRAIN + sweep + grace <= Duration::from_secs(120));
        // On a full node: not longer than the 15 s that a sweep took on average.
        assert!(RELEASE_START_WAIT <= sweep / 2);
    }

    /// The old instance runs until the new one is healthy, or until the drain ends, after a publish
    /// and after a rollback by a person. An automatic rollback ends it at the next sweep. An app
    /// that sleeps stays asleep.
    async fn a_release_hands_over_to_the_new_instance(r: Replicas) {
        let command: Arc<Mutex<Vec<String>>> = Arc::default();
        let idle: Arc<Mutex<Option<Duration>>> = Arc::default();
        let spec: SpecMaker = {
            let (command, idle) = (command.clone(), idle.clone());
            Arc::new(move |row: DeploymentRow| {
                let mut spec = spec_for(identity_of(&row), command.lock().unwrap().clone());
                spec.kind = WorkloadKind::Service(ServiceSpec {
                    port: 3000,
                    health: Some(HealthCheck {
                        path: "/health".into(),
                        interval: Duration::from_millis(50),
                        failure_threshold: 2,
                    }),
                    idle_timeout: *idle.lock().unwrap(),
                });
                Box::pin(async move { Some(spec) })
            })
        };
        let set = |steps: &[&str]| {
            *command.lock().unwrap() = steps.iter().map(|s| (*s).to_owned()).collect();
        };
        let drain = Duration::from_secs(10);
        let d = r
            .replica_of(0, spec.clone())
            .with_release_drain(drain, drain);
        let other = r
            .replica_of(1, spec.clone())
            .with_release_drain(drain, drain);

        // A publish: the new instance gets healthy after a while.
        set(&["serve"]);
        let v1 = r.release(None, ReleaseKind::Publish, None).await;
        let old = r.serve(&d, &v1).await;
        set(&["sleep:3000", "serve"]);
        let v2 = r.publish(&v1).await;
        d.released(v1.id, v2.clone());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(d.sweep().await + other.sweep().await, 0);
        assert_eq!(r.state(old).await, InstanceState::Running);
        assert!(r.stopped_after(old).await < Duration::from_secs(8));
        let new = r.slot_instance(&v2).await.expect("the new one runs");
        let st = r.driver.status(r.tenant, new).await.unwrap();
        assert!(!st.warming && st.health == Health::Healthy, "{st:?}");
        // The slot is cleared right after the stop.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(r.slot_instance(&v1).await, None);

        // A rollback by a person to a version that never gets healthy: the drain ends it.
        let drain = Duration::from_millis(1500);
        let d = r
            .replica_of(0, spec.clone())
            .with_release_drain(drain, drain);
        set(&["unhealthy", "serve"]);
        let begun = tokio::time::Instant::now();
        let v3 = r.release(Some(v2.id), ReleaseKind::Rollback, None).await;
        d.released(v2.id, v3.clone());
        r.stopped_after(new).await;
        assert!(begun.elapsed() >= Duration::from_millis(1300), "too early");

        // An automatic rollback: no drain.
        set(&["serve"]);
        let v4 = r.publish(&v3).await;
        let broken = r.serve(&other, &v4).await;
        let details = RollbackDetails {
            reason: RollbackReason::ErrorRate,
            error_rate_before: Some(0.0),
            error_rate_after: Some(0.5),
            claim: None,
        };
        *idle.lock().unwrap() = Some(Duration::from_millis(150));
        let v5 = r
            .release(Some(v4.id), ReleaseKind::Rollback, Some(details))
            .await;
        other.sweep().await;
        assert_eq!(r.state(broken).await, InstanceState::Stopped);

        // An app that sleeps.
        let asleep = r.serve(&other, &v5).await;
        while r.state(asleep).await != InstanceState::ScaledToZero {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let starts = r.starts();
        let v6 = r.publish(&v5).await;
        other.released(v5.id, v6);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(r.starts(), starts);
    }

    /// Without room for two instances the old one goes first: at once when the workspace is full,
    /// and after [`RELEASE_START_WAIT`] when the new one only starts (a pod that waits for a node).
    async fn an_old_instance_makes_room_for_the_new_one(r: Replicas) {
        let limit = SandboxLimit::new(1, Duration::from_secs(600));
        let d = r.replica(0, None).with_limit(limit);
        let v1 = r.release(None, ReleaseKind::Publish, None).await;
        let first = r.serve(&d, &v1).await;
        let v2 = r.publish(&v1).await;
        d.released(v1.id, v2.clone());
        assert!(r.stopped_after(first).await < Duration::from_secs(5));
        let second = loop {
            if let Some(id) = r.slot_instance(&v2).await {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(r.state(second).await, InstanceState::Running);

        let d = r
            .replica(0, None)
            .with_release_drain(Duration::from_secs(60), Duration::from_secs(1));
        let begun = tokio::time::Instant::now();
        let v3 = r.publish(&v2).await;
        *r.driver.no_room.lock().unwrap() = Some(v3.id);
        d.released(v2.id, v3.clone());
        r.stopped_after(second).await;
        assert!(begun.elapsed() >= Duration::from_millis(800), "too early");
        assert!(begun.elapsed() < Duration::from_secs(10), "too late");
        // The place is free: the start that waited goes on, with the same instance.
        let waiting = r.slot_instance(&v3).await.unwrap();
        *r.driver.no_room.lock().unwrap() = None;
        assert_eq!(r.serve(&d, &v3).await, waiting);
    }

    /// A space over its usage cap gets no new instance from a release, and the old one still ends:
    /// when the cap was there at the release, and when it came while the old one made room.
    async fn a_release_in_a_capped_space_starts_nothing(r: Replicas) {
        for free in [0, 1] {
            let live = r.stores[0]
                .get_app(r.tenant, r.app)
                .await
                .unwrap()
                .unwrap()
                .live_deployment_id;
            let v1 = r.release(live, ReleaseKind::Publish, None).await;
            // The cap stops the space from the question number `free` on.
            let asked = Arc::new(AtomicUsize::new(0));
            // It counts only from the release on: the requests before it ask too.
            let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let cap: CapCheck = {
                let (asked, armed, tenant) = (asked.clone(), armed.clone(), r.tenant);
                Arc::new(move |of, env| {
                    assert_eq!((of, env), (tenant, RecordEnv::Live));
                    armed.load(Ordering::SeqCst) && asked.fetch_add(1, Ordering::SeqCst) >= free
                })
            };
            *r.caps.lock().unwrap() = Some(cap);
            let drain = Duration::from_secs(1);
            let d = r
                .replica(0, None)
                .with_limit(SandboxLimit::new(1, Duration::from_secs(600)))
                .with_release_drain(drain, drain);
            let old = r.serve(&d, &v1).await;
            let starts = r.starts();
            let v2 = r.publish(&v1).await;
            armed.store(true, Ordering::SeqCst);
            d.released(v1.id, v2.clone());
            r.stopped_after(old).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(asked.load(Ordering::SeqCst), free + 1);
            assert_eq!(r.starts(), starts, "free: {free}");
            assert_eq!(r.slot_instance(&v2).await, None);
        }
    }

    /// The process that started the instance is gone: another one stops it after the drain and
    /// clears the slot. A further release does not make the drain longer.
    async fn another_replica_stops_the_instance_of_a_process_that_is_gone(r: Replicas) {
        let v1 = r.release(None, ReleaseKind::Publish, None).await;
        let old = r.serve(&r.replica(0, None), &v1).await;
        let v2 = r.publish(&v1).await;
        let drain = Duration::from_secs(4);
        let other = r.replica(1, None).with_release_drain(drain, drain);
        assert_eq!(other.sweep().await, 0);
        assert_eq!(r.state(old).await, InstanceState::Running);
        tokio::time::sleep(drain).await;
        r.publish(&v2).await;
        assert_eq!(other.sweep().await, 1);
        assert_eq!(r.state(old).await, InstanceState::Stopped);
        assert_eq!(r.slot_instance(&v1).await, None);
        assert_eq!(other.sweep().await, 0);
    }

    /// A process ended while it started an instance, and a release retired the version: once the
    /// lease ran out, another process stops the instance and frees the slot.
    async fn a_crashed_start_of_a_retired_version_ends(r: Replicas) {
        let v1 = r.release(None, ReleaseKind::Publish, None).await;
        let claim = SlotClaim {
            pending: Uuid::now_v7(),
            token: Uuid::now_v7(),
            lease: Duration::from_secs(600),
            replaces: None,
            abandoned: None,
        };
        let claimed = r.stores[0]
            .claim_sandbox_slot(r.tenant, v1.id, RecordEnv::Live, claim)
            .await
            .unwrap();
        assert!(claimed.is_none());
        let id = InstanceId(claim.pending);
        let spec = spec_for(identity_of(&v1), Vec::new());
        r.driver.start_as(spec, id).await.unwrap();
        r.publish(&v1).await;
        let other = r.replica(1, None);
        other.sweep().await;
        assert_eq!(r.state(id).await, InstanceState::Running, "its lease lives");
        // What the end of the lease leaves.
        r.stores[0]
            .abandon_sandbox_start(r.tenant, v1.id, RecordEnv::Live, claim.token)
            .await
            .unwrap();
        other.sweep().await;
        assert_eq!(r.state(id).await, InstanceState::Stopped);
        let slot = r.stores[0]
            .sandbox_slot(r.tenant, v1.id, RecordEnv::Live)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((slot.instance, slot.pending), (None, None));
    }

    /// A release while the spec of the old version is made: that version starts no more.
    async fn a_version_that_a_release_retired_does_not_start(r: Replicas) {
        let r = Arc::new(r);
        let spec: SpecMaker = {
            let r = r.clone();
            Arc::new(move |row: DeploymentRow| {
                let r = r.clone();
                Box::pin(async move {
                    r.publish(&row).await;
                    Some(spec_for(identity_of(&row), Vec::new()))
                })
            })
        };
        let d = r.replica_of(0, spec);
        let v1 = r.release(None, ReleaseKind::Publish, None).await;
        let answer = d.upstream(&query(&v1, AppEnv::Live)).await.unwrap();
        assert!(matches!(answer, UpstreamAnswer::NotRunning), "{answer:?}");
        assert_eq!(r.starts(), 0);
        assert_eq!(r.slot_instance(&v1).await, None);
    }

    /// A full page of slots whose stop fails: the next sweep reads the ones after them.
    async fn failing_stops_do_not_hide_the_next_retired_slot(r: Replicas) {
        let mut slots = Vec::new();
        for _ in 0..=RETIRED_PAGE {
            let (row, id) = r.retired(None).await;
            slots.push((row.id, id));
        }
        slots.sort_unstable_by_key(|(deployment, _)| *deployment);
        let (_, last) = slots.pop().unwrap();
        *r.driver.failing_stops.lock().unwrap() = slots.iter().map(|(_, id)| *id).collect();
        let d = r.replica(1, None);
        assert_eq!(d.sweep().await, 0);
        assert_eq!(r.state(last).await, InstanceState::Running);
        assert_eq!(d.sweep().await, 1);
        assert_eq!(r.state(last).await, InstanceState::Stopped);
        r.driver.failing_stops.lock().unwrap().clear();
        // Another process reads them again from the store.
        assert_eq!(r.replica(0, None).sweep().await, slots.len());
    }

    /// What serves, a start check of a preview, an instance of another deployment that a retired
    /// slot names, and one of another tenant: none stops.
    async fn the_sweep_leaves_every_other_instance_alone(r: Replicas) {
        let none = Duration::ZERO;
        let d = r.replica(0, None).with_release_drain(none, none);
        let live = r.release(None, ReleaseKind::Publish, None).await;
        let live = r.serve(&d, &live).await;
        let preview = r.serve(&d, &r.row().await).await;

        let mut check = crate::apps::store::conformance::deployment(
            r.app,
            RecordEnv::Preview,
            DeploymentState::Running,
        );
        check.expires_at = Some(crate::now() + time::Duration::hours(1));
        let ctx = Context {
            tenant: r.tenant,
            actor: Actor::user(r.user),
            scope: None,
            idempotency_key: None,
        };
        let check = r.stores[0].insert_deployment(&ctx, check).await.unwrap();
        let started_at = crate::now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        let stages = serde_json::json!([
            { "name": "start", "state": "running", "started_at": started_at }
        ]);
        assert!(
            r.stores[0]
                .update_stages(r.tenant, check.id, &stages)
                .await
                .unwrap()
        );
        let start = async |identity: WorkloadIdentity| {
            r.registry.push(&identity, &digest());
            let spec = spec_for(identity, Vec::new());
            r.driver.start_as(spec, InstanceId::new()).await.unwrap().id
        };
        let check = start(identity_of(&check)).await;
        d.register(r.tenant, check).await.unwrap();
        let foreign = WorkloadIdentity {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        };
        let foreign_tenant = foreign.tenant;
        let foreign = start(foreign).await;
        r.retired(Some(preview)).await;
        r.retired(Some(foreign)).await;

        let other = r.replica(1, None).with_release_drain(none, none);
        for _ in 0..2 {
            assert_eq!(d.sweep().await, 0);
            assert_eq!(other.sweep().await, 0);
        }
        for id in [live, preview, check] {
            assert_eq!(r.state(id).await, InstanceState::Running);
        }
        let st = r.driver.status(foreign_tenant, foreign).await.unwrap();
        assert_eq!(st.state, InstanceState::Running);
    }

    /// A person rolls back to a version while another process stops its old instance: the version
    /// goes live as a new deployment with an instance of its own, which the stop does not reach.
    async fn a_rollback_during_a_sweep_keeps_its_instance(r: Replicas) {
        let r = Arc::new(r);
        let none = Duration::ZERO;
        let d = r.replica(0, None).with_release_drain(none, none);
        let other = r.replica(1, None).with_release_drain(none, none);
        let v1 = r.release(None, ReleaseKind::Publish, None).await;
        let old = r.serve(&d, &v1).await;
        let v2 = r.publish(&v1).await;
        let (told, back) = tokio::sync::oneshot::channel();
        // Between the sweep's look at the old instance and its stop.
        *r.driver.after_status.lock().unwrap() = Some(Box::pin({
            let (r, d) = (r.clone(), d.clone());
            async move {
                let v3 = r.release(Some(v2.id), ReleaseKind::Rollback, None).await;
                let id = r.serve(&d, &v3).await;
                let _ = told.send((v3, id));
            }
        }));
        assert_eq!(other.sweep().await, 1);
        let (v3, new) = back.await.unwrap();
        assert_ne!(v3.id, v1.id);
        assert_eq!(r.state(old).await, InstanceState::Stopped);
        assert_eq!(d.sweep().await + other.sweep().await, 0);
        assert_eq!(r.serve(&d, &v3).await, new);
        assert_eq!(r.serve(&other, &v3).await, new);
    }

    /// A store that fails stops nothing: neither what the process holds nor what the store names.
    async fn a_store_error_stops_nothing(
        r: Replicas,
        d: SandboxDirectory,
        fail: impl AsyncFnOnce(),
    ) {
        let (_, held) = r.retired(None).await;
        d.register(r.tenant, held).await.unwrap();
        let (_, named) = r.retired(None).await;
        fail().await;
        assert_eq!(d.sweep().await, 0);
        assert_eq!(r.state(held).await, InstanceState::Running);
        assert_eq!(r.state(named).await, InstanceState::Running);
    }

    #[tokio::test]
    async fn a_store_error_stops_nothing_in_memory() {
        let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let (t, u, n) = (TenantId::new(), UserId::new(), NodeId::new());
        let r = Replicas::new(vec![store.clone()], t, u, n).await;
        let d = r.replica(0, None);
        a_store_error_stops_nothing(r, d, async || {
            store.faults.sandbox_reads.store(true, Ordering::SeqCst);
        })
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_store_error_stops_nothing_in_postgres(pool: sqlx::PgPool) {
        let own = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        let mut r = pg_replicas(pool).await;
        r.stores
            .push(Arc::new(crate::apps::store::postgres::PgAppStore::new(
                own.clone(),
            )));
        let d = r.replica(2, None);
        a_store_error_stops_nothing(r, d, async || own.close().await).await;
    }

    #[tokio::test]
    async fn a_panicking_flight_clears_its_slot_so_the_next_request_wakes() {
        let w = world().await;
        let (a, owner) = w.tenant_app("panicwake").await;
        let row = w
            .deployment(
                &a,
                owner,
                RecordEnv::Preview,
                DeploymentState::Ready,
                "node22",
            )
            .await;
        let mut spec = spec_for(identity_of(&row), Vec::new());
        if let WorkloadKind::Service(ref mut svc) = spec.kind {
            svc.idle_timeout = Some(Duration::from_millis(20));
        }
        let st = w.driver.start(spec).await.unwrap();
        let d = w.directory(None);
        d.register(a.tenant, st.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            w.driver.status(a.tenant, st.id).await.unwrap().state,
            InstanceState::ScaledToZero
        );

        w.driver.panic_next_wake.store(true, Ordering::SeqCst);
        let q = query(&row, AppEnv::Preview);
        assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
        assert_eq!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready {
                url: format!("http://sandbox-{}.internal:3000", row.id.simple())
            }
        );
        assert_eq!(w.driver.wakes.load(Ordering::SeqCst), 2);
    }
}
