//! The usage of a server process (card I-8): the periodic work ([`UsageService::pass`]), the
//! `Usage.apps` of `getLimits`, and what a hard cap stops.
//!
//! Every process that records meters flushes them ([`UsageService::run_flusher`]). Every serving
//! replica runs the same pass. The work is safe to repeat and to run at the same
//! time: a batch is added once, the request counters are set and never added, one process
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
use super::runtime::{BuildRun, EgressUsage, RuntimeMeter, WorkloadHour};
use super::store::{BATCH_MEMORY, UsageStore};
use super::{Charged, Meter, UsageEvent, UsageSink, month_of};
use crate::apps::AppService;
use crate::apps::sandboxes::is_sandbox;
use crate::apps::store::{DeploymentState, Environment};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::paging::PageRequest;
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
    egress: Option<Arc<dyn EgressUsage>>,
    /// The spaces over a cap, as the last pass found them.
    levels: RwLock<HashMap<TenantId, CapLevel>>,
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
            storage_done: Mutex::default(),
        }
    }

    /// Takes the caps of a plan from `caps` (default [`UsageCaps::of`]: none).
    pub fn with_caps(mut self, caps: impl Fn(Plan) -> UsageCaps + Send + Sync + 'static) -> Self {
        self.caps = Arc::new(caps);
        self
    }

    /// Meters the egress proxy's counters.
    pub fn with_egress(mut self, egress: Arc<dyn EgressUsage>) -> Self {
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
        let now = crate::now();
        let t = self
            .parts
            .store
            .totals(tenant, month_of(now), now + time::Duration::hours(1))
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

    /// Compares the month's use of every space with its caps, and stops or starts what changed
    /// (see the module docs).
    pub async fn enforce(&self, now: OffsetDateTime) -> Result<()> {
        let off = [Plan::Free, Plan::Personal, Plan::Team]
            .into_iter()
            .all(|p| (self.caps)(p) == UsageCaps::OFF);
        let mut levels = HashMap::new();
        if !off {
            let to = now + time::Duration::hours(1);
            for (tenant, used) in self.parts.store.all_totals(month_of(now), to).await? {
                let level = match self.apps.deps().tenants.find(tenant).await {
                    Ok(t) => (self.caps)(t.plan).level(&used),
                    Err(e) if crate::nodes::rules::is_not_found(&e) => continue,
                    // Unknown: what the last pass found holds.
                    Err(e) => {
                        tracing::warn!(target: "ruum::usage", %tenant, error = %e,
                            "could not read the plan of a space; its caps stay as they were");
                        self.level(tenant)
                    }
                };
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
        for (tenant, app) in self.parts.store.suspensions().await? {
            if levels.get(&tenant) == Some(&CapLevel::Suspended) {
                continue;
            }
            if let Err(e) = self.resume(tenant, app).await {
                tracing::warn!(target: "ruum::usage", %tenant, %app, error = %e,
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
        let Some(typed) = self.apps.deps().typed.get(tenant, app).await? else {
            return Ok(());
        };
        let serves = !matches!(
            typed.state,
            ProviderState::Suspended | ProviderState::Failed | ProviderState::Deleted
        );
        if serves {
            // The record first: a process that dies here leaves an app that a later pass
            // starts again.
            self.parts.store.add_suspension(tenant, app).await?;
            self.report(tenant, &typed, ProviderState::Suspended, Some(OVER_LIMIT))
                .await?;
            tracing::info!(target: "ruum::usage", %tenant, %app,
                "an app is suspended: its space is over its usage cap");
        }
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

    /// Lets an app that a cap suspended serve again. Any other state stays (for example an app
    /// that went into the trash since).
    async fn resume(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        if let Some(typed) = self.apps.deps().typed.get(tenant, app).await?
            && typed.state == ProviderState::Suspended
            && typed.reason.as_deref() == Some(OVER_LIMIT)
        {
            self.report(tenant, &typed, ProviderState::Ready, None)
                .await?;
            tracing::info!(target: "ruum::usage", %tenant, %app,
                "a suspended app serves again: its space is below its usage cap");
        }
        self.parts.store.remove_suspension(tenant, app).await
    }

    /// Reports a state one generation after the one that was read: a report that came since
    /// (the trash, a restore, another replica) wins.
    async fn report(
        &self,
        tenant: TenantId,
        read: &crate::providers::store::TypedNodeRow,
        state: ProviderState,
        reason: Option<&str>,
    ) -> Result<()> {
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
        self.apps
            .deps()
            .typed
            .report(tenant, &status)
            .await
            .map(|_| ())
    }

    // ---------------------------------------------------------------------------- the meters

    /// Records what the runtime, the builder and the egress proxy reported, with who pays.
    /// What cannot be charged now (the database does not answer) waits for the next pass.
    async fn charge_workloads(&self) {
        if let Some(egress) = &self.egress {
            match egress.take().await {
                Ok(hours) => {
                    for h in hours {
                        let egress_bytes = h.bytes;
                        self.parts.meter.add(
                            h.identity,
                            super::hour_of(h.hour),
                            WorkloadHour {
                                egress_bytes,
                                ..WorkloadHour::default()
                            },
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "ruum::usage", error = %e, "could not read the egress counters")
                }
            }
        }
        let waiting = self.parts.meter.take();
        let mut payers: HashMap<WorkloadIdentity, Option<Charged>> = HashMap::new();
        for ((identity, hour), h) in waiting.hours {
            let live = identity.environment == runtime::Environment::Live;
            let charged = if live {
                Some(Charged::App)
            } else {
                match self.deployer(&identity, &mut payers).await {
                    Ok(c) => c,
                    Err(_) => {
                        self.parts.meter.add(identity, hour, h);
                        continue;
                    }
                }
            };
            let Some(charged) = charged else { continue };
            let mut meters = vec![(Meter::EgressBytes, h.egress_bytes)];
            if live {
                meters.push((Meter::InstanceSeconds, h.instance_seconds));
                meters.push((Meter::MemoryMbSeconds, h.memory_mb_seconds));
            } else {
                meters.push((Meter::PreviewInstanceSeconds, h.instance_seconds));
            }
            for (meter, quantity) in meters {
                if quantity > 0 {
                    self.record(&identity, charged, meter, quantity, hour).await;
                }
            }
        }
        for b in waiting.builds {
            let BuildRun {
                identity,
                seconds,
                at,
            } = b;
            match self.deployer(&identity, &mut payers).await {
                Ok(Some(c)) => {
                    self.record(&identity, c, Meter::BuildSeconds, seconds, at)
                        .await
                }
                Ok(None) => {}
                Err(_) => self.parts.meter.add_build(b),
            }
        }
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
        self.charge_workloads().await;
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
                if let Err(e) = self.measure_space(t.id, day, now).await {
                    whole = false;
                    tracing::warn!(target: "ruum::usage", tenant = %t.id, error = %e,
                        "could not measure the app storage of a space");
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

    async fn measure_space(&self, tenant: TenantId, day: Date, now: OffsetDateTime) -> Result<()> {
        let store = &self.parts.store;
        // A space whose apps are all gone gets a zero after its last snapshot, then no more.
        if self.apps.store().count_apps(tenant).await? == 0
            && store.storage_bytes(tenant).await?.unwrap_or(0) == 0
        {
            return Ok(());
        }
        if !store.claim_storage_day(tenant, day, now).await? {
            return Ok(());
        }
        let sites = self.apps.sites().stored_bytes(tenant).await?;
        let images = self.apps.image_bytes(tenant).await?;
        let total = i64::try_from(sites.saturating_add(images))
            .unwrap_or(i64::MAX)
            .saturating_add(self.archive_bytes(tenant).await?);
        store.put_storage_day(tenant, day, total, now).await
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

    /// One pass of a serving process: write the meters, roll up the gateway's request counts, check the caps, then
    /// the slower measuring. A step that fails does not stop the others.
    pub async fn pass(&self, now: OffsetDateTime) {
        self.flush().await;
        let warn = |what: &str, e: Error| {
            tracing::warn!(target: "ruum::usage", error = %e, "{what} failed; the next pass tries again");
        };
        if let Err(e) = self.parts.store.roll_up_requests(now).await {
            warn("the roll-up of the request counts", e);
        }
        if let Err(e) = self.enforce(now).await {
            warn("the check of the usage caps", e);
        }
        if let Err(e) = self.measure_storage(now).await {
            warn("the storage snapshot", e);
        }
        if let Err(e) = self.parts.store.prune_batches(now - BATCH_MEMORY).await {
            warn("the cleanup of the usage batches", e);
        }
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

    /// Runs [`Self::pass`] every `every` until the process ends (a serving process). The caps
    /// are checked at once, so a restarted replica knows the stopped spaces.
    pub async fn run(self: Arc<Self>, every: Duration) {
        if let Err(e) = self.enforce(crate::now()).await {
            tracing::warn!(target: "ruum::usage", error = %e, "the first check of the usage caps failed");
        }
        loop {
            tokio::time::sleep(every).await;
            self.pass(crate::now()).await;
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
