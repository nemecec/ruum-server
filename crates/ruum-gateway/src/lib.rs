//! The app gateway (card G-1a; `contracts/apps/gateway.openapi.yaml`; decision 0006-1;
//! `docs/STEP3.md` "How an app runs" rules 3 and 4, "Host names and slugs", "System lookups",
//! "Processes").
//!
//! Every request to an app origin goes through [`handle`]:
//!
//! 1. The host ([`host::parse`]: labels only) and the narrow system lookup ([`host::HostCache`]):
//!    unknown host, reserved or malformed label: the gateway's `404` page. A live host that
//!    serves no app may be a former address with a "moved" page (card ADDR-1,
//!    [`pages::moved`]): the gateway answers it itself, without any sandbox.
//! 2. What the deployment is ([`core_api::CoreCache::deployment`]): the environment, `access`,
//!    the tenant's public approval, whether it serves.
//!    A path that an app would read as another one ([`paths`]) and the script of a service worker
//!    for the whole origin are refused.
//! 3. Paths under `/.ruum/` belong to the gateway ([`session::gateway_path`]): the sign-in on
//!    the app origin, logout; the rest answers `404` and never reaches the app.
//! 4. The access check ([`check::check`]): `use` on live hosts, `open_preview` on previews, agent
//!    tokens on previews only, public apps while approved.
//! 5. The answer: a static file of the deployment ([`static_files`]), or for a sandbox
//!    deployment (card G-1b) the proxy to its instance: the core says where it runs and wakes
//!    it while the gateway holds the request ([`sandbox`]), and [`proxy::send`] streams the
//!    request and the answer, cleaned both ways, with a fresh `Ruum-User` token ([`token`]);
//!    WebSockets pass the same check and are checked again while open. The fixed test upstream
//!    of the cleaning cases goes through the same [`proxy::send`]. When the instance does not
//!    run, the gateway answers with its own status pages ([`pages`]): starting (`503` with
//!    `Retry-After`), not running or crashed (`502`), timeout (`504`).
//!
//! The gateway holds **no tenant keys and no general system access**: the host lookups (its
//! database role may only execute `ruum_app_host_lookup`, `ruum_app_moved_lookup` and
//! `ruum_partner_key_lookup`), the core's small internal API
//! ([`core_api`]; the core runs the SpiceDB checks and holds the pseudonym keys of the pairwise
//! subjects) and the user-token signing key. It holds no object store key: static files come
//! through links that the core signs for one object and one minute ([`static_files`], decision
//! 0008-4).
//!
//! The module tree of `docs/STEP3.md` "Shared files": `host`, `session`, `check`, `token`,
//! `static_files`, `proxy`, `sandbox` (G-1b), `connections` and `own_bodies` (GW-2), `paths` and `uploads` (GATEWAY-3), `telemetry` (G-2), `reports` (G-4: the report
//! handoff on app origins and the report origin on the platform's host), `domains` (W-5).

pub mod activity;
mod cache;
pub mod check;
pub mod connections;
pub mod core_api;
pub mod domains;
pub mod host;
pub mod invalidations;
pub mod lookup_limits;
pub mod metrics;
pub mod own_bodies;
pub mod pages;
pub mod partner;
pub mod paths;
pub mod proxy;
mod recheck;
pub mod reports;
pub mod sandbox;
pub mod session;
mod shares;
pub mod static_files;
pub mod telemetry;
pub mod token;
mod turns;
mod uploads;
pub mod visit_store;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use host::{AppHost, HostCache, Resolved};
use proxy::{Frame, Outgoing, Sent};
use ruum_core::identity::app_sign_in::wire::{
    DeploymentInfo, DeploymentQuery, LiveDeploymentQuery, UpstreamQuery,
};
use ruum_core::identity::app_sign_in::{AppBinding, AppEnv};
use sandbox::{HoldConfig, Route, SandboxHold, Sandboxes};
use std::sync::Arc;
use token::{TokenSubject, UserTokenSigner};

/// The settings of a gateway.
#[derive(Clone, Debug)]
pub struct Config {
    /// The registered domain of app origins (`RUUM_APPS_DOMAIN`; `ruumapps.localhost` on the
    /// laptop).
    pub apps_domain: String,
    /// The origin of the platform, where `/v1/auth/login` is (`RUUM_GATEWAY_PLATFORM_URL`).
    pub platform_url: String,
    /// The Ruum UI origin: the only `frame-ancestors` of previews (`RUUM_GATEWAY_UI_ORIGIN`).
    pub ui_origin: String,
}

/// What a request's host resolved to.
#[derive(Clone, Debug)]
pub struct Site {
    pub host: AppHost,
    /// The host name (lower case, no port).
    pub name: String,
    pub resolved: Resolved,
    pub info: DeploymentInfo,
    pub binding: AppBinding,
    ui_origin: String,
    /// True when resolved via a verified custom domain (card W-5; live deployments only).
    pub custom_domain: bool,
}

impl Site {
    /// The `frame-ancestors` rule of the site's environment.
    pub fn frame(&self) -> Frame {
        match self.info.environment {
            AppEnv::Live => Frame::Live,
            AppEnv::Preview => Frame::Preview,
        }
    }

    /// How the gateway's pages of this site look.
    pub fn look(&self) -> pages::Look<'_> {
        (self.frame(), &self.ui_origin)
    }

    /// The audience of the site's user tokens.
    pub fn audience(&self) -> String {
        match self.info.environment {
            AppEnv::Live => token::live_aud(self.resolved.app_id),
            AppEnv::Preview => {
                token::preview_aud(self.resolved.app_id, self.resolved.deployment_id)
            }
        }
    }
}

/// A running gateway: its settings and its parts.
pub struct Gateway {
    pub config: Config,
    pub hosts: HostCache,
    /// Verified custom domains (`ruum_app_domain_lookup`, card W-5).
    pub domains: domains::CustomDomainCache,
    custom_domains_enabled: bool,
    pub core: core_api::CoreCache,
    pub tokens: UserTokenSigner,
    /// Static files: the core's links, then the objects (decision 0008-4).
    pub sites: Arc<dyn static_files::SiteFiles>,
    pub upstreams: proxy::TestUpstreams,
    pub visits: session::Visits,
    /// The visit map shared by every replica (card REPORT-5, backlog T-325): off without a store.
    pub shared_visits: visit_store::SharedVisits,
    /// Narrow partner API key hash lookup with short TTL cache (card B-3a).
    pub partner_keys: partner::PartnerKeyCache,
    /// Per-key 1-minute rate limiter for partner API keys (card B-3a).
    pub partner_rates: partner::PartnerRateLimiter,
    /// How many values that are not valid one source may have looked up (card GATEWAY-LOAD).
    pub lookup_limits: lookup_limits::LookupLimits,
    /// The core's answers where sandboxes run, and the hold of cold starts (card G-1b).
    pub sandboxes: SandboxHold,
    /// The settings of the proxy to an upstream.
    pub proxy: proxy::ProxyConfig,
    /// The limits of the listener's connections (card GW-2).
    pub connections: connections::ConnectionConfig,
    /// The bodies of requests that the gateway answers itself (card GW-2).
    pub own_bodies: own_bodies::OwnBodies,
    /// The browser script and frontend telemetry (card G-2).
    pub telemetry: telemetry::TelemetryState,
    /// The report handoff and the report origin (card G-4).
    pub reports: reports::ReportState,
    /// Per-deployment server-side HTTP counters flushed to the core (card W-3c).
    pub metrics: metrics::DeploymentMetrics,
    /// How the feed of changes does (card GW-FEED).
    pub feed_metrics: invalidations::FeedMetrics,
    /// The deployments whose open connections move data (card LR-2).
    pub activity: Arc<activity::Activity>,
    /// The end of this process ([`serve`]).
    pub stop: ruum_core::process::Stop,
    pub stop_times: StopTimes,
    upstream_http: connections::Client,
    /// Non-pooling client for the single fresh-connection retry of a safe, idempotent bodyless
    /// request after a kept connection closes before the app answers (backlog T-101).
    upstream_http_fresh: connections::Client,
}

