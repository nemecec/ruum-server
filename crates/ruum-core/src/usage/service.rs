//! The usage of a server process (card I-8): the periodic work ([`UsageService::pass`]), the
//! `Usage.apps` of `getLimits`, and what a hard cap stops.
//!
//! **An unknown state changes nothing.** When the sums or a plan cannot be read, the levels stay
//! as they were and no app starts again. A replica that starts takes the stored suspensions
//! first, so a space that another replica stopped stays stopped until a complete check says
//! otherwise.
//!
//! Every process that records meters flushes them ([`UsageService::run_flusher`]). Every serving
//! replica runs the same pass. The work is safe to repeat and to run at the same
//! time: a batch is added once, a request count only as far as it is new, one process
//! measures a day's storage, and each replica reads the caps' state from the same stored sums.
//!
//! **What a cap stops** ([`super::caps`]). The pass compares the month's sums (UTC) with the
//! caps and keeps the level of each space that is over one ([`UsageService::stops`]). The core
//! refuses the gateway's requests for a stopped deployment and new previews with it. Then the
//! pass stops the instances: the previews first, then the live ones. A live app gets the state
//! `suspended`, reason `over_limit`. Nothing is deleted. When the space is below its caps again
//! (a new month, a higher cap or none), the same pass lets the apps serve.

use super::buffer::BufferedSink;
use super::caps::{CapLevel, UsageCaps};
use super::requests::{RequestCounts, SlotCounts};
use super::runtime::{BuildRun, EgressProxies, EgressUsage, RunKey, RunUse, RuntimeMeter};
use super::store::{
    Batch, Counter, Payer, RUN_LIFE, SLOT_LIFE, StorageClaim, Suspension, UsageStore,
};
use super::{Charged, Meter, UsageEvent, UsageSink, hour_of, month_of};
use crate::apps::AppService;
use crate::apps::sandboxes::is_sandbox;
use crate::apps::store::{DeploymentState, Environment, GatewayMetricSlot};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::paging::PageRequest;
use crate::providers::store::{ReportOutcome, TypedNodeRow};
use crate::providers::{ProviderState, ProviderStatus};
use crate::runtime::{self, WorkloadIdentity};
use crate::tenants::Plan;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

/// How often a server process writes its meters and checks the caps. A process that dies loses
/// at most this much.
pub const PASS_EVERY: Duration = Duration::from_secs(5 * 60);
/// How long a process that stops waits for its last flush.
const STOP_LIMIT: Duration = Duration::from_secs(5);
/// The reason of an app that a cap suspended.
pub const OVER_LIMIT: &str = "over_limit";
const PAGE: u32 = 100;
/// A failed check of the caps is tried again after this.
const RETRY_CHECK: Duration = Duration::from_secs(30);
/// The most batches of the egress proxy that one flush takes.
const EGRESS_BATCHES: usize = 4;

/// The end of the hour of `now`: the exclusive end of the current month's use. A row of a later
/// hour (a clock that is ahead) is not in it, so on the last day of a month nothing of the next
/// one is.
fn hour_end(now: OffsetDateTime) -> OffsetDateTime {
    hour_of(now) + time::Duration::hours(1)
}

/// `AppUsage` of `openapi.yaml`: the use of a space's apps in the current month (UTC).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppUsage {
    pub apps: u32,
    /// Live apps and previews together.
    pub instance_seconds: i64,
    pub requests: i64,
    pub egress_bytes: i64,
    pub telemetry_bytes: i64,
    pub build_seconds: i64,
    pub check_seconds: i64,
    /// The newest daily snapshot.
    pub storage_bytes: i64,
    /// `None`: this server publishes and delivers no events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<EventUsage>,
}

/// `AppUsage.events` of `openapi.yaml`: the events between the apps of a space (card R-6d2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventUsage {
    pub accepted: i64,
    pub deliveries: i64,
    /// Now, not in the month.
    pub stored_bytes: i64,
}

/// The parts that the apps area is built with: the sink that the areas record into and the
/// meter that the runtime driver and the builder report to.
#[derive(Clone)]
pub struct UsageParts {
    pub store: Arc<dyn UsageStore>,
    pub sink: Arc<BufferedSink>,
    pub meter: Arc<RuntimeMeter>,
}