/// How long a gateway that stops takes. Both together are the grace time that the pod needs after
/// its pause before the stop (the chart; `deploy/staging/tests/run.sh` checks it).
#[derive(Clone, Copy, Debug)]
pub struct StopTimes {
    /// Until the open answers end. A download or a stream that takes longer is cut.
    pub drain: std::time::Duration,
    /// The WebSockets close with `1012` (service restart) within this time, each at a random
    /// moment, so their clients do not all come back at once.
    pub ws_spread: std::time::Duration,
    /// Until the last counts and visits are written.
    pub last_writes: std::time::Duration,
}

impl Default for StopTimes {
    fn default() -> Self {
        Self {
            drain: std::time::Duration::from_secs(20),
            ws_spread: std::time::Duration::from_secs(10),
            last_writes: std::time::Duration::from_secs(5),
        }
    }
}

impl Gateway {
    /// The gateway stops at `stop` within `times` ([`serve`]).
    pub fn with_stop(mut self, stop: ruum_core::process::Stop, times: StopTimes) -> Self {
        self.stop = stop;
        self.stop_times = times;
        self
    }

    /// What this process alone knows goes to the core and the visit store now: the request counts,
    /// the activity of open connections, and the visits.
    async fn last_writes(&self) {
        let all = async {
            tokio::join!(
                self.flush_metrics(),
                self.report_activity(),
                self.shared_visits.flush(&self.visits),
            )
        };
        let Ok((counts, activity, visits)) =
            tokio::time::timeout(self.stop_times.last_writes, all).await
        else {
            tracing::warn!(target: "ruum::gateway", "the last counts and visits took too long; what is not written is lost");
            return;
        };
        for e in [counts.err(), activity.err()].into_iter().flatten() {
            tracing::warn!(target: "ruum::gateway", error = %e, "the last counts of this gateway did not reach the core");
        }
        if let Err(e) = visits {
            tracing::warn!(target: "ruum::gateway", error = %e, "the last visits are not written");
        }
    }

    pub fn new(
        config: Config,
        hosts: Arc<dyn host::HostLookup>,
        core: Arc<dyn core_api::CoreApi>,
        tokens: UserTokenSigner,
        sites: Arc<dyn static_files::SiteFiles>,
    ) -> Self {
        let proxy = proxy::ProxyConfig::default();
        Self {
            config,
            hosts: HostCache::new(hosts),
            domains: domains::CustomDomainCache::new(Arc::new(domains::NoCustomDomains)),
            custom_domains_enabled: false,
            core: core_api::CoreCache::new(core),
            tokens,
            sites,
            upstreams: proxy::TestUpstreams::default(),
            visits: session::Visits::default(),
            shared_visits: visit_store::SharedVisits::off(),
            partner_keys: partner::PartnerKeyCache::new(Arc::new(partner::NoPartnerKeys)),
            partner_rates: partner::PartnerRateLimiter::default(),
            lookup_limits: lookup_limits::LookupLimits::default(),
            sandboxes: SandboxHold::new(Arc::new(sandbox::NoSandboxes), HoldConfig::default()),
            telemetry: telemetry::TelemetryState::disabled(),
            reports: reports::ReportState::disabled(),
            metrics: metrics::DeploymentMetrics::new(),
            feed_metrics: invalidations::FeedMetrics::default(),
            activity: Arc::default(),
            stop: ruum_core::process::Stop::never(),
            stop_times: StopTimes::default(),
            upstream_http: proxy::client(&proxy),
            upstream_http_fresh: proxy::fresh_client(&proxy),
            proxy,
            connections: connections::ConnectionConfig::default(),
            own_bodies: own_bodies::OwnBodies::default(),
        }
    }

    /// Wires the narrow partner API key lookup (card B-3a: `PgPartnerKeyLookup` in production,
    /// `MemoryPartnerKeyLookup` in tests). Without it every partner key is refused (`401`).
    pub fn with_partner_keys(mut self, lookup: Arc<dyn partner::PartnerKeyLookup>) -> Self {
        self.partner_keys = partner::PartnerKeyCache::new(lookup);
        self
    }

    /// Forgets the answers that `changes` make wrong, and no others (card GW-FEED).
    pub fn drop_changed(&self, changes: invalidations::Changes) {
        let changes = Arc::new(changes);
        self.hosts.drop_changed(&changes);
        self.domains.drop_changed(&changes);
        self.partner_keys.drop_changed(&changes);
        self.core.drop_changed(&changes);
    }

    /// Forgets every answer.
    pub fn drop_all(&self) {
        self.hosts.invalidate_all();
        self.domains.invalidate_all();
        self.partner_keys.invalidate_all();
        self.core.invalidate_all();
    }

    /// Forgets what a journal event makes wrong. In production the core says it
    /// ([`invalidations`]), by the same rules (backlog T-209).
    pub fn on_journal_event(
        &self,
        tenant: ruum_core::TenantId,
        app: ruum_core::NodeId,
        event: ruum_core::journal::EventType,
        data: &serde_json::Value,
    ) {
        use ruum_core::gateway_invalidations::from_journal_entry;
        if let Some(change) = from_journal_entry(tenant, Some(app), event, data) {
            self.drop_changed(invalidations::Changes::of(&[change.item(None)]));
        }
    }

    /// Resolves `active` custom domains through `lookup` (card W-5). Without it every custom
    /// domain answers `404`.
    pub fn with_custom_domains(mut self, lookup: Arc<dyn domains::CustomDomainLookup>) -> Self {
        self.domains = domains::CustomDomainCache::new(lookup);
        self.custom_domains_enabled = true;
        self
    }

    /// Asks `sandboxes` where sandbox deployments run, with the hold limits of `hold`. Without
    /// it every sandbox deployment answers the `502` page.
    pub fn with_sandboxes(mut self, sandboxes: Arc<dyn Sandboxes>, hold: HoldConfig) -> Self {
        self.sandboxes = SandboxHold::new(sandboxes, hold);
        self
    }

    /// The settings of the proxy (timeouts, the body limit, WebSockets).
    pub fn with_proxy(mut self, proxy: proxy::ProxyConfig) -> Self {
        self.upstream_http = proxy::client(&proxy);
        self.upstream_http_fresh = proxy::fresh_client(&proxy);
        self.proxy = proxy;
        self
    }

    /// Tests: another time between two reports of activity (card LR-2).
    pub fn with_activity_every(mut self, every: std::time::Duration) -> Self {
        self.activity = Arc::new(activity::Activity::new(every));
        self
    }

    /// The limits of the listener's connections (card GW-2).
    pub fn with_connections(mut self, connections: connections::ConnectionConfig) -> Self {
        self.connections = connections;
        self
    }

    /// The limits of the bodies that the gateway reads for itself (card GW-2).
    pub fn with_own_bodies(mut self, config: own_bodies::OwnBodyConfig) -> Self {
        self.own_bodies = own_bodies::OwnBodies::new(config);
        self
    }

    /// The limits of the lookups of one source (card GATEWAY-LOAD).
    pub fn with_lookup_limits(mut self, config: lookup_limits::LookupLimitsConfig) -> Self {
        self.lookup_limits = lookup_limits::LookupLimits::new(config);
        self
    }

    /// Wires browser telemetry ingestion and the report widget switch (card G-2).
    pub fn with_telemetry(
        mut self,
        sink: Arc<dyn telemetry::TelemetrySink>,
        config: telemetry::TelemetryConfig,
    ) -> Self {
        self.telemetry = telemetry::TelemetryState::new(sink, config);
        self
    }

    /// Sends the counts the core has not taken yet to the core's internal `/metrics` endpoint
    /// (card W-3c) and returns how many samples it took. The counts are cumulative per slot,
    /// so what a failed send leaves is simply sent again next time (never counted twice). The
    /// reports are cut by sample count and by size ([`metrics::report_batches`]). A report the
    /// core finds too large (`413`, a core with a smaller limit) is sent again in two halves,
    /// so only a single sample the core never takes is dropped (Kimi round 7, finding 1). A
    /// report the core refuses for good (`400`, `404` of an older core) is dropped, so counts
    /// never pile up.
    pub async fn flush_metrics(&self) -> core_api::CoreResult<usize> {
        let pending = self.metrics.pending();
        let mut queue: std::collections::VecDeque<std::ops::Range<usize>> = {
            let samples: Vec<_> = pending.iter().map(|p| p.sample.clone()).collect();
            metrics::report_batches(&samples).into()
        };
        let mut sent = 0usize;
        let mut result = Ok(());
        while let Some(range) = queue.pop_front() {
            let chunk = &pending[range.clone()];
            let report = ruum_core::identity::app_sign_in::wire::GatewayMetricsReport {
                gateway_id: self.metrics.gateway_id(),
                samples: chunk.iter().map(|p| p.sample.clone()).collect(),
            };
            match self.core.inner().report_metrics(&report).await {
                Ok(core_api::MetricsAnswer::Stored) => {
                    self.metrics.acknowledge(chunk);
                    sent += chunk.len();
                }
                Ok(core_api::MetricsAnswer::TooLarge) if chunk.len() > 1 => {
                    let mid = range.start + chunk.len() / 2;
                    queue.push_front(mid..range.end);
                    queue.push_front(range.start..mid);
                }
                Ok(
                    answer @ (core_api::MetricsAnswer::Refused | core_api::MetricsAnswer::TooLarge),
                ) => {
                    tracing::warn!(
                        target: "ruum::gateway",
                        samples = chunk.len(),
                        answer = ?answer,
                        "the core refused deployment counts; they are dropped"
                    );
                    self.metrics.acknowledge(chunk);
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        self.metrics.evict(ruum_core::now());
        result.map(|()| sent)
    }

    /// Tells the core which deployments moved data on open connections since the last report
    /// (card LR-2, [`activity`]) and returns how many it took. What the core does not take waits
    /// for the next report, until it is too old.
    pub async fn report_activity(&self) -> core_api::CoreResult<usize> {
        use ruum_core::identity::app_sign_in::wire::{GatewayActivityReport, MAX_ACTIVITY_ITEMS};
        let waiting = self.activity.waiting();
        let mut taken = 0;
        for chunk in waiting.chunks(MAX_ACTIVITY_ITEMS) {
            let report = GatewayActivityReport {
                items: self.activity.items(chunk),
            };
            if self.core.inner().report_activity(&report).await? {
                self.activity.taken(chunk);
                taken += chunk.len();
            } else {
                tracing::warn!(target: "ruum::gateway", items = chunk.len(), "the core could not look at every open connection; they are reported again");
            }
        }
        Ok(taken)
    }
}

/// Reports the activity of open connections every [`activity::Activity::every`] (card LR-2).
pub fn spawn_activity_reporter(gw: Arc<Gateway>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(gw.activity.every());
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(e) = gw.report_activity().await {
                tracing::warn!(target: "ruum::gateway", error = %e, "could not report open connections to the core");
            }
        }
    })
}

/// Periodically flushes per-deployment server-side HTTP counts from `gw` to the core (card W-3c).
pub fn spawn_metrics_flusher(
    gw: Arc<Gateway>,
    every: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(e) = gw.flush_metrics().await {
                tracing::warn!(target: "ruum::gateway", error = %e, "could not flush deployment metrics to core");
            }
        }
    })
}

impl Gateway {
    /// Serves the report handoff on app origins and the report origin's paths on
    /// `config.platform_host` (card G-4). Without it both answer `404`.
    pub fn with_reports(
        mut self,
        config: reports::ReportConfig,
        core: Arc<dyn reports::ReportCore>,
    ) -> Self {
        self.reports = reports::ReportState::new(config, core);
        self
    }

    /// Tests: a shorter life of the report handoff codes (card G-4).
    pub fn with_report_code_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.reports = self.reports.with_code_ttl(ttl);
        self
    }

    /// Tests: a shorter life of the report sessions (card GW-SHARED).
    pub fn with_report_session_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.reports = self.reports.with_session_ttl(ttl);
        self
    }

    /// Where the report codes, sessions and limit windows live (card GW-SHARED, backlog T-235):
    /// a store that every gateway replica shares (`reports::PgReportStore` in production).
    /// Without it they live in this process (`reports::MemoryReportStore`). Call it after
    /// [`Gateway::with_reports`].
    pub fn with_report_store(mut self, store: Arc<dyn reports::ReportStore>) -> Self {
        self.reports = self.reports.with_store(store);
        self
    }

    /// Shares the visit map through `store` (card REPORT-5, backlog T-325: `PgVisitStore` in
    /// production, `MemoryVisitStore` in tests): new traces and locators wait in the outbox of
    /// [`session::Visits`] for `visit_store::spawn_visit_flusher`, and reports read the entries
    /// of every replica. Without it a report sees this replica's map only.
    pub fn with_visit_store(self, store: Arc<dyn visit_store::VisitStore>) -> Self {
        let shared = visit_store::SharedVisits::new(store, &self.tokens);
        self.with_shared_visits(shared)
    }

    /// As [`Gateway::with_visit_store`], with a handle made by the caller (other bounds in
    /// tests).
    pub fn with_shared_visits(mut self, shared: visit_store::SharedVisits) -> Self {
        if shared.is_on() {
            self.visits.share();
        }
        self.shared_visits = shared;
        self
    }
}

/// The router of a gateway: every request goes to [`handle`].
pub fn router(gw: Arc<Gateway>) -> Router {
    Router::new().fallback(handle).with_state(gw)
}

/// The look of an answer before the environment is known.
fn no_site(gw: &Gateway) -> pages::Look<'_> {
    (Frame::Live, &gw.config.ui_origin)
}

/// Asks for a lookup of a host name (card GATEWAY-LOAD). `Err` is the answer.
async fn enter_host<'a>(
    gw: &'a Gateway,
    raw_host: &str,
) -> Result<lookup_limits::Lookup<'a>, Box<Response>> {
    let name = host::normalize(raw_host).unwrap_or_default();
    gw.lookup_limits
        .enter(lookup_limits::Value::host(&name))
        .await
        .map_err(|retry_after| Box::new(pages::too_many_unknown(no_site(gw), retry_after)))
}