impl UsageParts {
    pub fn new(store: Arc<dyn UsageStore>) -> Self {
        Self {
            sink: Arc::new(BufferedSink::new(store.clone())),
            store,
            meter: Arc::new(RuntimeMeter::new()),
        }
    }
}

type CapsOf = Arc<dyn Fn(Plan) -> UsageCaps + Send + Sync>;

pub struct UsageService {
    parts: UsageParts,
    apps: Arc<AppService>,
    caps: CapsOf,
    egress: Option<Arc<dyn EgressProxies>>,
    /// The spaces over a cap, as the last pass found them.
    levels: RwLock<HashMap<TenantId, CapLevel>>,
    requests: RequestCounts,
    /// The day whose storage this process has seen measured for every space.
    storage_done: Mutex<Option<Date>>,
}

impl UsageService {
    pub fn new(parts: UsageParts, apps: Arc<AppService>) -> Self {
        Self {
            parts,
            apps,
            caps: Arc::new(UsageCaps::of),
            egress: None,
            levels: RwLock::default(),
            requests: RequestCounts::default(),
            storage_done: Mutex::default(),
        }
    }

    /// Takes the caps of a plan from `caps` (default [`UsageCaps::of`]: none).
    pub fn with_caps(mut self, caps: impl Fn(Plan) -> UsageCaps + Send + Sync + 'static) -> Self {
        self.caps = Arc::new(caps);
        self
    }

    /// Meters the counters of the egress proxies.
    pub fn with_egress(mut self, egress: Arc<dyn EgressProxies>) -> Self {
        self.egress = Some(egress);
        self
    }

    pub fn store(&self) -> &Arc<dyn UsageStore> {
        &self.parts.store
    }

    pub fn sink(&self) -> &Arc<BufferedSink> {
        &self.parts.sink
    }

    pub fn meter(&self) -> &Arc<RuntimeMeter> {
        &self.parts.meter
    }

    /// `Usage.apps` of `getLimits`. It shows what the passes of the server processes have
    /// written, so it is a few minutes behind. The caller checks the right to read it.
    pub async fn app_usage(&self, tenant: TenantId) -> Result<AppUsage> {
        self.app_usage_at(tenant, crate::now()).await
    }

    pub(super) async fn app_usage_at(
        &self,
        tenant: TenantId,
        now: OffsetDateTime,
    ) -> Result<AppUsage> {
        let t = self
            .parts
            .store
            .totals(tenant, month_of(now), hour_end(now))
            .await?;
        Ok(AppUsage {
            apps: self.apps.plan_count(tenant).await?,
            instance_seconds: t.instance_seconds(),
            requests: t.get(Meter::Requests),
            egress_bytes: t.get(Meter::EgressBytes),
            telemetry_bytes: t.get(Meter::TelemetryBytes),
            build_seconds: t.get(Meter::BuildSeconds),
            check_seconds: t.get(Meter::CheckSeconds),
            storage_bytes: self
                .parts
                .store
                .storage_bytes(tenant)
                .await?
                .unwrap_or_default(),
            events: match self.apps.events_enabled() {
                false => None,
                true => Some(EventUsage {
                    accepted: t.get(Meter::EventMessages),
                    deliveries: t.get(Meter::EventDeliveries),
                    stored_bytes: self.apps.deps().events.stored(tenant).await?,
                }),
            },
        })
    }

    // ---------------------------------------------------------------------------- the caps