/// Resolves the host of a request (steps 1 and 2 of the crate docs). `Err` is the answer.
pub(crate) async fn site_of(
    gw: &Gateway,
    raw_host: &str,
    method: &Method,
) -> Result<Site, Box<Response>> {
    if let Some(app_host) = host::parse(raw_host, &gw.config.apps_domain) {
        let resolved = match gw.hosts.get_cached(&app_host) {
            Some(r) => r,
            None => {
                let lookup = enter_host(gw, raw_host).await?;
                let found = gw.hosts.lookup(&app_host).await;
                // For `None`, `no_app` asks for a former address and says whether the host is
                // unknown.
                lookup.answered(found.as_ref().ok().and_then(|r| r.map(|_| true)));
                match found {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(target: "ruum::gateway", error = %e, "the host lookup failed");
                        return Err(Box::new(pages::unavailable(no_site(gw))));
                    }
                }
            }
        };
        let Some(resolved) = resolved else {
            return Err(Box::new(no_app(gw, raw_host, &app_host, method).await));
        };
        let info = match gw
            .core
            .deployment(&DeploymentQuery {
                tenant_id: resolved.tenant_id,
                app_id: resolved.app_id,
                deployment_id: resolved.deployment_id,
            })
            .await
        {
            Ok(Some(i)) if i.serving => i,
            Ok(_) => return Err(Box::new(pages::not_found(no_site(gw)))),
            Err(e) => {
                tracing::warn!(target: "ruum::gateway", error = %e, "the deployment check failed");
                return Err(Box::new(pages::unavailable(no_site(gw))));
            }
        };
        // A preview host names a preview, a live host the live deployment.
        let preview = app_host.short_id.is_some();
        if preview != (info.environment == AppEnv::Preview) {
            return Err(Box::new(pages::not_found(no_site(gw))));
        }
        let binding = AppBinding::of(
            resolved.tenant_id,
            resolved.app_id,
            info.environment,
            resolved.deployment_id,
        );
        return Ok(Site {
            name: app_host.name(&gw.config.apps_domain.trim_matches('.').to_ascii_lowercase()),
            host: app_host,
            resolved,
            info,
            binding,
            ui_origin: gw.config.ui_origin.clone(),
            custom_domain: false,
        });
    }

    // Custom domain path (card W-5): never under apps_domain, live deployments only.
    if !gw.custom_domains_enabled {
        return Err(Box::new(pages::not_found(no_site(gw))));
    }
    let Some(normalized) = host::normalize(raw_host) else {
        return Err(Box::new(pages::not_found(no_site(gw))));
    };
    let apps_domain = gw.config.apps_domain.trim_matches('.').to_ascii_lowercase();
    if normalized == apps_domain
        || normalized.ends_with(&format!(".{apps_domain}"))
        || !ruum_core::apps::domains::is_valid_ascii_host(&normalized)
    {
        return Err(Box::new(pages::not_found(no_site(gw))));
    }
    let resolved_domain = match gw.domains.get_cached(&normalized) {
        Some(d) => d,
        None => {
            let lookup = enter_host(gw, &normalized).await?;
            let found = gw.domains.lookup(&normalized).await;
            // For `None`, `activate_or_not_found` says whether the domain is unknown.
            lookup.answered(found.as_ref().ok().and_then(|d| d.map(|_| true)));
            match found {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(target: "ruum::gateway", error = %e, "the custom domain lookup failed");
                    return Err(Box::new(pages::unavailable(no_site(gw))));
                }
            }
        }
    };
    let resolved_domain = match resolved_domain {
        Some(d) => d,
        None => activate_or_not_found(gw, &normalized).await?,
    };
    let live = match gw
        .core
        .live_deployment(&LiveDeploymentQuery {
            tenant_id: resolved_domain.tenant_id,
            app_id: resolved_domain.app_id,
        })
        .await
    {
        Ok(Some(live)) if live.info.serving && live.info.environment == AppEnv::Live => live,
        Ok(_) => return Err(Box::new(pages::not_found(no_site(gw)))),
        Err(e) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the live deployment check failed");
            return Err(Box::new(pages::unavailable(no_site(gw))));
        }
    };
    let resolved = Resolved {
        tenant_id: resolved_domain.tenant_id,
        app_id: resolved_domain.app_id,
        deployment_id: live.deployment_id,
    };
    let binding = AppBinding::live(resolved.tenant_id, resolved.app_id);
    Ok(Site {
        host: AppHost {
            tenant_slug: live.tenant_slug,
            app_slug: String::new(),
            short_id: None,
        },
        name: normalized,
        resolved,
        info: live.info,
        binding,
        ui_origin: gw.config.ui_origin.clone(),
        custom_domain: true,
    })
}

/// First HTTPS request after Caddy issued a certificate for a `pending_certificate` host: ask
/// the core to move it to `active`, then re-read through the narrow lookup.
async fn activate_or_not_found(
    gw: &Gateway,
    normalized: &str,
) -> Result<domains::ResolvedDomain, Box<Response>> {
    if gw.core.is_activate_miss_cached(normalized) {
        return Err(Box::new(pages::not_found(no_site(gw))));
    }
    let lookup = enter_host(gw, normalized).await?;
    let activated = gw.core.activate_domain(normalized).await;
    lookup.answered(activated.as_ref().ok().map(Option::is_some));
    match activated {
        Ok(Some(_)) => {
            gw.domains.invalidate_host(normalized);
            match gw.domains.lookup(normalized).await {
                Ok(Some(d)) => Ok(d),
                Ok(None) => Err(Box::new(pages::not_found(no_site(gw)))),
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::gateway",
                        error = %e,
                        "the custom domain lookup failed after activation"
                    );
                    Err(Box::new(pages::unavailable(no_site(gw))))
                }
            }
        }
        Ok(None) => Err(Box::new(pages::not_found(no_site(gw)))),
        Err(e) => {
            tracing::warn!(
                target: "ruum::gateway",
                error = %e,
                "the custom domain activation failed"
            );
            Err(Box::new(pages::unavailable(no_site(gw))))
        }
    }
}

/// The answer for a host that serves no app: the "moved" page when the tenant shows one at
/// this former address (card ADDR-1; no sandbox starts, nothing is forwarded), else `404`.
async fn no_app(gw: &Gateway, raw_host: &str, app_host: &AppHost, method: &Method) -> Response {
    let moved = match gw.hosts.get_cached_moved(app_host) {
        Some(m) => Ok(m),
        None => {
            let lookup = match enter_host(gw, raw_host).await {
                Ok(lookup) => lookup,
                Err(r) => return *r,
            };
            let moved = gw.hosts.moved(app_host).await;
            lookup.answered(moved.as_ref().ok().map(Option::is_some));
            moved
        }
    };
    match moved {
        Ok(Some(to_slug)) => {
            let domain = gw.config.apps_domain.trim_matches('.').to_ascii_lowercase();
            let to = format!("https://{to_slug}.{}.{domain}/", app_host.tenant_slug);
            pages::moved(no_site(gw), &to, method)
        }
        Ok(None) => pages::not_found(no_site(gw)),
        Err(e) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the moved lookup failed");
            pages::not_found(no_site(gw))
        }
    }
}

/// Every request of an app origin (see the crate docs).
pub async fn handle(State(gw): State<Arc<Gateway>>, req: Request) -> Response {
    let source = gw
        .lookup_limits
        .source(reports::peer_of(&req), req.headers());
    lookup_limits::with_source(source, handle_request(gw, req)).await
}

async fn handle_request(gw: Arc<Gateway>, req: Request) -> Response {
    let arrived = tokio::time::Instant::now();
    // One host only: two `Host` headers, or an absolute-form target whose authority is not the
    // `Host`, get 400 (the gateway decides on the request it checked; RFC 9112 3.2).
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let host_header = hosts
        .next()
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if hosts.next().is_some() {
        return pages::bad_request(no_site(&gw));
    }
    let authority = req.uri().authority().map(|a| a.to_string());
    let raw_host = match (host_header, authority) {
        (Some(h), Some(a)) if host::normalize(&h) != host::normalize(&a) => {
            return pages::bad_request(no_site(&gw));
        }
        (Some(h), _) => h,
        (None, Some(a)) => a,
        (None, None) => String::new(),
    };
    // The report origin (card G-4): the platform's host, which Caddy routes here only for the
    // paths under `/.ruum-report/`.
    if let Some(platform) = gw.reports.platform_host()
        && host::normalize(&raw_host).as_deref() == Some(platform)
    {
        let kind = own_bodies::Kind::of_report_origin(req.uri().path());
        // Every answer to a report says where its client address came from (card REPORT-6).
        let client = (kind == own_bodies::Kind::Report)
            .then(|| reports::address::client(reports::peer_of(&req), req.headers()))
            .flatten();
        let Some((req, admitted)) = gw.own_bodies.admit(kind, None, arrived, req) else {
            own_bodies::log_refused(kind);
            let mut r = own_bodies::report_busy();
            reports::address::mark(&mut r, client);
            return r;
        };
        let resp = reports::platform(&gw, req).await;
        let mut cut = if admitted.late() {
            own_bodies::report_late()
        } else if admitted.large() {
            own_bodies::report_large()
        } else {
            return resp;
        };
        reports::address::mark(&mut cut, client);
        return cut;
    }
    let path = req.uri().path().to_string();
    let owner = paths::owner(&path);
    if owner == paths::Owner::Nobody {
        return pages::bad_request(no_site(&gw));
    }
    let site = match site_of(&gw, &raw_host, req.method()).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    // Browsers send this header with the script of a service worker, and no page can set it.
    if req.headers().contains_key("service-worker") && paths::worker_sees_gateway(&path) {
        return pages::worker_removal(site.look());
    }
    if path == reports::HANDOFF_PATH {
        let peer = reports::peer_of(&req);
        return reports::handoff(&gw, &site, req.method(), req.uri(), req.headers(), peer).await;
    }
    // The report origin's paths never reach an app (card G-4).
    if owner == paths::Owner::Report {
        return reports::app_origin_refusal(&site);
    }
    if path == telemetry::SCRIPT_PATH {
        return telemetry::serve_script(&gw, &site, req.method());
    }
    if path == telemetry::TELEMETRY_PATH || path == reports::OPEN_PATH {
        let kind = own_bodies::Kind::Telemetry;
        let app = (site.resolved.tenant_id, site.resolved.app_id.0);
        let Some((req, admitted)) = gw.own_bodies.admit(kind, Some(app), arrived, req) else {
            own_bodies::log_refused(kind);
            return pages::busy(site.look());
        };
        let resp = if path == reports::OPEN_PATH {
            reports::open(&gw, &site, req).await
        } else {
            telemetry::ingest(&gw, &site, req).await
        };
        return if admitted.late() {
            pages::body_late(site.look())
        } else {
            resp
        };
    }
    if path == session::CALLBACK_PATH && req.method() == Method::POST {
        let kind = own_bodies::Kind::SignIn;
        let app = (site.resolved.tenant_id, site.resolved.app_id.0);
        let Some((req, admitted)) = gw.own_bodies.admit(kind, Some(app), arrived, req) else {
            own_bodies::log_refused(kind);
            return pages::busy(site.look());
        };
        let resp = session::take_code(&gw, &site, req.into_body()).await;
        return if admitted.late() {
            pages::body_late(site.look())
        } else {
            resp
        };
    }
    if owner == paths::Owner::Gateway {
        return session::gateway_path(&gw, &site, req.method(), req.uri(), req.headers()).await;
    }
    let (visitor, strip_authorization) = match check::check(&gw, &site, req.headers()).await {
        check::Outcome::Pass {
            visitor,
            strip_authorization,
        } => (visitor, strip_authorization),
        check::Outcome::SignIn => {
            if req.method() == Method::GET || req.method() == Method::HEAD {
                let target = req
                    .uri()
                    .path_and_query()
                    .map(|p| p.as_str().to_string())
                    .unwrap_or_else(|| "/".into());
                let mut r = Response::new(Body::empty());
                *r.status_mut() = StatusCode::FOUND;
                if let Ok(v) = HeaderValue::from_str(&session::sign_in_location(&target)) {
                    r.headers_mut().insert(header::LOCATION, v);
                }
                r.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
                return r;
            }
            return pages::unauthorized(site.look());
        }
        check::Outcome::Unauthorized => return pages::unauthorized(site.look()),
        check::Outcome::Forbidden => return pages::forbidden(site.look()),
        check::Outcome::RateLimited { retry_after } => {
            return pages::rate_limited(site.look(), retry_after);
        }
        check::Outcome::TooManyUnknown { retry_after } => {
            return pages::too_many_unknown(site.look(), retry_after);
        }
        check::Outcome::Unavailable => return pages::unavailable(site.look()),
        check::Outcome::BadRequest => return pages::bad_request(site.look()),
    };
    let old_visit = session::remove_old_visit(req.headers());
    let from = proxy::Sender {
        visitor: &visitor,
        strip_authorization,
        allowed_at: arrived,
        key: proxy::visitor_key(
            &site,
            &visitor,
            reports::address::client(reports::peer_of(&req), req.headers()).map(|(ip, _)| ip),
        ),
    };
    let mut resp = match gw.upstreams.get(site.resolved.deployment_id) {
        Some(url) => forward_fixed(&gw, &site, &from, &url, req).await,
        None if site.info.sandbox => forward_sandbox(&gw, &site, &from, req).await,
        None => {
            // A static file on its way costs what a proxied answer does (card GW-2).
            let Some(slot) =
                gw.sandboxes
                    .open_request(site.resolved.tenant_id, site.resolved.app_id, from.key)
            else {
                proxy::log_busy(&site);
                return pages::busy(site.look());
            };
            let (mut parts, _) = req.into_parts();
            let cut = parts.extensions.remove::<Arc<connections::Cut>>();
            let resp = static_files::serve(&gw, &site, &parts.method, &path, &parts.headers).await;
            // A file that is sent at once asks nothing. One that can stay open keeps the rule of
            // the proxied answers: the right is checked again (card LR-3).
            let early = gw.proxy.ws_recheck.mul_f64(rand::random());
            let first = from.allowed_at + gw.proxy.answer_recheck_after.saturating_sub(early);
            let late = first <= tokio::time::Instant::now();
            let resp = if static_files::stays_open(&parts.method, &resp) || late {
                let mut watch = recheck::watch(
                    gw.clone(),
                    site.clone(),
                    parts.headers,
                    visitor.clone(),
                    from.allowed_at,
                    first,
                    cut,
                );
                let now = if late {
                    watch.changed().await
                } else {
                    watch.state()
                };
                match now {
                    recheck::State::Denied => pages::forbidden(site.look()),
                    recheck::State::Silent => pages::unavailable(site.look()),
                    _ => resp.map(|body| recheck::guarded(body, watch)),
                }
            } else {
                resp
            };
            gw.metrics.record_static(&site, &visitor, resp.status());
            resp.map(|body| proxy::holding(body, Arc::new(slot)))
        }
    };
    if let Some(v) = old_visit {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

/// The subject of the user token of a visitor.
pub(crate) fn subject_of(visitor: &check::Visitor) -> TokenSubject {
    match visitor {
        check::Visitor::Anonymous { roles } => TokenSubject {
            sub: session::anonymous_request(),
            actor: "anonymous",
            name: None,
            on_behalf_of: None,
            chain: None,
            roles: roles.clone(),
            api: None,
            scopes: None,
        },
        check::Visitor::User { info, .. } => TokenSubject {
            sub: info.sub.clone(),
            actor: "user",
            name: None,
            on_behalf_of: None,
            chain: None,
            roles: info.roles.clone(),
            api: None,
            scopes: None,
        },
        check::Visitor::Agent { sub, on_behalf_of } => TokenSubject {
            sub: sub.clone(),
            actor: "agent",
            name: None,
            on_behalf_of: Some(on_behalf_of.clone()),
            chain: None,
            roles: Vec::new(),
            api: None,
            scopes: None,
        },
        check::Visitor::Partner {
            key_id,
            name,
            api,
            scopes,
        } => TokenSubject {
            sub: format!("partner:{key_id}"),
            actor: "partner",
            name: Some(name.clone()),
            on_behalf_of: None,
            chain: None,
            roles: Vec::new(),
            api: Some(api.clone()),
            scopes: Some(scopes.clone()),
        },
        check::Visitor::App {
            caller_principal,
            api,
            scopes,
            on_behalf_of,
            chain,
            ..
        } => TokenSubject {
            sub: format!("app:{caller_principal}"),
            actor: "app",
            name: None,
            on_behalf_of: on_behalf_of.clone(),
            chain: (!chain.is_empty()).then(|| chain.clone()),
            roles: Vec::new(),
            api: Some(api.clone()),
            scopes: Some(scopes.clone()),
        },
    }
}

/// The fixed test upstream of the cleaning cases: the same [`proxy::send`] as a sandbox.
async fn forward_fixed(
    gw: &Arc<Gateway>,
    site: &Site,
    from: &proxy::Sender<'_>,
    upstream: &str,
    req: Request,
) -> Response {
    let out = match Outgoing::new(req, site, gw.proxy.max_body) {
        Ok(o) => o,
        Err(r) => return *r,
    };
    match proxy::send(gw, site, from, out, upstream).await {
        Sent::Answer(r) => r,
        Sent::NoConnection(_) => {
            gw.metrics.record_gateway_5xx(site, from.visitor);
            pages::not_running(site.look())
        }
    }
}

/// The query of a site's sandbox: only the values the gateway resolved from the host.
pub(crate) fn upstream_query(site: &Site) -> UpstreamQuery {
    UpstreamQuery {
        tenant_id: site.resolved.tenant_id,
        app_id: site.resolved.app_id,
        deployment_id: site.resolved.deployment_id,
        environment: site.info.environment,
    }
}

/// A request of a sandbox deployment: where the core says its instance runs, held while it
/// starts (see [`sandbox`]).
async fn forward_sandbox(
    gw: &Arc<Gateway>,
    site: &Site,
    from: &proxy::Sender<'_>,
    req: Request,
) -> Response {
    let q = upstream_query(site);
    let mut out = match Outgoing::new(req, site, gw.proxy.max_body) {
        Ok(o) => o,
        Err(r) => return *r,
    };
    // A second try only when the address took no connection: nothing was sent, or only a `GET`,
    // `HEAD` or `OPTIONS` without a body on a kept connection that closed with no byte of an answer
    // (backlog T-101, `proxy::send`), which may be sent once more. Both
    // tries share one hold (kimi-run12-g1b 2: the second one may wait for the app to listen).
    // Requests with a body check a cached address with one connect before consuming the body
    // (backlog P-92).
    let deadline = tokio::time::Instant::now() + gw.sandboxes.config.hold;
    let check_cached = out.body.is_some();
    let mut again = true;
    loop {
        let url = match gw
            .sandboxes
            .route_until_checked(&q, deadline, check_cached)
            .await
        {
            Route::Ready(u) => u,
            Route::Busy | Route::Starting => return pages::starting(site.look()),
            Route::NotRunning => {
                gw.metrics.record_gateway_5xx(site, from.visitor);
                return pages::not_running(site.look());
            }
            Route::Crashed => {
                gw.metrics.record_gateway_5xx(site, from.visitor);
                return pages::crashed(site.look());
            }
            // Not the app's doing (card PUBLISH-2, RELIABILITY-6): a drained node or a runtime
            // that does not answer never counts towards the rollback of a good release.
            Route::PlatformFault { crashed: true } => return pages::crashed(site.look()),
            Route::PlatformFault { crashed: false } => return pages::not_running(site.look()),
            Route::OverLimit => return pages::over_limit(site.look()),
            Route::Unavailable => return pages::unavailable(site.look()),
        };
        match proxy::send(gw, site, from, out, &url).await {
            Sent::Answer(r) => return r,
            Sent::NoConnection(back) => {
                gw.sandboxes.forget(&q);
                match back {
                    Some(o) if again => {
                        again = false;
                        out = o;
                    }
                    // The second try failed too, or the request has a body and is not sent
                    // twice. It counts: the upstream took no connection, so no byte of a body was
                    // sent, and the visitor did not cause it (the body rule covers slow or broken
                    // answers only). Not when the platform took the instance away (card
                    // PUBLISH-2).
                    _ => {
                        if !gw.sandboxes.taken_away(&q, &url, deadline).await {
                            gw.metrics.record_gateway_5xx(site, from.visitor);
                        }
                        return pages::not_running(site.look());
                    }
                }
            }
        }
    }
}

/// Whether a recheck found the visitor of the handshake (review-g1b 1): the same person with
/// the same app roles (in any order), the same agent acting for the same person, or anonymous
/// again. These are the values of the handshake's `Ruum-User` token ([`subject_of`]), which the
/// app keeps acting on while the WebSocket is open.
pub(crate) fn same_visitor(then: &check::Visitor, now: &check::Visitor) -> bool {
    use check::Visitor::{Agent, Anonymous, App, Partner, User};
    let sorted = |r: &[String]| {
        let mut v = r.to_vec();
        v.sort();
        v.dedup();
        v
    };
    match (then, now) {
        (Anonymous { roles: a }, Anonymous { roles: b }) => sorted(a) == sorted(b),
        (User { info: a, .. }, User { info: b, .. }) => {
            a.sub == b.sub && sorted(&a.roles) == sorted(&b.roles)
        }
        (
            Agent {
                sub: a,
                on_behalf_of: x,
            },
            Agent {
                sub: b,
                on_behalf_of: y,
            },
        ) => a == b && x == y,
        (
            Partner {
                key_id: ka,
                api: aa,
                scopes: sa,
                ..
            },
            Partner {
                key_id: kb,
                api: ab,
                scopes: sb,
                ..
            },
        ) => ka == kb && aa == ab && sorted(sa) == sorted(sb),
        (
            App {
                caller_principal: pa,
                api: aa,
                scopes: sa,
                on_behalf_of: oa,
                chain: ca,
                ..
            },
            App {
                caller_principal: pb,
                api: ab,
                scopes: sb,
                on_behalf_of: ob,
                chain: cb,
                ..
            },
        ) => pa == pb && aa == ab && sorted(sa) == sorted(sb) && oa == ob && ca == cb,
        _ => false,
    }
}

/// What a recheck of an open WebSocket or long answer found (card LR-3; [`recheck`] says what
/// follows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// The same deployment serves the host, and the visitor passes as before.
    Allowed,
    /// Another deployment of the same app serves the host (a publish or rollback), and the visitor
    /// passes there as before.
    Replaced,
    /// The right or a role is gone, the app does not serve, or the host is another app's.
    Denied,
    /// Nobody could say: the core or the database did not answer.
    Unavailable,
}

/// Whether an open WebSocket or long answer of `site` may go on: the host still belongs to the same
/// app and environment, which serve, and the request's credentials still pass the check as the same
/// `visitor` as at the start ([`same_visitor`]; the answers come through the caches of at most 3 s).
pub(crate) async fn still_allowed(
    gw: &Gateway,
    site: &Site,
    headers: &HeaderMap,
    visitor: &check::Visitor,
) -> Access {
    let now = match site_of(gw, &site.name, &Method::GET).await {
        Ok(now) => now,
        // `429`: a limit of the lookups says nothing about the right.
        Err(page)
            if matches!(
                page.status(),
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS
            ) =>
        {
            return Access::Unavailable;
        }
        Err(_) => return Access::Denied,
    };
    if now.resolved.tenant_id != site.resolved.tenant_id
        || now.resolved.app_id != site.resolved.app_id
        || now.info.environment != site.info.environment
    {
        return Access::Denied;
    }
    match check::recheck(gw, &now, headers).await {
        check::Outcome::Pass { visitor: again, .. } => {
            if !same_visitor(visitor, &again) {
                return Access::Denied;
            }
            if now.resolved.deployment_id == site.resolved.deployment_id {
                Access::Allowed
            } else {
                Access::Replaced
            }
        }
        check::Outcome::Unavailable | check::Outcome::TooManyUnknown { .. } => Access::Unavailable,
        _ => Access::Denied,
    }
}

/// Serves `gw` on `listener` until the future ends, with the limits of
/// [`connections::ConnectionConfig`] (card GW-2). Every request knows the peer address of its
/// connection (`ConnectInfo`): the report limits count an anonymous visitor by its client address
/// (card REPORT-LIM, backlog T-233).
///
/// At the stop signal ([`Gateway::with_stop`]) it takes no new connection, and what is open ends
/// within [`StopTimes`]. Then it writes the last counts and returns.
pub async fn serve(listener: tokio::net::TcpListener, gw: Arc<Gateway>) -> std::io::Result<()> {
    let config = gw.connections;
    let open = connections::serve(
        listener,
        router(gw.clone()),
        config,
        gw.stop.clone(),
        gw.stop_times.drain,
    )
    .await?;
    gw.last_writes().await;
    tracing::info!(target: "ruum::gateway", cut = open, "the app gateway stops; the connections still open are cut");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use check::Visitor;
    use ruum_core::identity::app_sign_in::wire::SessionInfo;

    fn user(sub: &str, roles: &[&str]) -> Visitor {
        Visitor::User {
            info: SessionInfo {
                sub: sub.into(),
                allowed: true,
                roles: roles.iter().map(|r| r.to_string()).collect(),
                admitted: true,
                session_id: None,
            },
            session: "s".into(),
        }
    }

    fn agent(sub: &str, on_behalf_of: &str) -> Visitor {
        Visitor::Agent {
            sub: sub.into(),
            on_behalf_of: on_behalf_of.into(),
        }
    }

    #[test]
    fn a_recheck_must_find_the_visitor_of_the_handshake() {
        // The same visitor (roles in another order).
        let anon = |roles: &[&str]| Visitor::Anonymous {
            roles: roles.iter().map(|r| r.to_string()).collect(),
        };
        assert!(same_visitor(&anon(&[]), &anon(&[])));
        assert!(same_visitor(&anon(&["visitor"]), &anon(&["visitor"])));
        assert!(!same_visitor(&anon(&["visitor"]), &anon(&[])));
        assert!(!same_visitor(&anon(&["visitor"]), &anon(&["reader"])));
        assert!(same_visitor(
            &user("p1", &["member", "approver"]),
            &user("p1", &["approver", "member"])
        ));
        assert!(same_visitor(&agent("a1", "p1"), &agent("a1", "p1")));
        // A signed-out person who now passes as anonymous on a public app.
        assert!(!same_visitor(&user("p1", &[]), &anon(&[])));
        assert!(!same_visitor(&anon(&[]), &user("p1", &[])));
        // A removed or added role, another person, another agent or another principal.
        assert!(!same_visitor(&user("p1", &["member"]), &user("p1", &[])));
        assert!(!same_visitor(&user("p1", &[]), &user("p1", &["member"])));
        assert!(!same_visitor(&user("p1", &[]), &user("p2", &[])));
        assert!(!same_visitor(&agent("a1", "p1"), &agent("a2", "p1")));
        assert!(!same_visitor(&agent("a1", "p1"), &agent("a1", "p2")));
        assert!(!same_visitor(&agent("a1", "p1"), &user("a1", &[])));
    }
}

#[cfg(test)]
mod moved_tests {
    //! The routing of the "moved" page of a former app address (card ADDR-1).
    use super::*;
    use axum::body::to_bytes;

    const D: &str = "ruumapps.localhost";

    fn gateway() -> (Arc<Gateway>, Arc<host::MemoryHostLookup>) {
        let hosts = Arc::new(host::MemoryHostLookup::default());
        // The core is never asked: the moved page needs no deployment and no sandbox.
        let core = core_api::HttpCore::new("http://127.0.0.1:9").expect("core client");
        let gw = Gateway::new(
            Config {
                apps_domain: D.into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts.clone(),
            Arc::new(core),
            UserTokenSigner::generate("https://ruum.localhost"),
            Arc::new(static_files::NoSiteFiles),
        );
        (Arc::new(gw), hosts)
    }

    async fn send(
        gw: &Arc<Gateway>,
        method: Method,
        host: &str,
        uri: &str,
    ) -> (StatusCode, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host)
            .body(Body::from("token=secret-body"))
            .expect("request");
        let r = handle(State(gw.clone()), req).await;
        let status = r.status();
        assert!(r.headers().get(header::LOCATION).is_none(), "no redirect");
        let body = to_bytes(r.into_body(), 64 * 1024).await.expect("body");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn a_former_address_shows_its_moved_page_and_nothing_else_does() {
        let (gw, hosts) = gateway();
        let orchard = host::parse(&format!("orchard.acme.{D}"), D).expect("host");
        // Without a page: the 404 page.
        let (s, _) = send(&gw, Method::GET, &format!("orchard.acme.{D}"), "/").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        hosts.set_moved(orchard.clone(), "grove");
        gw.hosts.invalidate_all();
        let (s, body) = send(
            &gw,
            Method::GET,
            &format!("orchard.acme.{D}"),
            "/plants/7?code=secret-query",
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            body.contains("href=\"https://grove.acme.ruumapps.localhost/\""),
            "{body}"
        );
        // The link drops the path and the query; the body never reaches anyone.
        assert!(!body.contains("secret"), "{body}");
        assert!(!body.contains("plants"), "{body}");
        // Other methods get 410 with the same page.
        let (s, body) = send(&gw, Method::POST, &format!("orchard.acme.{D}"), "/api").await;
        assert_eq!(s, StatusCode::GONE);
        assert!(body.contains("grove.acme"));
        // A preview host of the former address and the same slug in another tenant show no
        // page.
        for h in [
            format!("k3m9q2xa--orchard.acme.{D}"),
            format!("orchard.beta.{D}"),
        ] {
            let (s, body) = send(&gw, Method::GET, &h, "/").await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{h}");
            assert!(!body.contains("grove"), "{h}: {body}");
        }
        // When the page ends (a reuse, a removal), the address answers 404 again.
        hosts.remove_moved(&orchard);
        gw.hosts.invalidate_all();
        let (s, _) = send(&gw, Method::GET, &format!("orchard.acme.{D}"), "/").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}

#[cfg(test)]
mod static_recheck_tests {
    use super::*;
    use crate::core_api::{CoreApi, CoreResult};
    use crate::static_files::{FileStream, LinkAnswer, SiteFiles};
    use async_trait::async_trait;
    use bytes::Bytes;
    use futures::StreamExt as _;
    use ruum_core::identity::app_sign_in::wire::{
        AgentAnswer, AgentRequest, EndSessionRequest, PartnerKeyInfo, PartnerKeyQuery,
        RedeemRequest, RedeemResponse, SessionInfo, SessionRequest, StaticFileLink,
        StaticFileQuery,
    };
    use ruum_core::{NodeId, TenantId};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use uuid::Uuid;

    const D: &str = "ruumapps.localhost";

    struct StaticCore {
        allowed: AtomicBool,
        session_checks: AtomicUsize,
    }

    #[async_trait]
    impl CoreApi for StaticCore {
        async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
            Ok(Some(DeploymentInfo {
                environment: AppEnv::Live,
                access: "platform".into(),
                public_approved: false,
                public_role: None,
                serving: true,
                sandbox: false,
                telemetry_mode: "privacy".into(),
                report_widget_enabled: false,
                report_widget_position: "bottom_right".into(),
            }))
        }
        async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
            Ok(None)
        }
        async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
            self.session_checks.fetch_add(1, Ordering::SeqCst);
            Ok(self.allowed.load(Ordering::SeqCst).then(|| SessionInfo {
                sub: "pairwise:p1".into(),
                allowed: true,
                roles: vec!["member".into()],
                admitted: true,
                session_id: None,
            }))
        }
        async fn end_session(&self, _: &EndSessionRequest) -> CoreResult<()> {
            Ok(())
        }
        async fn agent(&self, _: &AgentRequest) -> CoreResult<AgentAnswer> {
            Ok(AgentAnswer::Foreign)
        }
        async fn partner_key(&self, _: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
            Ok(None)
        }
    }

    /// A small file whose object store takes long to begin.
    const LATE: &str = "https://objects.test/late.txt";

    struct SlowStaticFiles {
        big_size: u64,
        small_size: u64,
        /// The store was asked for [`LATE`].
        late_open: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl SiteFiles for SlowStaticFiles {
        async fn link(&self, q: &StaticFileQuery) -> CoreResult<LinkAnswer> {
            let (size, url) = match q.path.as_str() {
                "big.bin" => (self.big_size, "https://objects.test/big.bin"),
                "small.txt" => (self.small_size, "https://objects.test/small.txt"),
                "late.txt" => (self.small_size, LATE),
                _ => return Ok(LinkAnswer::NotFound),
            };
            Ok(LinkAnswer::File(StaticFileLink {
                hash: "deadbeef".into(),
                size,
                media_type: "application/octet-stream".into(),
                url: url.into(),
            }))
        }

        async fn open(&self, link: &StaticFileLink) -> CoreResult<FileStream> {
            if link.url == LATE {
                // Longer than the 30 ms after which the test of it wants a recheck.
                self.late_open.notify_one();
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            if link.size == self.small_size {
                let data = Bytes::from(vec![b'x'; self.small_size as usize]);
                return Ok(
                    futures::stream::once(async move { Ok::<_, std::io::Error>(data) }).boxed(),
                );
            }
            let total = link.size as usize;
            let chunk_size = 16 * 1024;
            Ok(futures::stream::unfold(0usize, move |sent| async move {
                if sent >= total {
                    return None;
                }
                if sent > 0 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                let take = chunk_size.min(total - sent);
                Some((
                    Ok::<_, std::io::Error>(Bytes::from(vec![b'a'; take])),
                    sent + take,
                ))
            })
            .boxed())
        }
    }

    /// `after`: when an open answer is checked again.
    fn setup(after: Duration) -> (Arc<Gateway>, Arc<StaticCore>, Arc<tokio::sync::Notify>) {
        let late_open = Arc::new(tokio::sync::Notify::new());
        let hosts = Arc::new(host::MemoryHostLookup::default());
        let h = host::parse(&format!("files.acme.{D}"), D).expect("host");
        hosts.set(
            h,
            Resolved {
                tenant_id: TenantId::new(),
                app_id: NodeId::new(),
                deployment_id: Uuid::now_v7(),
            },
        );
        let core = Arc::new(StaticCore {
            allowed: AtomicBool::new(true),
            session_checks: AtomicUsize::new(0),
        });
        let files = Arc::new(SlowStaticFiles {
            big_size: static_files::RECHECK_MIN_BYTES + 64 * 1024,
            small_size: 128,
            late_open: late_open.clone(),
        });
        let mut gw = Gateway::new(
            Config {
                apps_domain: D.into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts,
            core.clone(),
            UserTokenSigner::generate("https://ruum.localhost"),
            files,
        );
        gw.proxy.ws_recheck = Duration::from_millis(20);
        gw.proxy.answer_recheck_after = after;
        gw.proxy.recheck_hold = Duration::from_millis(120);
        (Arc::new(gw), core, late_open)
    }

    #[tokio::test]
    async fn a_large_file_ends_with_the_right() {
        let (gw, core, _) = setup(Duration::from_millis(30));
        let cut = Arc::new(connections::Cut::default());
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/big.bin")
            .header(header::HOST, format!("files.acme.{D}"))
            .header(header::COOKIE, "__Host-ruum_app=s")
            .body(Body::empty())
            .expect("request");
        req.extensions_mut().insert(cut.clone());
        let resp = handle(State(gw.clone()), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut stream = resp.into_body().into_data_stream();
        // First chunk arrives while access is valid.
        let first = stream.next().await.expect("first chunk").expect("ok");
        assert!(!first.is_empty());
        // The right ends; the caches are emptied as the feed does.
        core.allowed.store(false, Ordering::SeqCst);
        gw.drop_all();
        let ended_with_err = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(item) = stream.next().await {
                if item.is_err() {
                    return true;
                }
            }
            false
        })
        .await
        .expect("stream should terminate promptly");
        assert!(ended_with_err, "download must fail once access is revoked");
        assert!(cut.was_cut(), "connection Cut must fire on revocation");
    }

    /// The body of `path` for a visitor who keeps the right, read after a pause in which a recheck
    /// would ask, and how often the core was asked for the session.
    async fn read(path: &str) -> (usize, usize) {
        // Long enough that a busy machine does not make the small file late.
        let after = Duration::from_millis(500);
        let (gw, core, _) = setup(after);
        let req = Request::builder()
            .uri(path)
            .header(header::HOST, format!("files.acme.{D}"))
            .header(header::COOKIE, "__Host-ruum_app=s")
            .body(Body::empty())
            .expect("request");
        let resp = handle(State(gw.clone()), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        gw.drop_all();
        tokio::time::sleep(after * 3 / 2).await;
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("the whole file");
        (body.len(), core.session_checks.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_small_file_asks_nothing_and_a_large_one_is_whole() {
        assert_eq!(read("/small.txt").await, (128, 1));
        let (bytes, asked) = read("/big.bin").await;
        assert_eq!(bytes as u64, static_files::RECHECK_MIN_BYTES + 64 * 1024);
        assert!(asked > 1);
    }

    /// Nothing of a file goes out before the first recheck when the store was slow to begin, also
    /// of a small one.
    #[tokio::test]
    async fn a_file_that_begins_late_waits_for_one_recheck() {
        for keeps in [true, false] {
            let (gw, core, late_open) = setup(Duration::from_millis(30));
            let req = Request::builder()
                .uri("/late.txt")
                .header(header::HOST, format!("files.acme.{D}"))
                .header(header::COOKIE, "__Host-ruum_app=s")
                .body(Body::empty())
                .expect("request");
            let (resp, ()) = tokio::join!(handle(State(gw.clone()), req), async {
                late_open.notified().await;
                assert_eq!(core.session_checks.load(Ordering::SeqCst), 1);
                core.allowed.store(keeps, Ordering::SeqCst);
                gw.drop_all();
            });
            assert_eq!(core.session_checks.load(Ordering::SeqCst), 2);
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("a whole answer");
            let file = [b'x'; 128];
            if keeps {
                assert_eq!((status, &body[..]), (StatusCode::OK, &file[..]));
            } else {
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_ne!(&body[..], &file[..]);
            }
        }
    }
}