    fn level(&self, tenant: TenantId) -> CapLevel {
        self.levels
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&tenant)
            .copied()
            .unwrap_or_default()
    }

    /// Whether a cap stops the deployments of `env` of the space now. Memory only: it costs a
    /// request nothing.
    pub fn stops(&self, tenant: TenantId, env: Environment) -> bool {
        self.level(tenant).stops(env)
    }

    /// `403 plan_limit_reached` when a cap stops the deployments of `env`: before a new preview
    /// (`Preview`) and before a publish or a rollback (`Live`).
    pub fn check_cap(&self, tenant: TenantId, env: Environment) -> Result<()> {
        if !self.stops(tenant, env) {
            return Ok(());
        }
        let what = match env {
            Environment::Preview => "previews",
            Environment::Live => "apps",
        };
        Err(Error::Api(
            ApiError::new(
                ErrorCode::PlanLimitReached,
                format!(
                    "the space has reached its usage limit of this month; its {what} are stopped"
                ),
            )
            .with_hint("wait for the next month or move to a larger plan"),
        ))
    }

    /// Reads the stored suspensions and stops their spaces in this process: what another replica
    /// stopped (or this one before a restart) is stopped here too until a complete check says
    /// otherwise.
    async fn adopt_suspensions(&self) -> Result<Vec<Suspension>> {
        let suspended = self.parts.store.suspensions().await?;
        let mut levels = self.levels.write().unwrap_or_else(|e| e.into_inner());
        for s in &suspended {
            levels.insert(s.tenant, CapLevel::Suspended);
        }
        Ok(suspended)
    }

    /// Compares the month's use of every space with its caps, and stops or starts what changed
    /// (see the module docs). An error leaves the levels as they were and starts no app again.
    pub async fn enforce(&self, now: OffsetDateTime) -> Result<()> {
        let suspended = self.adopt_suspensions().await?;
        let off = [Plan::Free, Plan::Personal, Plan::Team]
            .into_iter()
            .all(|p| (self.caps)(p) == UsageCaps::OFF);
        let mut levels = HashMap::new();
        if !off {
            let to = hour_end(now);
            for (tenant, used) in self.parts.store.all_totals(month_of(now), to).await? {
                let plan = match self.apps.deps().tenants.find(tenant).await {
                    Ok(t) => t.plan,
                    Err(e) if crate::nodes::rules::is_not_found(&e) => continue,
                    Err(e) => return Err(e),
                };
                let level = (self.caps)(plan).level(&used);
                if level != CapLevel::Open {
                    levels.insert(tenant, level);
                }
            }
        }
        // First the requests and the new previews, then the instances that run.
        *self.levels.write().unwrap_or_else(|e| e.into_inner()) = levels.clone();
        for (tenant, level) in &levels {
            if let Err(e) = self.stop_space(*tenant, *level).await {
                tracing::warn!(target: "ruum::usage", %tenant, error = %e,
                    "could not stop every app of a space over its cap; the next pass goes on");
            }
        }
        for s in suspended {
            if levels.get(&s.tenant) == Some(&CapLevel::Suspended) {
                continue;
            }
            if let Err(e) = self.resume(s).await {
                tracing::warn!(target: "ruum::usage", tenant = %s.tenant, app = %s.app, error = %e,
                    "could not start a suspended app again; the next pass tries again");
            }
        }
        Ok(())
    }

    /// The previews of every app first, then (over the cap of the space) the live apps.
    async fn stop_space(&self, tenant: TenantId, level: CapLevel) -> Result<()> {
        let apps = self.app_ids(tenant).await?;
        for app in &apps {
            self.stop_previews(tenant, *app).await?;
        }
        if level == CapLevel::Suspended {
            for app in &apps {
                self.suspend(tenant, *app).await?;
            }
        }
        Ok(())
    }

    async fn app_ids(&self, tenant: TenantId) -> Result<Vec<NodeId>> {
        let store = self.apps.store();
        let mut out: Vec<NodeId> = Vec::new();
        loop {
            let page = store
                .list_app_ids(tenant, out.last().copied(), PAGE)
                .await?;
            let last = page.len() < PAGE as usize;
            out.extend(page);
            if last {
                return Ok(out);
            }
        }
    }

    async fn stop_previews(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut cursor = None;
        loop {
            let page = PageRequest {
                cursor,
                limit: Some(PAGE),
            };
            let page = self
                .apps
                .store()
                .list_open_previews(tenant, app, crate::now(), false, page)
                .await?;
            for d in &page.items {
                if is_sandbox(d.manifest.as_ref()) {
                    self.stop_instances(tenant, app, d.id, runtime::Environment::Preview)
                        .await?;
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(());
            }
        }
    }

    /// Stops every instance of one deployment. The next request finds none and is refused.
    async fn stop_instances(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        environment: runtime::Environment,
    ) -> Result<()> {
        let identity = WorkloadIdentity {
            tenant,
            app,
            deployment,
            environment,
        };
        let failed = |e: runtime::RuntimeError| Error::Internal(format!("runtime: {}", e.code()));
        let driver = &self.apps.deps().runtime;
        for i in driver.instances_of(&identity).await.map_err(failed)? {
            match driver.stop(tenant, i).await {
                Ok(()) | Err(runtime::RuntimeError::NotFound { .. }) => {}
                Err(e) => return Err(failed(e)),
            }
        }
        Ok(())
    }

    /// Suspends one app that has a live deployment. An app in the trash, a failed one and one
    /// that is suspended already keep their state.
    async fn suspend(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let Some(row) = self.apps.store().get_app(tenant, app).await? else {
            return Ok(());
        };
        let Some(live) = row.live_deployment_id else {
            return Ok(());
        };
        self.mark_suspended(Suspension { tenant, app }).await?;
        let sandbox = self
            .apps
            .store()
            .get_deployment(tenant, app, live)
            .await?
            .is_some_and(|d| is_sandbox(d.manifest.as_ref()));
        if sandbox {
            self.stop_instances(tenant, app, live, runtime::Environment::Live)
                .await?;
        }
        Ok(())
    }

    /// Writes the suspension and then the state of the app: an app with the reason
    /// [`OVER_LIMIT`] always has its suspension, so a later pass finds it and starts it again.
    pub(super) async fn mark_suspended(&self, s: Suspension) -> Result<()> {
        let _lock = self.parts.store.lock_space(s.tenant).await?;
        let Some(typed) = self.apps.deps().typed.get(s.tenant, s.app).await? else {
            return Ok(());
        };
        if matches!(
            typed.state,
            ProviderState::Suspended | ProviderState::Failed | ProviderState::Deleted
        ) {
            return Ok(());
        }
        self.parts.store.add_suspension(s).await?;
        let reason = Some(OVER_LIMIT);
        if self
            .report(s.tenant, &typed, ProviderState::Suspended, reason)
            .await?
        {
            tracing::info!(target: "ruum::usage", tenant = %s.tenant, app = %s.app,
                "an app is suspended: its space is over its usage cap");
        }
        Ok(())
    }

    /// Lets an app that a cap suspended serve again. Any other state stays (for example an app
    /// that went into the trash since).
    pub(super) async fn resume(&self, s: Suspension) -> Result<()> {
        let _lock = self.parts.store.lock_space(s.tenant).await?;
        if let Some(typed) = self.apps.deps().typed.get(s.tenant, s.app).await?
            && typed.state == ProviderState::Suspended
            && typed.reason.as_deref() == Some(OVER_LIMIT)
        {
            if !self
                .report(s.tenant, &typed, ProviderState::Ready, None)
                .await?
            {
                // A newer report came in between: the next pass reads the state again.
                return Ok(());
            }
            tracing::info!(target: "ruum::usage", tenant = %s.tenant, app = %s.app,
                "a suspended app serves again: its space is below its usage cap");
        }
        self.parts.store.remove_suspension(s).await
    }

    /// Reports a state one generation after the one that was read. `false` when a report that
    /// came since (the trash, a restore) wins.
    async fn report(
        &self,
        tenant: TenantId,
        read: &TypedNodeRow,
        state: ProviderState,
        reason: Option<&str>,
    ) -> Result<bool> {
        let status = ProviderStatus {
            node_id: read.node_id,
            state,
            generation: read.generation + 1,
            observed_version_id: read.observed_version,
            reason: reason.map(str::to_string),
            message: None,
            detail: Some(read.detail.clone()),
            export: None,
            at: crate::now(),
        };
        let typed = &self.apps.deps().typed;
        Ok(typed.report(tenant, &status).await? == ReportOutcome::Stored)
    }

    // ---------------------------------------------------------------------------- the meters

    /// Keeps the request counts of a gateway's report for the next flush ([`super::requests`]).
    pub fn observe_requests(&self, slots: &[GatewayMetricSlot], received_at: OffsetDateTime) {
        for s in slots {
            self.requests.observe(s, received_at);
        }
    }

    /// Counts the requests of the gateways' reports. What cannot be stored now waits.
    async fn count_requests(&self, now: OffsetDateTime) {
        for (tenant, mut slots) in self.requests.take() {
            slots.retain(|k, _| {
                let fresh = now - k.slot_at < SLOT_LIFE;
                if !fresh {
                    tracing::error!(target: "ruum::usage", %tenant, app = %k.app,
                        "a request count could not be stored for a day; it is given up");
                }
                fresh
            });
            let stored = async {
                let slots = self.live_slots(tenant, &slots).await?;
                self.parts.store.add_slots(tenant, &slots).await
            };
            if let Err(e) = stored.await {
                tracing::warn!(target: "ruum::usage", %tenant, error = %e,
                    "could not store the request counts of a space; the next flush tries again");
                for (k, n) in slots {
                    self.requests.keep(tenant, k, n);
                }
            }
        }
    }

    /// The slots whose deployment is a live one (also a replaced one) of the app and the tenant
    /// that the report names. A gateway's report charges nobody else.
    async fn live_slots(&self, tenant: TenantId, slots: &SlotCounts) -> Result<SlotCounts> {
        let mut known: HashMap<(NodeId, Uuid), bool> = HashMap::new();
        let mut out = SlotCounts::new();
        for (k, n) in slots {
            let id = (k.app, k.deployment);
            let ok = match known.get(&id) {
                Some(ok) => *ok,
                None => {
                    let store = self.apps.store();
                    let d = store.get_deployment(tenant, k.app, k.deployment).await?;
                    let ok = d.is_some_and(|d| d.environment == Environment::Live);
                    known.insert(id, ok);
                    ok
                }
            };
            if ok {
                out.insert(*k, *n);
            }
        }
        Ok(out)
    }

    /// Counts the batches of every egress proxy. One that does not answer holds up no other.
    async fn count_egress(&self, now: OffsetDateTime) -> Result<()> {
        let Some(egress) = &self.egress else {
            return Ok(());
        };
        let proxies = egress.proxies().await?;
        let counted = proxies.iter().map(|p| self.count_proxy(p.as_ref(), now));
        for failed in futures::future::join_all(counted).await {
            if let Err(e) = failed {
                tracing::warn!(target: "ruum::usage", error = %e,
                    "could not count the egress of a proxy; it keeps it for the next flush");
            }
        }
        Ok(())
    }

    /// Stores the batches of one egress proxy, and confirms each one after every space's part
    /// is stored. The proxy's batch ID is the ID of the stored batches, so a batch that comes
    /// again counts once.
    ///
    /// The proxy's word is not enough to charge a space: the core looks up every deployment
    /// ([`Self::egress_payer`]). An hour that has not begun (the proxy's clock is ahead) counts
    /// as the current one.
    async fn count_proxy(&self, egress: &dyn EgressUsage, now: OffsetDateTime) -> Result<()> {
        let mut stored = None;
        for _ in 0..EGRESS_BATCHES {
            let batch = egress.next(stored).await?;
            if batch.hours.is_empty() {
                return Ok(());
            }
            let mut spaces: BTreeMap<TenantId, Batch> = BTreeMap::new();
            let mut payers = HashMap::new();
            for h in batch.hours {
                let w = h.identity;
                if h.bytes <= 0 {
                    continue;
                }
                let payer = match payers.get(&w) {
                    Some(p) => *p,
                    None => {
                        let p = self.egress_payer(&w).await?;
                        payers.insert(w, p);
                        p
                    }
                };
                let Some(payer) = payer else {
                    continue;
                };
                let counter = Counter {
                    hour: hour_of(h.hour).min(hour_of(now)),
                    app: w.app,
                    meter: Meter::EgressBytes,
                    payer,
                };
                let space = spaces.entry(w.tenant).or_insert_with(|| Batch {
                    id: batch.id,
                    tenant: w.tenant,
                    made_at: batch.made_at,
                    counters: BTreeMap::new(),
                    events: Vec::new(),
                });
                let v = space.counters.entry(counter).or_insert(0);
                *v = v.saturating_add(h.bytes);
            }
            for b in spaces.values() {
                if b.is_expired(now) {
                    tracing::error!(target: "ruum::usage", tenant = %b.tenant,
                        "a batch of egress counts is days old; it is given up and not counted");
                } else {
                    self.parts.store.apply(b).await?;
                }
            }
            stored = Some(batch.id);
        }
        Ok(())
    }

    /// Who pays for the egress of `w`, from the core's own records: the deployment is one of the
    /// tenant, the app and the environment that the proxy names (a live one may be replaced
    /// already). `None`: nobody; the use is logged and not counted.
    ///
    /// The start before a release runs as a live deployment whose row the release writes only
    /// after it. Its bytes count when the row is there at the flush, and are left out (an
    /// undercount) when the flush comes in between or the release fails: without a record, a
    /// recent ID proves nothing.
    async fn egress_payer(&self, w: &WorkloadIdentity) -> Result<Option<Payer>> {
        let store = self.apps.store();
        let live = w.environment == runtime::Environment::Live;
        let charged = match store.get_deployment(w.tenant, w.app, w.deployment).await? {
            Some(d) if live != (d.environment == Environment::Live) => None,
            Some(_) if live => Some(Charged::App),
            Some(d) => Charged::deployer(d.created_by).ok(),
            None => None,
        };
        let payer = charged.and_then(|c| Payer::of(c).ok());
        if payer.is_none() {
            tracing::warn!(target: "ruum::usage", tenant = %w.tenant, app = %w.app,
                deployment = %w.deployment,
                "the egress proxy names a deployment that the core cannot charge; not counted");
        }
        Ok(payer)
    }

    /// Records what the runtime and the builder reported, with who pays. What cannot be charged
    /// now (the database does not answer) waits for the next pass.
    async fn charge_workloads(&self, now: OffsetDateTime) {
        let waiting = self.parts.meter.take();
        let mut payers: HashMap<WorkloadIdentity, Option<Charged>> = HashMap::new();
        let mut spaces: HashMap<TenantId, Vec<(RunKey, RunUse)>> = HashMap::new();
        for (run, so_far) in waiting.runs {
            let w = run.identity;
            if now - so_far.until >= RUN_LIFE {
                tracing::error!(target: "ruum::usage", tenant = %w.tenant, app = %w.app,
                    "the use of a run could not be stored for days; it is given up");
                continue;
            }
            let live = w.environment == runtime::Environment::Live;
            let charged = if live {
                Some(Charged::App)
            } else {
                match self.deployer(&w, &mut payers).await {
                    Ok(c) => c,
                    Err(_) => {
                        self.parts.meter.add_run(run, so_far);
                        continue;
                    }
                }
            };
            let Some(Ok(payer)) = charged.map(Payer::of) else {
                continue;
            };
            let run_use = RunUse {
                instance: run.instance,
                started: run.started,
                app: w.app,
                payer,
                live,
                so_far,
            };
            spaces.entry(w.tenant).or_default().push((run, run_use));
        }
        for (tenant, runs) in spaces {
            let uses: Vec<RunUse> = runs.iter().map(|(_, u)| *u).collect();
            if let Err(e) = self.parts.store.add_runs(tenant, &uses).await {
                tracing::warn!(target: "ruum::usage", %tenant, error = %e,
                    "could not store the runs of a space; the next flush tries again");
                for (run, u) in runs {
                    self.parts.meter.add_run(run, u.so_far);
                }
            }
        }
        for b in waiting.builds {
            let BuildRun {
                identity,
                seconds,
                at,
            } = b;
            match self.build_payer(&identity, &mut payers).await {
                Ok(Some(c)) => {
                    self.record(&identity, c, Meter::BuildSeconds, seconds, at)
                        .await
                }
                Ok(None) => {}
                Err(_) => self.parts.meter.add_build(b),
            }
        }
    }

    /// Who pays for a build. A build of a preview belongs to its deployer. A build of a live
    /// deployment is the platform's rebuild of a lost image (card APP-HEAL): nobody deployed
    /// it, and an automatic rollback made the release as the app, so the app pays. `None`:
    /// nobody (see [`Self::deployer`]).
    async fn build_payer(
        &self,
        w: &WorkloadIdentity,
        seen: &mut HashMap<WorkloadIdentity, Option<Charged>>,
    ) -> Result<Option<Charged>> {
        if w.environment != runtime::Environment::Live {
            return self.deployer(w, seen).await;
        }
        let store = self.apps.store();
        let row = store.get_deployment(w.tenant, w.app, w.deployment).await?;
        let live = row.is_some_and(|d| d.environment == Environment::Live);
        if !live {
            tracing::warn!(target: "ruum::usage", tenant = %w.tenant, app = %w.app,
                deployment = %w.deployment, "the rebuild of no live deployment is not counted");
        }
        Ok(live.then_some(Charged::App))
    }

    /// The deployer of the workload's deployment. `None`: nobody can be charged (the deployment
    /// is gone, or no user or agent made it); the use is logged and not counted.
    async fn deployer(
        &self,
        w: &WorkloadIdentity,
        seen: &mut HashMap<WorkloadIdentity, Option<Charged>>,
    ) -> Result<Option<Charged>> {
        if let Some(c) = seen.get(w) {
            return Ok(*c);
        }
        let row = self
            .apps
            .store()
            .get_deployment(w.tenant, w.app, w.deployment)
            .await?;
        let charged = row.and_then(|d| Charged::deployer(d.created_by).ok());
        if charged.is_none() {
            tracing::warn!(target: "ruum::usage", tenant = %w.tenant, app = %w.app,
                deployment = %w.deployment, "the use of a deployment has no deployer to charge");
        }
        seen.insert(*w, charged);
        Ok(charged)
    }

    async fn record(
        &self,
        w: &WorkloadIdentity,
        charged: Charged,
        meter: Meter,
        quantity: i64,
        at: OffsetDateTime,
    ) {
        let event = UsageEvent {
            tenant: w.tenant,
            app: w.app,
            deployment: Some(w.deployment),
            charged,
            meter,
            quantity,
            at,
        };
        if let Err(e) = self.parts.sink.record(event).await {
            tracing::error!(target: "ruum::usage", tenant = %w.tenant, app = %w.app,
                meter = meter.as_str(), error = %e, "usage is not counted");
        }
    }

    /// Writes every meter of this process.
    pub async fn flush(&self) {
        let now = crate::now();
        self.charge_workloads(now).await;
        self.count_requests(now).await;
        if let Err(e) = self.count_egress(now).await {
            tracing::warn!(target: "ruum::usage", error = %e,
                "could not count the egress; the proxies keep it for the next flush");
        }
        self.parts.sink.flush().await;
    }

    /// The last flush of a process that stops, within [`STOP_LIMIT`].
    pub async fn stop(&self) {
        if tokio::time::timeout(STOP_LIMIT, self.flush())
            .await
            .is_err()
        {
            tracing::warn!(target: "ruum::usage",
                "the last flush took too long; the meters since the last pass are lost");
        }
    }

    /// The daily snapshot of the app storage of every space with apps (one process per space
    /// and day).
    async fn measure_storage(&self, now: OffsetDateTime) -> Result<()> {
        let day = now.to_offset(time::UtcOffset::UTC).date();
        if *self.storage_done.lock().unwrap_or_else(|e| e.into_inner()) == Some(day) {
            return Ok(());
        }
        let (mut after, mut whole) = (None, true);
        loop {
            let tenants = self.apps.deps().tenants.list_all(after, PAGE).await?;
            for t in &tenants {
                match self.measure_space(t.id, day, now).await {
                    Ok(done) => whole &= done,
                    Err(e) => {
                        whole = false;
                        tracing::warn!(target: "ruum::usage", tenant = %t.id, error = %e,
                            "could not measure the app storage of a space");
                    }
                }
            }
            after = tenants.last().map(|t| t.id);
            if tenants.len() < PAGE as usize {
                break;
            }
        }
        if whole {
            *self.storage_done.lock().unwrap_or_else(|e| e.into_inner()) = Some(day);
        }
        Ok(())
    }

    /// Whether the day of the space is done: measured, or nothing to measure. Not while another
    /// process holds the claim: it may never finish, and a later pass takes over (Kimi review 3
    /// of I-8, finding 1).
    async fn measure_space(
        &self,
        tenant: TenantId,
        day: Date,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let store = &self.parts.store;
        // A space whose apps are all gone gets a zero after its last snapshot, then no more.
        if self.apps.store().count_apps(tenant).await? == 0
            && store.storage_bytes(tenant).await?.unwrap_or(0) == 0
        {
            return Ok(true);
        }
        let claim = match store.claim_storage_day(tenant, day, now).await? {
            StorageClaim::Mine(claim) => claim,
            StorageClaim::Held => return Ok(false),
            StorageClaim::Done => return Ok(true),
        };
        let sites = self.apps.sites().stored_bytes(tenant).await?;
        let images = self.apps.image_bytes(tenant).await?;
        let total = i64::try_from(sites.saturating_add(images))
            .unwrap_or(i64::MAX)
            .saturating_add(self.archive_bytes(tenant).await?);
        // The caps of the storage must not wait for the meter of events.
        let events = match self.apps.deps().events.stored_by_app(tenant).await {
            Ok(events) => events,
            Err(e) => {
                tracing::error!(target: "ruum::usage", %tenant, error = %e,
                    "the stored events of a day are not counted");
                Vec::new()
            }
        };
        // `false`: another process took the claim over, and may still measure.
        if !store.put_storage_day(tenant, day, claim, total).await? {
            return Ok(false);
        }
        // Only the process that measured the day: the counters add up.
        for (app, quantity) in events {
            let event = UsageEvent {
                tenant,
                app,
                deployment: None,
                charged: Charged::App,
                meter: Meter::EventBytes,
                quantity,
                at: now,
            };
            if let Err(e) = self.parts.sink.record(event).await {
                tracing::error!(target: "ruum::usage", %tenant, %app, error = %e,
                    "the stored events are not counted");
            }
        }
        Ok(true)
    }

    /// The archives that the space keeps: of every live deployment (the rollback list) and of
    /// the previews that have not ended. The same archive counts once.
    async fn archive_bytes(&self, tenant: TenantId) -> Result<i64> {
        let (mut seen, mut total) = (HashSet::new(), 0i64);
        for app in self.app_ids(tenant).await? {
            let mut cursor = None;
            loop {
                let page = PageRequest {
                    cursor,
                    limit: Some(PAGE),
                };
                let page = self
                    .apps
                    .store()
                    .list_deployments(tenant, app, None, page)
                    .await?;
                for d in &page.items {
                    let kept = d.environment == Environment::Live
                        || d.state.is_moving()
                        || d.state == DeploymentState::Ready;
                    if kept && seen.insert(d.archive.content_hash) {
                        total = total.saturating_add(d.archive.size);
                    }
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
        }
        Ok(total)
    }

    /// One pass of a serving process: write the meters, check the caps, then the slower
    /// measuring. A step that fails does not stop the others. `false` when the check of the
    /// caps failed.
    pub async fn pass(&self, now: OffsetDateTime) -> bool {
        self.flush().await;
        let warn = |what: &str, e: Error| {
            tracing::warn!(target: "ruum::usage", error = %e, "{what} failed; the next pass tries again");
        };
        let checked = self.enforce(now).await;
        let ok = checked.is_ok();
        if let Err(e) = checked {
            warn("the check of the usage caps", e);
        }
        if let Err(e) = self.measure_storage(now).await {
            warn("the storage snapshot", e);
        }
        if let Err(e) = self.parts.store.prune(now).await {
            warn("the cleanup of the usage batches", e);
        }
        ok
    }

    /// Runs [`Self::flush`] every `every`: for every process that records meters, also the
    /// telemetry role, which does nothing else here (it may not have the stores that the
    /// storage snapshot measures).
    pub async fn run_flusher(self: Arc<Self>, every: Duration) {
        loop {
            tokio::time::sleep(every).await;
            self.flush().await;
        }
    }

    /// The first check of the caps. The server waits for it before it takes requests, so a
    /// replica that starts knows the stopped spaces. An error only when not even the stored
    /// suspensions can be read: the server then does not start.
    pub async fn first_check(&self) -> Result<()> {
        if let Err(e) = self.enforce(crate::now()).await {
            self.adopt_suspensions().await?;
            tracing::error!(target: "ruum::usage", error = %e,
                "the first check of the usage caps failed; the stored suspensions hold");
        }
        Ok(())
    }

    /// Runs [`Self::pass`] every `every` until the process ends (a serving process), sooner
    /// after a failed check of the caps.
    pub async fn run(self: Arc<Self>, every: Duration) {
        let mut wait = every;
        loop {
            tokio::time::sleep(wait).await;
            let ok = self.pass(crate::now()).await;
            wait = if ok { every } else { every.min(RETRY_CHECK) };
        }
    }

    /// The levels of the spaces over a cap (tests and operators).
    pub fn levels(&self) -> BTreeMap<TenantId, CapLevel> {
        self.levels
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(t, l)| (*t, *l))
            .collect()
    }
}
