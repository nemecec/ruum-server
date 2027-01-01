//! The internal router: endpoints for the edge inside the cluster, never for the Internet.
//!
//! `ruum-server` serves it on its own listener, `RUUM_INTERNAL_BIND` (off when not set). No
//! public route of the edge points at that listener, and the network policy of staging lets only
//! the edge reach it (review 1 B-6).
//!
//! - `GET /internal/tls-ask?domain=<host>`: the `ask` endpoint of Caddy's on-demand TLS. It
//!   answers `200` only for `<tenant>.<content host>` where the tenant exists, and for an app
//!   host that can serve (card I-6): `<app>.<tenant slug>.<apps domain>` of an app with a live
//!   deployment, or `<short id>--<app>.<tenant slug>.<apps domain>` of a pending, running or
//!   ready preview of that app with that short ID (`AppStore::app_host_known`). Every other name
//!   gets `404`, so Caddy gets no certificate for a name that nobody uses. Caddy fails closed: an
//!   error or a timeout also means no certificate. New names are rate limited
//!   ([`TlsAskConfig::new_hosts_per_hour`]), so even many real tenants cannot use up the CA's
//!   limits in a burst; a name that was allowed once stays allowed without counting again, but
//!   is checked again after [`ALLOWED_RECHECK`] (a trashed app or an expired preview loses it).
//!   The store lookups are bounded (review of I-6, Kimi 3): at most [`ASK_LOOKUPS`] at a time
//!   (else `503` after a wait of a second), each within [`ASK_LOOKUP_TIMEOUT`], and a refused name is remembered
//!   for [`DENIED_FOR`], so a stream of made-up names costs the database a bounded amount of work.
//! - `POST /internal/gateway/v1/...`: the small internal API of the app gateway (card G-1a;
//!   `ruum_core::identity::app_sign_in::wire`). The gateway holds no tenant keys and no general
//!   system access (decision 0006-1), so it asks the core: what a deployment is (`deployment`),
//!   redeem a sign-in code once (`redeem`), whether an app session is live and may use the app
//!   (`session`), end a session (`session/end`), what a bearer token is (`agent`), and where the
//!   instance of a sandbox deployment runs (`upstream`, card G-1b: the core's
//!   `SandboxDirectory` answers from its own deployment record; without a directory the answer
//!   is `not_running`), and the file of a static site's path with a short-lived link to its
//!   object (`static/file`, decision 0008-4: the gateway holds no object store key; only a
//!   deployment that serves now and is static has files here). The answers name only what the gateway needs: IDs, flags, the pairwise
//!   subjects of design 9.4 and an instance's `http://<host>:<port>`, never a platform user ID or
//!   an email. The routes that act on the gateway's own word (`telemetry`, `reports/...`,
//!   `metrics`, `activity`) take its credential (`RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`).
//! - `POST /internal/runtime/v1/...`: the small internal API of the runtime API (card R-3;
//!   `ruum_core::apps::runtime_api::wire`). Like the gateway, `ruum-runtime-api` holds no tenant
//!   keys, no signing key and no database credential: it asks the core whether the principal
//!   still serves and who it is (`principal`), one page of a role's holders (`holders`), the
//!   bindings a user may use through the app and a delegated token (`exchange`), a read inside
//!   a binding (`content`, `children`) and whether the live manifest declares a topic
//!   (`topic`), and whether the driver's record has the token's own sandbox at the peer
//!   address of a request (`peer`, card RT-GATE). One route takes no token: `peer/tenant`,
//!   the tenant of the sandbox at a peer address for the runtime API's per-tenant connection
//!   share (it decides no access; at most 16 lookups at a time). A server with
//!   `RUUM_PEER_TENANT_BIND` (card RT-SEC, backlog T-275) serves it only on that listener of its
//!   own ([`peer_tenant_router`]), which the network policy lets only the runtime API reach, and
//!   not here ([`router_without_peer_tenant`]). The routes of the job scheduler
//!   (`jobs/claim`, `start`, `address`, `alive` and `done`, card R-5) act for no app's token:
//!   they take the scheduler's own credential (`ruum_core::apps::jobs`), and refuse every request
//!   when the core has none. The routes of the delivery of events (`events/claim`, `start`, `address`
//!   and `done`, card R-6c) take the same one. **These routes do not trust whoever reaches this listener**: each one (but `peer/tenant`) takes the
//!   app's own workload token (or delegated token) as `Authorization: Bearer`, the core checks
//!   it with the workload key, and the caller comes only from that token (`401` without one, or
//!   when the body names another caller). So the gateway, the edge or another pod that reaches
//!   the listener can act only as an app whose token it holds. The answers name IDs, flags,
//!   pairwise subjects, sealed subjects and the content itself, never a platform user ID or an
//!   email. The network policy of this listener must let the runtime API reach it too (card
//!   I-6).

use crate::state::AppState;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use ruum_core::TenantId;
use ruum_core::blobs::signed::tenant_of_host;
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Settings of the `ask` endpoint.
#[derive(Clone, Debug)]
pub struct TlsAskConfig {
    /// The host of the user content domain, for example `content.staging.ruumapps.net`.
    pub content_host: String,
    /// At most this many names that were not allowed before get `200` per hour
    /// (`RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR`, default 20). Over the limit: `429`. Content hosts and
    /// app hosts share the limit.
    pub new_hosts_per_hour: usize,
    /// The apps domain (`RUUM_APPS_DOMAIN`, for example `apps.staging.ruumapps.net`), lower case
    /// without dots at the ends. `None`: no app host gets a certificate (card I-6).
    pub apps_domain: Option<String>,
    /// Whether custom domains may get on-demand TLS certificates (`RUUM_APPS_CUSTOM_DOMAINS`,
    /// card W-5; default `false`).
    pub custom_domains: bool,
    /// How long an allowed name stays allowed before the store is asked again
    /// ([`ALLOWED_RECHECK`]; tests set it shorter).
    pub allowed_recheck: Duration,
    /// How long a refused name is answered without the store ([`DENIED_FOR`]).
    pub denied_for: Duration,
}

impl TlsAskConfig {
    /// The settings for a content base URL such as `https://content.staging.ruumapps.net`.
    pub fn for_content_url(content_url: &str, new_hosts_per_hour: usize) -> Self {
        let host = url::Url::parse(content_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_else(|| content_url.trim_end_matches('/').to_ascii_lowercase());
        Self {
            content_host: host,
            new_hosts_per_hour,
            apps_domain: None,
            custom_domains: false,
            allowed_recheck: ALLOWED_RECHECK,
            denied_for: DENIED_FOR,
        }
    }

    /// The same settings, and certificates for the app hosts of `apps_domain` (card I-6).
    pub fn with_apps_domain(mut self, apps_domain: &str) -> Self {
        let d = apps_domain.trim().trim_matches('.').to_ascii_lowercase();
        self.apps_domain = (!d.is_empty()).then_some(d);
        self
    }

    /// Enables or disables on-demand TLS certificates for verified custom domains (card W-5).
    pub fn with_custom_domains(mut self, enabled: bool) -> Self {
        self.custom_domains = enabled;
        self
    }
}

/// The tenant slug, the app slug and the short ID (a preview host) of an app host
/// `<app>.<tenant>.<apps domain>` or `<short id>--<app>.<tenant>.<apps domain>` (the rules of
/// `ruum-gateway`'s host parser: exactly two labels in front of the domain, slug rules, a short
/// ID of 8 characters of `[a-z0-9]`). `None` for anything else.
type AppHost<'a> = (&'a str, &'a str, Option<&'a str>);
fn app_host_slugs<'a>(domain: &'a str, apps_domain: &str) -> Option<AppHost<'a>> {
    use ruum_core::apps::slugs::{SlugKind, is_valid};
    let front = domain.strip_suffix(apps_domain)?.strip_suffix('.')?;
    let (first, tenant) = front.split_once('.')?;
    if tenant.contains('.') || !is_valid(tenant, SlugKind::Tenant) {
        return None;
    }
    let (short_id, app) = match first.split_once("--") {
        Some((short, app)) => {
            let short_ok = short.len() == 8
                && short
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
            if !short_ok {
                return None;
            }
            (Some(short), app)
        }
        None => (None, first),
    };
    is_valid(app, SlugKind::App).then_some((tenant, app, short_id))
}

#[derive(Default)]
struct Window {
    /// Names that got `200`, and when the store last confirmed each one.
    allowed: HashMap<String, Instant>,
    /// When each new name got `200`, in the last hour.
    recent: VecDeque<Instant>,
    /// Names that the store refused, and when (at most [`DENIED_MAX`]).
    denied: HashMap<String, Instant>,
}

impl Window {
    /// Remembers a refused name for `denied_for` ([`DENIED_FOR`]). When the map is full, the
    /// expired entries go; when it is still full, all of them go (a flood of made-up names),
    /// which only means more lookups, never a wrong answer.
    fn deny(&mut self, domain: String, now: Instant, denied_for: Duration) {
        self.allowed.remove(&domain);
        if self.denied.len() >= DENIED_MAX {
            self.denied
                .retain(|_, at| now.duration_since(*at) < denied_for);
            if self.denied.len() >= DENIED_MAX {
                self.denied.clear();
            }
        }
        self.denied.insert(domain, now);
    }
}

#[derive(Clone)]
struct AskState {
    app: AppState,
    config: TlsAskConfig,
    window: Arc<Mutex<Window>>,
    /// Bounds the store lookups of the ask endpoint (see the module docs).
    lookups: Arc<tokio::sync::Semaphore>,
}

#[derive(Deserialize)]
struct AskQuery {
    domain: Option<String>,
}

const HOUR: Duration = Duration::from_secs(3600);
/// How long an allowed name stays allowed before the store is asked again (it does not count
/// against the hourly limit again while it still exists).
pub const ALLOWED_RECHECK: Duration = Duration::from_secs(600);
/// How long a refused name is answered `404` without asking the store.
pub const DENIED_FOR: Duration = Duration::from_secs(60);
/// At most this many refused names are remembered.
const DENIED_MAX: usize = 4096;
/// At most this many store lookups of the ask endpoint run at a time (per process).
pub const ASK_LOOKUPS: usize = 8;
/// A store lookup of the ask endpoint that takes longer fails closed (`404`, not remembered).
pub const ASK_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The internal router (see the module docs), with every route, `peer/tenant` too (the dev
/// stack and the tests; a server without `RUUM_PEER_TENANT_BIND`).
pub fn router(app: AppState, config: TlsAskConfig) -> Router {
    routes(app, config, true)
}

/// The internal router without `POST /internal/runtime/v1/peer/tenant` (card RT-SEC, backlog
/// T-275): for a server whose `peer/tenant` has a listener of its own
/// ([`peer_tenant_router`], `RUUM_PEER_TENANT_BIND`), so the route without a token is not on
/// the listener that the edge and the app gateway reach.
pub fn router_without_peer_tenant(app: AppState, config: TlsAskConfig) -> Router {
    routes(app, config, false)
}

/// Only `POST /internal/runtime/v1/peer/tenant` (card RT-SEC, backlog T-275): the router of its
/// own listener (`RUUM_PEER_TENANT_BIND`), which the network policy lets only the runtime API
/// reach. Every other path answers `404`.
pub fn peer_tenant_router(app: AppState) -> Router {
    runtime::peer_tenant_router(app)
}

fn routes(app: AppState, config: TlsAskConfig, peer_tenant: bool) -> Router {
    Router::new()
        .route("/internal/tls-ask", get(tls_ask))
        .with_state(AskState {
            app: app.clone(),
            config,
            window: Arc::default(),
            lookups: Arc::new(tokio::sync::Semaphore::new(ASK_LOOKUPS)),
        })
        .merge(gateway::router(app.clone()))
        .merge(jobs::router(&app))
        .merge(events::router(&app))
        .merge(runtime::routes(app, peer_tenant))
}

/// The internal API of the app gateway (see the module docs).
pub mod gateway {
    use crate::state::AppState;
    use axum::Router;
    use axum::body::Body;
    use axum::extract::{Json, Query, State};
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use ruum_core::apps::run_gate::{Refusal, Verdict};
    use ruum_core::apps::settings::{Access, WidgetPosition};
    use ruum_core::apps::store::{Environment, GatewayMetricSlot};
    use ruum_core::authz::{ObjectRef, Role, SubjectRef};
    use ruum_core::identity::app_sign_in::wire::{
        ACTIVITY_TIMEOUT_SECS, AppReportWire, REPORT_NOT_STORED, ReportAppInfo, ReportAppQuery,
        ReportVisitWire,
    };
    use ruum_core::identity::app_sign_in::wire::{
        ActivateDomainAnswer, ActivateDomainQuery, AgentAnswer, AgentRequest, AppBindingQuery,
        BrowserEventKind, BrowserFieldValue, BrowserTelemetryRequest, BrowserTelemetryResponse,
        DeploymentInfo, DeploymentQuery, EndSessionRequest, GatewayActivityReport,
        GatewayMetricsReport, LiveDeploymentInfo, LiveDeploymentQuery, MAX_ACTIVITY_AGE_SECS,
        MAX_ACTIVITY_ITEMS, MAX_ACTIVITY_REPORT_BYTES, PREFIX, PartnerKeyInfo, PartnerKeyQuery,
        RedeemRequest, RedeemResponse, STATIC_MISSING_HEADER, SessionInfo, SessionRequest,
        StaticFileLink, StaticFileQuery, UpstreamAnswer, UpstreamQuery, UpstreamTold,
    };
    use ruum_core::identity::app_sign_in::{AppBinding, AppEnv, pairwise};
    use ruum_core::issues::app_reports::{self, Reporter};
    use ruum_core::runtime::Environment as RuntimeEnvironment;
    use ruum_core::telemetry::source::BearerToken;
    use ruum_core::telemetry::{
        AttrValue, Attribute, BrowserBatchInput, BrowserLogInput, BrowserMeta, LogBody, LogRecord,
        MetricKind, MetricPoint, Severity, SourceIdentity,
    };
    use ruum_core::{NodeId, TenantId, UserId};
    use uuid::Uuid;

    /// The largest internal browser telemetry body accepted from the gateway (64 KiB client
    /// batch plus gateway envelope).
    pub const MAX_INTERNAL_TELEMETRY_BYTES: usize = 128 * 1024;
    /// The largest Web Vital value kept (an hour in milliseconds; CLS is far below it; review of
    /// G-2, note 12). The gateway drops larger ones too.
    pub const MAX_WEB_VITAL: f64 = 3_600_000.0;
    /// The most browser events in one batch (`TelemetryBatch.events.maxItems`).
    pub const MAX_BROWSER_EVENTS: usize = 50;
    /// The largest internal gateway metrics batch accepted from `ruum-gateway` (card W-3c).
    pub const MAX_INTERNAL_METRICS_BYTES: usize =
        ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_BYTES;
    /// The most deployment samples in one gateway metrics flush.
    pub const MAX_METRICS_SAMPLES: usize =
        ruum_core::identity::app_sign_in::wire::MAX_METRICS_REPORT_SAMPLES;
    /// How many items of an activity report the core looks at at a time (card LR-2), so a report
    /// leaves the connections of the store to requests.
    const ACTIVITY_AT_ONCE: usize = 8;
    /// The longest the core looks at one item of an activity report.
    const ACTIVITY_ITEM_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
    /// The longest the core works on one activity report: less than the gateway waits
    /// ([`ACTIVITY_TIMEOUT_SECS`]), so it always gets an answer and no work goes on after it.
    const ACTIVITY_LIMIT: std::time::Duration =
        std::time::Duration::from_secs(ACTIVITY_TIMEOUT_SECS - 10);
    /// How far a slot start may lie in the future of the core's clock (clock skew).
    const METRICS_SLOT_SKEW: time::Duration = time::Duration::minutes(2);
    /// How many requests for changes ([`invalidations`]) one server process answers at a time. A
    /// gateway sends one, so this is far more than there are gateways.
    pub const MAX_INVALIDATION_WAITERS: usize = 32;

    #[derive(serde::Deserialize)]
    struct InvalidationsQuery {
        after: Option<String>,
        wait: Option<u64>,
    }

    /// The routes under [`PREFIX`].
    pub fn router(app: AppState) -> Router {
        Router::new()
            .route(&format!("{PREFIX}/deployment"), post(deployment))
            .route(&format!("{PREFIX}/live-deployment"), post(live_deployment))
            .route(&format!("{PREFIX}/domain/activate"), post(activate_domain))
            .route(&format!("{PREFIX}/redeem"), post(redeem))
            .route(&format!("{PREFIX}/session"), post(session))
            .route(&format!("{PREFIX}/session/end"), post(end_session))
            .route(&format!("{PREFIX}/agent"), post(agent))
            .route(&format!("{PREFIX}/partner-key"), post(partner_key))
            .route(&format!("{PREFIX}/app-binding"), post(app_binding))
            .route(&format!("{PREFIX}/upstream"), post(upstream))
            .route(&format!("{PREFIX}/static/file"), post(static_file))
            .route(&format!("{PREFIX}/telemetry"), post(telemetry))
            .route(&format!("{PREFIX}/reports/app"), post(reports_app))
            .route(&format!("{PREFIX}/reports/preview"), post(reports_preview))
            .route(&format!("{PREFIX}/reports/file"), post(reports_file))
            .route(&format!("{PREFIX}/metrics"), post(metrics))
            .route(&format!("{PREFIX}/activity"), post(activity))
            .route(&format!("{PREFIX}/invalidations"), get(invalidations))
            // Each request gets its own authz freshness floor, as on the public router (decision
            // 0002-4). Without it the floor helpers do nothing here, and a check falls back to
            // this process's own last token: a revoke made on another replica could still pass.
            .layer(axum::middleware::from_fn(request_freshness))
            .with_state(app)
    }

    /// Runs one internal request inside `ruum_core::authz::with_request_freshness`.
    async fn request_freshness(
        req: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> Response {
        ruum_core::authz::with_request_freshness(next.run(req)).await
    }

    /// An internal error: logged without values, answered `500` (the gateway fails closed).
    fn failed(what: &str, e: impl std::fmt::Display) -> Response {
        tracing::error!(target: "ruum::gateway_api", error = %e, "{what} failed");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }

    /// The deployment of a host, as the core sees it. `None` when the app or the deployment is
    /// gone, or the app is in the trash.
    ///
    /// Whether it serves is the platform's one rule (`ruum_core::apps::run_gate`). A deployment that
    /// only a usage cap stops still counts as serving here (card I-8): the gateway shows a status page
    /// and not "not found", and a person can still report a problem with the app.
    pub async fn deployment_info(
        s: &AppState,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
    ) -> ruum_core::Result<Option<DeploymentInfo>> {
        Ok(deployment_verdict(s, tenant, app, deployment)
            .await?
            .map(|(info, _)| info))
    }

    /// [`deployment_info`], and what the rule says of the deployment.
    async fn deployment_verdict(
        s: &AppState,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
    ) -> ruum_core::Result<Option<(DeploymentInfo, Verdict)>> {
        let store = s.services.apps.store();
        let Some(row) = store.get_app(tenant, app).await? else {
            return Ok(None);
        };
        let Some(dep) = store.get_deployment(tenant, app, deployment).await? else {
            return Ok(None);
        };
        // An app in the trash serves nothing, also a deployment that would not serve anyway (the
        // host lookup leaves it out too).
        let gate = s.services.run_gate();
        let rule = gate.ask(tenant, app, dep.environment).await?;
        if rule == Err(Refusal::Trashed) {
            return Ok(None);
        }
        let public_approved = store
            .tenant_settings(tenant)
            .await?
            .is_some_and(|t| t.public_apps_approved);
        let environment = match dep.environment {
            Environment::Live => AppEnv::Live,
            Environment::Preview => AppEnv::Preview,
        };
        let serving = matches!(rule, Ok(()) | Err(Refusal::OverLimit))
            && ruum_core::apps::sandboxes::serving(&row, &dep, ruum_core::now());
        let public_role = if environment == AppEnv::Live
            && row.settings.access == Access::Public
            && public_approved
        {
            row.settings.public_role.as_ref().and_then(|role| {
                let declared = dep
                    .manifest
                    .as_ref()
                    .map(ruum_core::apps::roles::manifest_roles)
                    .unwrap_or_default();
                declared
                    .iter()
                    .any(|r| r.name == *role)
                    .then(|| role.clone())
            })
        } else {
            None
        };
        let info = DeploymentInfo {
            environment,
            access: match row.settings.access {
                Access::Platform => "platform".into(),
                Access::Public => "public".into(),
            },
            public_approved,
            public_role,
            serving,
            sandbox: ruum_core::apps::sandboxes::is_sandbox(dep.manifest.as_ref()),
            telemetry_mode: match environment {
                AppEnv::Preview => "full".into(),
                AppEnv::Live => row.settings.telemetry_mode.as_str().into(),
            },
            report_widget_enabled: row.settings.report_widget.enabled,
            report_widget_position: match row.settings.report_widget.position {
                WidgetPosition::BottomRight => "bottom_right".into(),
                WidgetPosition::BottomLeft => "bottom_left".into(),
                WidgetPosition::TopRight => "top_right".into(),
                WidgetPosition::TopLeft => "top_left".into(),
            },
        };
        Ok(Some((info, rule)))
    }

    /// Where the instance of a sandbox deployment runs (card G-1b). The core's directory reads
    /// the deployment record by the query's tenant, app and deployment, checks its
    /// environment and asks whether the app may run now (`ruum_core::apps::run_gate`); without a
    /// directory the answer is `not_running`, and that is no fault of the app.
    /// A deployment that a usage cap stops (card I-8) answers `over_limit` and starts nothing.
    async fn upstream(State(s): State<AppState>, Json(q): Json<UpstreamQuery>) -> Response {
        let Some(dir) = s.services.sandboxes.clone() else {
            let env = match q.environment {
                AppEnv::Live => Environment::Live,
                AppEnv::Preview => Environment::Preview,
            };
            let gate = s.services.run_gate();
            return match gate.ask(q.tenant_id, q.app_id, env).await {
                Ok(Err(Refusal::OverLimit)) => Json(UpstreamAnswer::OverLimit).into_response(),
                Ok(_) => Json(UpstreamTold {
                    answer: UpstreamAnswer::NotRunning,
                    platform_fault: true,
                })
                .into_response(),
                Err(e) => failed("upstream", e),
            };
        };
        match dir.upstream_told(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("upstream", e),
        }
    }

    /// The file of a static site and a short-lived link to its object (decision 0008-4). Only
    /// a deployment that serves now, runs no sandbox and whose app is not in the trash has files
    /// here, so a gateway that is not what it should be reads no more than the sites that are
    /// served anyway.
    async fn static_file(State(s): State<AppState>, Json(q): Json<StaticFileQuery>) -> Response {
        let sites = s.services.apps.sites();
        if !sites.links_enabled() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        match deployment_verdict(&s, q.tenant_id, q.app_id, q.deployment_id).await {
            // Stopped by a usage cap (card I-8): the gateway shows its "unavailable" page.
            Ok(Some((info, Err(Refusal::OverLimit)))) if info.serving => {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            Ok(Some((info, Ok(())))) if info.serving && !info.sandbox => {}
            Ok(_) => return no_static_file(),
            Err(e) => return failed("static file", e),
        }
        match sites
            .link(q.tenant_id, q.deployment_id, &q.path, q.navigation)
            .await
        {
            Ok(Some((entry, url))) => Json(StaticFileLink {
                hash: entry.hash,
                size: entry.size,
                media_type: entry.media_type,
                url: url.to_string(),
            })
            .into_response(),
            Ok(None) => no_static_file(),
            Err(e) => failed("static file", e),
        }
    }

    /// The core's own "no such file" answer (a `404` that the gateway can tell from a missing
    /// route).
    fn no_static_file() -> Response {
        (StatusCode::NOT_FOUND, [(STATIC_MISSING_HEADER, "missing")]).into_response()
    }

    /// Whether the app takes sessions, logins and partner keys: `ruum_core::apps::run_gate`.
    pub(crate) async fn app_admits(
        s: &AppState,
        tenant: TenantId,
        app: NodeId,
    ) -> ruum_core::Result<bool> {
        s.services.run_gate().admits(tenant, app).await
    }

    async fn deployment(State(s): State<AppState>, Json(q): Json<DeploymentQuery>) -> Response {
        match deployment_info(&s, q.tenant_id, q.app_id, q.deployment_id).await {
            Ok(Some(info)) => Json(info).into_response(),
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => failed("deployment", e),
        }
    }

    /// The live deployment and tenant slug of an app resolved from a custom domain (card W-5).
    async fn live_deployment(
        State(s): State<AppState>,
        Json(q): Json<LiveDeploymentQuery>,
    ) -> Response {
        let store = s.services.apps.store();
        let settings = match store.tenant_settings(q.tenant_id).await {
            Ok(Some(t)) => t,
            Ok(None) => return StatusCode::NOT_FOUND.into_response(),
            Err(e) => return failed("live deployment settings", e),
        };
        let row = match store.get_app(q.tenant_id, q.app_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return StatusCode::NOT_FOUND.into_response(),
            Err(e) => return failed("live deployment app", e),
        };
        let Some(live_id) = row.live_deployment_id else {
            return StatusCode::NOT_FOUND.into_response();
        };
        match deployment_info(&s, q.tenant_id, q.app_id, live_id).await {
            Ok(Some(info)) if info.serving && info.environment == AppEnv::Live => {
                Json(LiveDeploymentInfo {
                    deployment_id: live_id,
                    tenant_slug: settings.slug,
                    info,
                })
                .into_response()
            }
            Ok(_) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => failed("live deployment", e),
        }
    }

    /// Moves a `pending_certificate` custom domain to `active` on the first HTTPS request reaching
    /// the gateway after Caddy's TLS handshake succeeds, and emits one certificate meter event
    /// (card W-5).
    async fn activate_domain(
        State(s): State<AppState>,
        Json(q): Json<ActivateDomainQuery>,
    ) -> Response {
        let host = q.host.trim().trim_end_matches('.').to_ascii_lowercase();
        if !ruum_core::apps::domains::is_valid_ascii_host(&host) {
            return StatusCode::NOT_FOUND.into_response();
        }
        match s.services.apps.activate_custom_domain(&host).await {
            Ok(Some((tenant_id, app_id))) => {
                Json(ActivateDomainAnswer { tenant_id, app_id }).into_response()
            }
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => failed("activate domain", e),
        }
    }

    async fn redeem(State(s): State<AppState>, Json(r): Json<RedeemRequest>) -> Response {
        match s
            .services
            .identity
            .redeem_app_code(&r.binding, &r.code, &r.state)
            .await
        {
            Ok(Some((session, secret))) => Json(RedeemResponse {
                session: secret,
                max_age: (session.expires_at - ruum_core::now())
                    .whole_seconds()
                    .max(0),
            })
            .into_response(),
            Ok(None) => {
                tracing::warn!(
                    target: "ruum::security",
                    event = "app.sign_in_refused",
                    "an app sign-in code was refused"
                );
                StatusCode::BAD_REQUEST.into_response()
            }
            Err(e) => failed("redeem", e),
        }
    }

    /// The pairwise subject of `principal` for `app`, with the tenant's pseudonym key.
    async fn subject(
        s: &AppState,
        tenant: TenantId,
        app: NodeId,
        principal: Uuid,
    ) -> ruum_core::Result<String> {
        let key = s.services.tenant_keys.tenant_key(tenant).await?;
        Ok(pairwise(key.as_bytes(), app, principal))
    }

    /// `use` (live) or `open_preview` (preview) of `user` on the app node, at least as fresh as
    /// the tenant's newest relationship write. It also raises the request's floor to that token,
    /// so the later reads of the request (the roles claim) are as fresh (Kimi G-1a K-1).
    async fn may_open(s: &AppState, binding: &AppBinding, user: UserId) -> ruum_core::Result<bool> {
        let permission = match binding.environment {
            AppEnv::Live => "use",
            AppEnv::Preview => "open_preview",
        };
        let token = s.services.freshness.tenant_token(binding.tenant_id).await?;
        if let Some(t) = &token {
            ruum_core::authz::raise_request_floor(t);
        }
        s.services
            .authz
            .check(
                &SubjectRef::user(user),
                permission,
                &ObjectRef::node(binding.app_id),
                token.as_ref(),
            )
            .await
    }

    /// A user who is never a real person: the check of [`stale_public_grant`] asks whether this
    /// user has the permission, which only `user:*` can give. User IDs are UUIDv7, never nil.
    const NOBODY: UserId = UserId(Uuid::nil());

    /// True when `user` may open the app only through a public-project grant that nothing
    /// backs now (Kimi's independent review of V-1a round 2, finding 1, and its re-check).
    ///
    /// A `signed_in` publication writes `node:<app>#viewer@user:*`. Only that publication, while
    /// the tenant's public-apps approval holds, backs the tuple. A revocation, an unpublish, or a
    /// move or trash cleanup changes Postgres at once, but the tuple deletion goes through the
    /// outbox (`ruum_core::authz::outbox`): while SpiceDB is down or an older row of the tenant is
    /// stuck, `user:*` stays in the graph, also after the approval comes back (a closed
    /// publication stays closed). So when even [`NOBODY`] has the permission (`user:*` is in the
    /// graph) and the approval is off or no `signed_in` publication lists the app now, the grant
    /// is stale. The graph then cannot tell a person's own right from the stale grant, so only a
    /// member of the tenant (who sees the whole team tree) is admitted. Everyone else is refused
    /// until the deletion is applied. A person with a single grant on the app is refused in that
    /// window too: this is the safe side. Asked only when the user may open the app, at the
    /// request floor that [`may_open`] raised.
    async fn stale_public_grant(
        s: &AppState,
        binding: &AppBinding,
        user: UserId,
        open_to_all: bool,
    ) -> ruum_core::Result<bool> {
        if !open_to_all {
            return Ok(false);
        }
        let approved = s
            .services
            .apps
            .store()
            .tenant_settings(binding.tenant_id)
            .await?
            .is_some_and(|t| t.public_apps_approved);
        if approved
            && s.services
                .publications
                .store()
                .signed_in_lists(binding.tenant_id, binding.app_id)
                .await?
        {
            return Ok(false);
        }
        Ok(!is_member(s, binding, user).await?)
    }

    /// Whether every account may open the app: [`NOBODY`] has the permission, which only the
    /// `user:*` grant of a `signed_in` publication gives. Asked at the request floor that
    /// [`may_open`] raised.
    async fn open_to_all(s: &AppState, binding: &AppBinding) -> ruum_core::Result<bool> {
        let permission = match binding.environment {
            AppEnv::Live => "use",
            AppEnv::Preview => "open_preview",
        };
        s.services
            .authz
            .check(
                &SubjectRef::user(NOBODY),
                permission,
                &ObjectRef::node(binding.app_id),
                None,
            )
            .await
    }

    /// A member (or admin or owner) of the app's tenant.
    async fn is_member(
        s: &AppState,
        binding: &AppBinding,
        user: UserId,
    ) -> ruum_core::Result<bool> {
        let role = s.services.tenants.role_of(binding.tenant_id, user).await?;
        Ok(role.is_some_and(|r| r >= ruum_core::tenants::MemberRole::Member))
    }

    async fn session_info(
        s: &AppState,
        r: &SessionRequest,
    ) -> ruum_core::Result<Option<SessionInfo>> {
        let b = &r.binding;
        let Some(session) = s
            .services
            .identity
            .app_session(b.tenant_id, &r.session)
            .await?
        else {
            return Ok(None);
        };
        if !session.serves(b) {
            return Ok(None);
        }
        // The app must still exist (an app removed and its host given to another app).
        if s.services
            .apps
            .store()
            .get_app(b.tenant_id, b.app_id)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        // An app in the trash, one that is purged and whose provider is not done yet, and one that
        // the platform stopped serve nobody, whatever the graph says (card TREE-1).
        if !app_admits(s, b.tenant_id, b.app_id).await? {
            return Ok(None);
        }
        let (allowed, admitted) = if may_open(s, b, session.user_id).await? {
            let open = open_to_all(s, b).await?;
            let allowed = !stale_public_grant(s, b, session.user_id, open).await?;
            // Admitted by the workspace itself (card W-3c review, finding 1): when every
            // account may open the app (`user:*` of a `signed_in` publication), the graph
            // cannot tell a person's own right from that grant, so only a member of the
            // tenant counts as admitted. A person with only a direct grant counts with the
            // anonymous visitors then: the safe side for the visitor counts of the automatic
            // rollback, which are the only reader.
            let admitted = allowed && (!open || is_member(s, b, session.user_id).await?);
            (allowed, admitted)
        } else {
            (false, false)
        };
        // The roles claim (plan seam 3, card B-2): the active app roles of the user, or the
        // default role. Empty when the user may not open the app. The role reads pass no token:
        // they read at the request floor that `may_open` raised to the tenant's newest token, so
        // a role revoked on another replica is gone here at once.
        let roles = if allowed {
            s.services
                .apps
                .effective_roles(b.tenant_id, b.app_id, Some(session.user_id))
                .await?
        } else {
            Vec::new()
        };
        Ok(Some(SessionInfo {
            sub: subject(s, b.tenant_id, b.app_id, session.user_id.0).await?,
            allowed,
            roles,
            admitted,
            session_id: Some(session.id),
        }))
    }

    async fn session(State(s): State<AppState>, Json(r): Json<SessionRequest>) -> Response {
        match session_info(&s, &r).await {
            Ok(Some(info)) => Json(info).into_response(),
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => failed("session", e),
        }
    }

    async fn end_session(State(s): State<AppState>, Json(r): Json<EndSessionRequest>) -> Response {
        match s
            .services
            .identity
            .end_app_session(r.tenant_id, &r.session)
            .await
        {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(e) => failed("session end", e),
        }
    }

    async fn agent_answer(s: &AppState, r: &AgentRequest) -> ruum_core::Result<AgentAnswer> {
        let who =
            match ruum_core::identity::auth::authenticate_app_agent(&s.services, &r.token).await {
                Ok(who) => who,
                Err(ruum_core::Error::Api(_)) => {
                    let platform = s.services.tokens.signed_by_platform(&r.token)
                        || s.services
                            .workload_tokens
                            .as_ref()
                            .is_some_and(|w| w.signed_by_workload_key(&r.token));
                    return Ok(if platform {
                        AgentAnswer::Platform
                    } else {
                        AgentAnswer::Foreign
                    });
                }
                Err(e) => return Err(e),
            };
        let (Some(user), Some(bound)) = (who.user(), who.bound_tenant) else {
            return Ok(AgentAnswer::Platform);
        };
        let b = &r.binding;
        let sub = subject(s, b.tenant_id, b.app_id, who.actor.actor.id.0).await?;
        let on_behalf_of = subject(s, b.tenant_id, b.app_id, user.0).await?;
        // Only previews, only in the agent's own tenant, only while the app is not in the trash,
        // and only with open_preview of its user and a scope that allows edit on the app node
        // (decision 0006-10).
        let mut allowed = b.environment == AppEnv::Preview && bound == b.tenant_id;
        if allowed {
            let gate = s.services.run_gate();
            // Over a usage cap the agent still gets in, and `upstream` tells it about the cap.
            allowed = matches!(
                gate.ask(b.tenant_id, b.app_id, Environment::Preview)
                    .await?,
                Ok(()) | Err(Refusal::OverLimit)
            );
        }
        if allowed && may_open(s, b, user).await? {
            let ctx = ruum_core::identity::auth::context_for(&s.services, &who, Some(bound), None)
                .await?;
            allowed = match ruum_core::authz::require(
                s.services.authz.as_ref(),
                s.services.nodes.as_ref(),
                &ctx,
                b.app_id,
                Role::Edit,
            )
            .await
            {
                Ok(()) => true,
                Err(ruum_core::Error::Api(_)) => false,
                Err(e) => return Err(e),
            };
        } else {
            allowed = false;
        }
        Ok(AgentAnswer::Agent {
            allowed,
            sub,
            on_behalf_of,
        })
    }

    async fn agent(State(s): State<AppState>, Json(r): Json<AgentRequest>) -> Response {
        match agent_answer(&s, &r).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("agent", e),
        }
    }

    /// Extracts a single `Authorization: Bearer <token>` header, or `None` when absent,
    /// malformed or repeated.
    fn gateway_bearer(headers: &HeaderMap) -> Option<BearerToken> {
        let mut all = headers.get_all(header::AUTHORIZATION).iter();
        let (Some(v), None) = (all.next(), all.next()) else {
            return None;
        };
        let token = v
            .to_str()
            .ok()
            .and_then(|s| s.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, t)| t.trim())
            .filter(|t| !t.is_empty())?;
        Some(BearerToken::new(token))
    }

    fn map_field_value(v: BrowserFieldValue) -> Option<AttrValue> {
        match v {
            BrowserFieldValue::Str(s) => Some(AttrValue::Str(s)),
            BrowserFieldValue::Int(i) => Some(AttrValue::Int(i)),
            BrowserFieldValue::Float(f) if f.is_finite() => Some(AttrValue::Float(f)),
            BrowserFieldValue::Float(_) | BrowserFieldValue::Null => None,
            BrowserFieldValue::Bool(b) => Some(AttrValue::Bool(b)),
        }
    }

    /// `POST /internal/gateway/v1/telemetry` (card G-2): accepts a cleaned browser telemetry
    /// batch from the app gateway, authenticates it as the `browser` source, checks the
    /// deployment, and runs the privacy pipeline before storage.
    async fn telemetry(State(s): State<AppState>, headers: HeaderMap, body: Body) -> Response {
        // 1. Authenticate the gateway credential before reading the body.
        let bearer = gateway_bearer(&headers);
        let Ok(proof) = s
            .services
            .telemetry
            .browser_auth()
            .authenticate(bearer.as_ref())
        else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        // 2. Enforce body size cap before parsing.
        if let Some(len) = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            && len > MAX_INTERNAL_TELEMETRY_BYTES
        {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let Ok(bytes) = axum::body::to_bytes(body, MAX_INTERNAL_TELEMETRY_BYTES).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        let Ok(req) = serde_json::from_slice::<BrowserTelemetryRequest>(&bytes) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if req.events.len() > MAX_BROWSER_EVENTS
            || req.visit.is_empty()
            || req.visit.len() > 128
            || req.user.is_empty()
            || req.user.len() > 128
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        // A slot of this process: the work of all browser batches together stays bounded
        // (independent review of G-2, finding 6). The gateway answers the visitor `503`.
        let Some(_slot) = s.services.telemetry.browser_slot(req.tenant_id) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        // 3. Check the deployment in the core's own store (fail closed on unknown/non-serving).
        let info = match deployment_info(&s, req.tenant_id, req.app_id, req.deployment_id).await {
            Ok(Some(info)) if info.serving && info.environment == req.environment => info,
            Ok(_) => return StatusCode::NOT_FOUND.into_response(),
            Err(e) => return failed("browser telemetry deployment", e),
        };
        let identity = SourceIdentity {
            tenant: req.tenant_id,
            app: req.app_id,
            deployment: req.deployment_id,
            environment: match info.environment {
                AppEnv::Live => RuntimeEnvironment::Live,
                AppEnv::Preview => RuntimeEnvironment::Preview,
            },
        };
        // The raw copy of a signed-in visitor (card G-4, backlog T-168): the gateway sends the
        // visit only with the pairwise subject that the core's own session check gave it (an
        // anonymous subject never gets a raw copy: `Visit::new` refuses it). The gateway is
        // authenticated as the `browser` source above.
        let raw_visit = req.visit_id.and_then(|visit_id| {
            ruum_core::telemetry::raw_copy::Visit::new(identity, &req.user, visit_id).ok()
        });
        let meta = BrowserMeta {
            app_host: req.app_host,
            browser: req.browser,
            visit: req.visit,
            user: req.user,
        };
        // Defense in depth: enforce privacy mode on the core too.
        let privacy_only = info.environment == AppEnv::Live && info.telemetry_mode != "full";
        let mut input = BrowserBatchInput::default();
        let mut pre_dropped: u64 = 0;
        for ev in req.events {
            if privacy_only
                && matches!(
                    ev.kind,
                    BrowserEventKind::Breadcrumb | BrowserEventKind::FailedRequest
                )
            {
                pre_dropped += 1;
                continue;
            }
            if ev.kind == BrowserEventKind::WebVital {
                match ev.web_vital {
                    Some(wv)
                        if wv.value.is_finite() && (0.0..=MAX_WEB_VITAL).contains(&wv.value) =>
                    {
                        input.metrics.push(MetricPoint {
                            time: ev.at,
                            name: wv.name.metric_name().to_owned(),
                            kind: MetricKind::Histogram,
                            value: wv.value,
                            labels: Vec::new(),
                        });
                    }
                    _ => pre_dropped += 1,
                }
                continue;
            }
            let severity = match ev.kind {
                BrowserEventKind::Error
                | BrowserEventKind::UnhandledRejection
                | BrowserEventKind::ConsoleError => Severity::Error,
                BrowserEventKind::FailedRequest => Severity::Warn,
                BrowserEventKind::Breadcrumb => Severity::Info,
                BrowserEventKind::WebVital => unreachable!(),
            };
            let fields: Vec<Attribute> = ev
                .fields
                .into_iter()
                .take(30)
                .filter_map(|(k, v)| map_field_value(v).map(|val| Attribute { key: k, value: val }))
                .collect();
            let (body, mut attributes) = match ev.template {
                Some(t) if !t.is_empty() => (
                    LogBody::Template {
                        template: t,
                        fields,
                    },
                    Vec::new(),
                ),
                _ => (LogBody::Text(ev.message.unwrap_or_default()), fields),
            };
            if let Some(stack) = ev.stack
                && !stack.is_empty()
            {
                attributes.push(Attribute::new("exception.stacktrace", stack));
            }
            input.logs.push(BrowserLogInput {
                record: LogRecord {
                    time: ev.at,
                    severity,
                    body,
                    attributes,
                },
                kind: ev.kind.as_str().to_owned(),
                route: ev.route,
                trace_id: ev.trace_id,
            });
        }
        // The app's secret values: an app's API may echo one into an error that the browser
        // records; the pipeline redacts them (Kimi review of G-2, finding 1).
        let secrets = match s
            .services
            .apps
            .secret_values_for_redaction(req.tenant_id, req.app_id)
            .await
        {
            Ok(v) => v,
            Err(e) => return failed("browser telemetry secrets", e),
        };
        let Some(_budget) = s.services.telemetry.browser_secret_budget(&secrets) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        match s
            .services
            .telemetry
            .ingest_browser_visit(
                &s.services,
                &proof,
                &identity,
                &meta,
                input,
                secrets,
                raw_visit.as_ref(),
            )
            .await
        {
            Ok((report, records)) => {
                let accepted = report.stored_logs + report.stored_metrics;
                let pipeline_dropped: u64 = report.dropped.values().copied().sum();
                (
                    StatusCode::ACCEPTED,
                    Json(BrowserTelemetryResponse {
                        accepted,
                        dropped: pre_dropped + pipeline_dropped,
                        records,
                    }),
                )
                    .into_response()
            }
            Err(e) => failed("browser telemetry ingest", e),
        }
    }

    /// The person and the pairwise subject of a live app session that serves `binding`, and
    /// whether the person may use the app by an own right (`use` live, `open_preview`
    /// preview, not only through a stale public grant), or `None`.
    async fn signed_in_subject(
        s: &AppState,
        binding: &AppBinding,
        secret: &str,
    ) -> ruum_core::Result<Option<(UserId, String, bool)>> {
        let Some(session) = s
            .services
            .identity
            .app_session(binding.tenant_id, secret)
            .await?
        else {
            return Ok(None);
        };
        if !session.serves(binding) {
            return Ok(None);
        }
        let allowed = may_open(s, binding, session.user_id).await?
            && !stale_public_grant(s, binding, session.user_id, open_to_all(s, binding).await?)
                .await?;
        let sub = subject(s, binding.tenant_id, binding.app_id, session.user_id.0).await?;
        Ok(Some((session.user_id, sub, allowed)))
    }

    /// The gateway's credential (the same as for browser telemetry): the report routes act on
    /// the gateway's word about the visit, and [`metrics`] on its counts, so only the gateway
    /// may call them (cards G-4 and I-8).
    fn report_caller(s: &AppState, headers: &HeaderMap) -> bool {
        let bearer = gateway_bearer(headers);
        s.services
            .telemetry
            .browser_auth()
            .authenticate(bearer.as_ref())
            .is_ok()
    }

    /// Why a report route refuses: the deployment, the reporter or the request.
    enum ReportRefusal {
        NotFound,
        Forbidden,
    }

    /// The reporter of a report visit (card G-4): a signed-in visitor from the core's own
    /// session store, or the gateway's anonymous subject on a public app that the tenant
    /// approved. The deployment must serve, the app must take reports, and it must not be in the
    /// trash.
    async fn reporter_of(
        s: &AppState,
        v: &ReportVisitWire,
    ) -> ruum_core::Result<Result<Reporter, ReportRefusal>> {
        let info = match deployment_info(s, v.tenant_id, v.app_id, v.deployment_id).await? {
            // The app's own setting counts here again (card GATEWAY-3): a session from before the
            // app turned its reports off files nothing.
            Some(info)
                if info.serving
                    && info.environment == v.environment
                    && info.report_widget_enabled =>
            {
                info
            }
            _ => return Ok(Err(ReportRefusal::NotFound)),
        };
        // The gateway's `public_open`: a live app that is open to everyone, approved by the
        // tenant. Its visitors may report, signed in or not.
        let public =
            info.environment == AppEnv::Live && info.access == "public" && info.public_approved;
        if let Some(secret) = &v.session {
            let binding = AppBinding::of(v.tenant_id, v.app_id, info.environment, v.deployment_id);
            let Some((user, subject, allowed)) = signed_in_subject(s, &binding, secret).await?
            else {
                return Ok(Err(ReportRefusal::Forbidden));
            };
            // A signed-in outsider (no own right on the app) uses a public app as the gateway
            // admits it, so the person may report on it too (Kimi's G-4 draft 1, confirmed by
            // the second review). Whether the reporter sees the issue (no receipt) is decided
            // when it is filed (`app_reports::file`).
            if !allowed && !public {
                return Ok(Err(ReportRefusal::Forbidden));
            }
            return Ok(Ok(Reporter {
                subject,
                user: Some(user),
            }));
        }
        match v.anonymous.as_deref() {
            Some(a)
                if public
                    && a.strip_prefix("anonymous:").is_some_and(|r| {
                        r.len() == 22
                            && r.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    }) =>
            {
                Ok(Ok(Reporter {
                    subject: a.to_string(),
                    user: None,
                }))
            }
            _ => Ok(Err(ReportRefusal::Forbidden)),
        }
    }

    fn report_refused(r: ReportRefusal) -> Response {
        match r {
            ReportRefusal::NotFound => StatusCode::NOT_FOUND.into_response(),
            ReportRefusal::Forbidden => StatusCode::FORBIDDEN.into_response(),
        }
    }

    /// `POST /internal/gateway/v1/reports/app` (card G-4): the app's name for the report page.
    async fn reports_app(
        State(s): State<AppState>,
        headers: HeaderMap,
        Json(q): Json<ReportAppQuery>,
    ) -> Response {
        if !report_caller(&s, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        match deployment_info(&s, q.tenant_id, q.app_id, q.deployment_id).await {
            Ok(Some(info)) if info.serving && info.report_widget_enabled => {}
            Ok(_) => return StatusCode::NOT_FOUND.into_response(),
            Err(e) => return failed("report app", e),
        }
        match s
            .services
            .issues
            .store()
            .app_name(q.tenant_id, q.app_id)
            .await
        {
            Ok(Some(app_name)) => Json(ReportAppInfo { app_name }).into_response(),
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => failed("report app", e),
        }
    }

    /// `POST /internal/gateway/v1/reports/preview` (card G-4): `previewAppReport`.
    async fn reports_preview(
        State(s): State<AppState>,
        headers: HeaderMap,
        Json(v): Json<ReportVisitWire>,
    ) -> Response {
        if !report_caller(&s, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let reporter = match reporter_of(&s, &v).await {
            Ok(Ok(r)) => r,
            Ok(Err(r)) => return report_refused(r),
            Err(e) => return failed("report preview", e),
        };
        match app_reports::preview(&s.services, &v, &reporter).await {
            Ok(p) => Json(p).into_response(),
            Err(ruum_core::Error::Api(a)) if a.code == ruum_core::ErrorCode::Unavailable => {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            }
            Err(e) => failed("report preview", e),
        }
    }

    /// `POST /internal/gateway/v1/reports/file` (card G-4): `createAppReport`. A refused
    /// request (`422`) carries the error JSON of the core.
    async fn reports_file(
        State(s): State<AppState>,
        headers: HeaderMap,
        Json(r): Json<AppReportWire>,
    ) -> Response {
        if !report_caller(&s, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let reporter = match reporter_of(&s, &r.visit).await {
            Ok(Ok(rep)) => rep,
            Ok(Err(refusal)) => return report_refused(refusal),
            Err(e) => return failed("report", e),
        };
        match app_reports::file(&s.services, r, &reporter).await {
            Ok(filed) => (StatusCode::CREATED, Json(filed)).into_response(),
            // Nothing was stored. The body says so, because any 503 on the way looks the same.
            Err(ruum_core::Error::Api(a)) if a.code == ruum_core::ErrorCode::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": { "code": REPORT_NOT_STORED } })),
            )
                .into_response(),
            Err(ruum_core::Error::Api(a))
                if matches!(
                    a.code,
                    ruum_core::ErrorCode::ValidationFailed | ruum_core::ErrorCode::NotFound
                ) =>
            {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({ "error": { "code": a.code, "message": a.message } })),
                )
                    .into_response()
            }
            Err(e) => failed("report", e),
        }
    }

    /// The body of a report of the gateway, at most `max` bytes, as JSON.
    async fn report_body<T: serde::de::DeserializeOwned>(
        headers: &HeaderMap,
        body: Body,
        max: usize,
    ) -> Result<T, StatusCode> {
        if let Some(len) = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            && len > max
        {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let Ok(bytes) = axum::body::to_bytes(body, max).await else {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        };
        serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)
    }

    /// `POST /internal/gateway/v1/activity` (card LR-2): the running instances whose open
    /// connections moved data stay awake. Only with the gateway's credential, checked before
    /// the body is read (`401`). `204` when every item was looked at, also when it changed
    /// nothing; `503` when the store or the runtime did not answer for one of them.
    async fn activity(State(s): State<AppState>, headers: HeaderMap, body: Body) -> Response {
        if !report_caller(&s, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let report: GatewayActivityReport =
            match report_body(&headers, body, MAX_ACTIVITY_REPORT_BYTES).await {
                Ok(r) => r,
                Err(status) => return status.into_response(),
            };
        if report.items.len() > MAX_ACTIVITY_ITEMS {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let Some(dir) = s.services.sandboxes.clone() else {
            return StatusCode::NO_CONTENT.into_response();
        };
        // Each deployment once.
        let active: std::collections::HashSet<UpstreamQuery> = report
            .items
            .into_iter()
            .filter(|i| i.age_secs <= MAX_ACTIVITY_AGE_SECS)
            .map(|i| i.of)
            .collect();
        let looks = active.into_iter().map(|q| {
            let dir = dir.clone();
            async move { dir.active(&q).await.map(|_| ()) }
        });
        let done = all_within(looks, ACTIVITY_ITEM_LIMIT, ACTIVITY_LIMIT).await;
        if !done {
            tracing::warn!(target: "ruum::gateway_api", "the core could not look at every open connection of a report; the gateway tries again");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        StatusCode::NO_CONTENT.into_response()
    }

    /// Runs `looks`, [`ACTIVITY_AT_ONCE`] at a time, each at most `each` long and all of them at
    /// most `all` long. True when every one ended well; what still runs then stops.
    pub(super) async fn all_within<F>(
        looks: impl Iterator<Item = F>,
        each: std::time::Duration,
        all: std::time::Duration,
    ) -> bool
    where
        F: Future<Output = ruum_core::Result<()>>,
    {
        use futures::StreamExt;
        let every = futures::stream::iter(looks.map(|look| tokio::time::timeout(each, look)))
            .buffer_unordered(ACTIVITY_AT_ONCE)
            .fold(true, async |all, one| {
                if let Ok(Err(e)) = &one {
                    tracing::debug!(target: "ruum::gateway_api", error = %e, "an activity item failed");
                }
                all && matches!(one, Ok(Ok(())))
            });
        tokio::time::timeout(all, every).await.unwrap_or(false)
    }

    /// `POST /internal/gateway/v1/metrics` (card W-3c): stores the cumulative per-slot counts
    /// of live deployments that `ruum-gateway` reports. Only with the gateway's credential, which
    /// is checked before the body is read (`401`): the usage of a space, its caps and the
    /// automatic rollback follow these counts (independent Kimi review of I-8, I8-01). Grouped by tenant so every store
    /// transaction stays single-tenant. Invalid samples, slots older than the metrics retention
    /// or in the future, and deployments that are not the app's current live one are skipped.
    /// A slot of a rollback watch window takes no report received after the window ends (the
    /// core's clock), so a request after the window never counts.
    /// The counts are cumulative and the store keeps the larger value, so a resent report never
    /// counts twice: when a tenant's write fails, the other tenants are still stored and the
    /// answer is `503`, and the gateway sends the whole report again.
    async fn metrics(State(s): State<AppState>, headers: HeaderMap, body: Body) -> Response {
        if !report_caller(&s, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let req: GatewayMetricsReport =
            match report_body(&headers, body, MAX_INTERNAL_METRICS_BYTES).await {
                Ok(r) => r,
                Err(status) => return status.into_response(),
            };
        if req.samples.len() > MAX_METRICS_SAMPLES {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let now = ruum_core::now();
        let oldest = now - ruum_core::apps::rollback::METRICS_RETENTION;
        let newest = now + METRICS_SLOT_SKEW;
        let mut by_tenant: std::collections::BTreeMap<TenantId, Vec<GatewayMetricSlot>> =
            std::collections::BTreeMap::new();
        let mut skewed = 0usize;
        for sample in req.samples {
            let slot = GatewayMetricSlot {
                tenant_id: sample.tenant_id,
                app_node_id: sample.app_id,
                deployment_id: sample.deployment_id,
                gateway_id: req.gateway_id,
                slot_at: sample.slot_at,
                requests: sample.requests,
                upstream_5xx: sample.upstream_5xx,
                gateway_5xx: sample.gateway_5xx,
                sources: sample.sources,
                error_sources: sample.error_sources,
                anonymous: sample.anonymous,
                anonymous_error: sample.anonymous_error,
                people: sample.people,
                error_people: sample.error_people,
            };
            if !slot.is_valid() {
                continue;
            }
            if slot.slot_at < oldest || slot.slot_at > newest {
                skewed += 1;
                continue;
            }
            by_tenant.entry(slot.tenant_id).or_default().push(slot);
        }
        if skewed > 0 {
            const EVERY: std::time::Duration = std::time::Duration::from_secs(60);
            static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|t| t.elapsed() >= EVERY) {
                *last = Some(std::time::Instant::now());
                tracing::warn!(
                    target: "ruum::gateway_api",
                    skewed,
                    "samples of a gateway are too old or in the future (its clock?): not counted"
                );
            }
        }
        let mut failed_tenants = 0usize;
        for (tenant, slots) in by_tenant {
            // The request meter (card I-8) has its own rules; the store below keeps only what
            // the automatic rollback reads.
            s.services.usage.observe_requests(&slots, now);
            if let Err(e) = s
                .services
                .apps
                .store()
                .record_gateway_metrics(tenant, &slots, now)
                .await
            {
                failed_tenants += 1;
                tracing::warn!(
                    target: "ruum::apps",
                    tenant = %tenant,
                    error = %e,
                    "could not store the gateway counts of a tenant; the gateway sends them again"
                );
            }
        }
        if failed_tenants > 0 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        StatusCode::NO_CONTENT.into_response()
    }

    async fn partner_key_info(
        s: &AppState,
        q: &PartnerKeyQuery,
    ) -> ruum_core::Result<Option<PartnerKeyInfo>> {
        let Some((row, mut api_open, scopes)) = s
            .services
            .apps
            .gateway_partner_key(q.tenant_id, q.app_id, q.key_id)
            .await?
        else {
            return Ok(None);
        };
        if api_open && !app_admits(s, q.tenant_id, q.app_id).await? {
            api_open = false;
        }
        let now = ruum_core::now();
        let revoked = row.revoked_at.is_some();
        let active = row.app_id == q.app_id && !revoked && row.expires_at > now && api_open;
        if active
            && let Err(e) = s
                .services
                .apps
                .touch_api_key_last_used(q.tenant_id, q.key_id, now)
                .await
        {
            tracing::warn!(
                target: "ruum::gateway_api",
                error = %e,
                "could not update partner API key last_used_at"
            );
        }
        Ok(Some(PartnerKeyInfo {
            key_id: row.id,
            app_id: row.app_id,
            name: row.name,
            api: row.api,
            scopes,
            rate_limit_per_minute: u32::try_from(row.rate_limit_per_minute).unwrap_or(1),
            expires_at: row.expires_at.unix_timestamp(),
            revoked,
            api_open,
        }))
    }

    async fn partner_key(State(s): State<AppState>, Json(q): Json<PartnerKeyQuery>) -> Response {
        match partner_key_info(&s, &q).await {
            Ok(Some(info)) => Json(info).into_response(),
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => failed("partner key", e),
        }
    }

    /// `GET /internal/gateway/v1/invalidations?after=<cursor>&wait=<seconds>` (card GW-FEED,
    /// backlog T-190): what the gateway must drop from its caches, only IDs, kinds and host names
    /// ([`ruum_core::gateway_invalidations`]). `after=latest` gives a cursor that begins now.
    /// Waits up to `wait` seconds for a change, without a database connection of its own.
    async fn invalidations(
        State(s): State<AppState>,
        headers: HeaderMap,
        Query(q): Query<InvalidationsQuery>,
    ) -> Response {
        use ruum_core::gateway_invalidations::MAX_WAIT_SECS;
        if !report_caller(&s, &headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let Ok(_slot) = s.gateway_invalidation_waiters.try_acquire() else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
            )
                .into_response();
        };
        let feed = &s.services.gateway_feed;
        let page = match q.after.as_deref() {
            None | Some("latest") => feed.latest().await,
            Some(cursor) => {
                let wait = q.wait.unwrap_or(0).min(MAX_WAIT_SECS);
                feed.wait_after(cursor, std::time::Duration::from_secs(wait))
                    .await
            }
        };
        match page {
            Ok(page) => Json(page).into_response(),
            Err(ruum_core::Error::Api(e)) if e.code == ruum_core::ErrorCode::BadRequest => {
                StatusCode::BAD_REQUEST.into_response()
            }
            Err(e) => failed("invalidations", e),
        }
    }

    /// `POST /internal/gateway/v1/app-binding` (card B-3b): verifies a short-lived `app_binding`
    /// JWT presented at the gateway edge against the resolved tenant and target app, checks
    /// revocation and SpiceDB `app_api_scope#call`, and logs the call in the target app's
    /// telemetry.
    async fn app_binding(State(s): State<AppState>, Json(q): Json<AppBindingQuery>) -> Response {
        let svc = ruum_core::apps::runtime_api::RuntimeApiService::new(&s.services);
        match svc
            .verify_gateway_binding_token(q.tenant_id, q.app_id, &q.token, q.recheck)
            .await
        {
            Ok(answer) => Json(answer).into_response(),
            Err(e) => failed("app binding", e),
        }
    }
}

/// The internal API of the runtime API (card R-3; see the module docs). Every route checks the
/// app's token itself and takes the caller only from it ([`authed`]); the service filters every
/// read by the caller's tenant.
pub mod runtime {
    use crate::state::AppState;
    use axum::Router;
    use axum::body::Body;
    use axum::extract::{Json, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use futures::StreamExt;
    use ruum_core::apps::runtime_api::wire::{
        ApiCallDone, ApiCallQuery, BindingTokenQuery, Caller, Delegation, EventQuery,
        ExchangeQuery, HoldersQuery, PREFIX, PeerQuery, PeerTenantQuery, ReadQuery, Refusal,
        TopicQuery,
    };
    use ruum_core::apps::runtime_api::{RuntimeApiService, internal_error, same_caller};

    fn unauthenticated() -> Response {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": {
                "code": "unauthenticated",
                "message": "the app's token is missing, not valid, or names another caller",
            }})),
        )
            .into_response()
    }

    /// The caller of a request, from the app's token in `Authorization: Bearer` (exactly one
    /// header), and the delegation of a delegated token (only where `delegated`). `None` (the
    /// route answers `401`) without a valid token, and when the body's caller (`sent`) is not
    /// the token's.
    pub fn authed(
        s: &RuntimeApiService,
        headers: &HeaderMap,
        sent: &Caller,
        delegated: bool,
    ) -> Option<(Caller, Option<Delegation>)> {
        let mut all = headers.get_all(header::AUTHORIZATION).iter();
        let (Some(v), None) = (all.next(), all.next()) else {
            return None;
        };
        let token = v
            .to_str()
            .ok()
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, t)| t.trim())
            .filter(|t| !t.is_empty())?;
        let (caller, delegation) = s.verify(token, delegated)?;
        if !same_caller(&caller, sent) {
            tracing::warn!(
                target: "ruum::runtime_api",
                "a runtime route was refused: the body names another caller than its token"
            );
            return None;
        }
        Some((caller, delegation))
    }

    /// The routes under [`PREFIX`].
    pub fn router(app: AppState) -> Router {
        routes(app, true)
    }

    /// The routes under [`PREFIX`], `peer/tenant` only when `with_peer_tenant` (card RT-SEC, backlog
    /// T-275: a server with `RUUM_PEER_TENANT_BIND` serves it on that listener only).
    pub fn routes(app: AppState, with_peer_tenant: bool) -> Router {
        let svc = RuntimeApiService::new(&app.services);
        let r = Router::new()
            .route(&format!("{PREFIX}/principal"), post(principal))
            .route(&format!("{PREFIX}/holders"), post(holders))
            .route(&format!("{PREFIX}/exchange"), post(exchange))
            .route(&format!("{PREFIX}/content"), post(content))
            .route(&format!("{PREFIX}/children"), post(children))
            .route(&format!("{PREFIX}/topic"), post(topic))
            .route(&format!("{PREFIX}/event"), post(event))
            .route(&format!("{PREFIX}/call"), post(call))
            .route(&format!("{PREFIX}/call-done"), post(call_done))
            .route(&format!("{PREFIX}/binding-token"), post(binding_token))
            .route(&format!("{PREFIX}/peer"), post(peer));
        let r = if with_peer_tenant {
            r.route(&format!("{PREFIX}/peer/tenant"), post(peer_tenant))
        } else {
            r
        };
        // Each request gets its own authz freshness floor (decision 0002-4), as the gateway's
        // routes do.
        r.layer(axum::middleware::from_fn(request_freshness))
            .with_state(svc)
    }

    /// Only `POST /peer/tenant` (card RT-SEC, backlog T-275; [`super::peer_tenant_router`]).
    pub fn peer_tenant_router(app: AppState) -> Router {
        let svc = RuntimeApiService::new(&app.services);
        Router::new()
            .route(&format!("{PREFIX}/peer/tenant"), post(peer_tenant))
            .layer(axum::middleware::from_fn(request_freshness))
            .with_state(svc)
    }

    async fn request_freshness(
        req: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> Response {
        ruum_core::authz::with_request_freshness(next.run(req)).await
    }

    fn failed(what: &str, e: &ruum_core::Error) -> Response {
        let a = internal_error(what, e);
        (StatusCode::INTERNAL_SERVER_ERROR, Json(a)).into_response()
    }

    fn refused(r: Refusal) -> Response {
        let status = StatusCode::from_u16(r.status()).unwrap_or(StatusCode::FORBIDDEN);
        (status, Json(serde_json::json!({ "refusal": r }))).into_response()
    }

    async fn principal(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(c): Json<Caller>,
    ) -> Response {
        let Some((c, _)) = authed(&s, &headers, &c, true) else {
            return unauthenticated();
        };
        match s.principal(&c).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime principal", &e),
        }
    }

    async fn holders(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<HoldersQuery>,
    ) -> Response {
        let Some((c, _)) = authed(&s, &headers, &q.caller, false) else {
            return unauthenticated();
        };
        q.caller = c;
        match s.holders(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime holders", &e),
        }
    }

    async fn exchange(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<ExchangeQuery>,
    ) -> Response {
        let Some((c, _)) = authed(&s, &headers, &q.caller, false) else {
            return unauthenticated();
        };
        q.caller = c;
        match s.exchange(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime exchange", &e),
        }
    }

    /// The head version of a bound file, streamed with its length.
    /// The caller and the delegation of a read come from its token, never from the body.
    fn read_query(
        s: &RuntimeApiService,
        headers: &HeaderMap,
        mut q: ReadQuery,
    ) -> Option<ReadQuery> {
        let (c, d) = authed(s, headers, &q.caller, true)?;
        q.caller = c;
        q.delegation = d;
        Some(q)
    }

    async fn content(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(q): Json<ReadQuery>,
    ) -> Response {
        let Some(q) = read_query(&s, &headers, q) else {
            return unauthenticated();
        };
        match s.content(&q).await {
            Ok(Ok(c)) => {
                let mut resp = Response::new(Body::from_stream(
                    c.body.map(|r| r.map_err(std::io::Error::other)),
                ));
                let h = resp.headers_mut();
                if let Ok(v) = HeaderValue::from_str(&c.total_size.to_string()) {
                    h.insert(header::CONTENT_LENGTH, v);
                }
                h.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                if let Ok(v) = HeaderValue::from_str(&c.version_id.to_string()) {
                    h.insert("x-ruum-version", v);
                }
                resp
            }
            Ok(Err(r)) => refused(r),
            Err(e) => failed("runtime content", &e),
        }
    }

    async fn children(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(q): Json<ReadQuery>,
    ) -> Response {
        let Some(q) = read_query(&s, &headers, q) else {
            return unauthenticated();
        };
        match s.children(&q).await {
            Ok(Ok(p)) => Json(p).into_response(),
            Ok(Err(r)) => refused(r),
            Err(e) => failed("runtime children", &e),
        }
    }

    async fn topic(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<TopicQuery>,
    ) -> Response {
        let Some((c, _)) = authed(&s, &headers, &q.caller, false) else {
            return unauthenticated();
        };
        q.caller = c;
        match s.topic(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime topic", &e),
        }
    }

    /// `POST /internal/runtime/v1/event` (card R-6b3): publishes an event. The publisher and the
    /// person come only from the token, whatever the body says.
    async fn event(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<EventQuery>,
    ) -> Response {
        let Some((c, d)) = authed(&s, &headers, &q.caller, true) else {
            return unauthenticated();
        };
        q.caller = c;
        q.delegation = d;
        match s.publish_event(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime event", &e),
        }
    }

    /// `POST /internal/runtime/v1/call` (card B-3b + G-3): authorizes an app-to-app call
    /// through the internal gateway. Caller and delegation come only from the token.
    async fn call(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<ApiCallQuery>,
    ) -> Response {
        let Some((c, d)) = authed(&s, &headers, &q.caller, true) else {
            return unauthenticated();
        };
        q.caller = c;
        q.delegation = d;
        match s.call_api(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime call", &e),
        }
    }

    /// `POST /internal/runtime/v1/peer` (card RT-GATE): whether the runtime driver's record has
    /// the token's own sandbox at the peer address the runtime API saw. The caller comes only
    /// from the token (a workload or a delegated token); the answer never names another
    /// sandbox.
    /// At most this many `peer/tenant` lookups at a time (each one may be a list at the
    /// Kubernetes API server); more answer `503`, and the runtime API counts the connection in
    /// the share of unknown peers.
    const PEER_TENANT_LOOKUPS: usize = 16;
    static PEER_TENANT_SLOTS: tokio::sync::Semaphore =
        tokio::sync::Semaphore::const_new(PEER_TENANT_LOOKUPS);

    /// `POST /peer/tenant` (card RT-GATE; Kimi review of RT-GATE, finding 4): the tenant of the
    /// sandbox at a peer address, for the runtime API's per-tenant connection share before the
    /// first request. The only route here without a token: it decides nothing (a connection
    /// share) and answers a tenant ID only, to whoever the network policy lets reach its
    /// listener. With `RUUM_PEER_TENANT_BIND` (card RT-SEC, backlog T-275) that is a listener of
    /// its own, which only the runtime API reaches, not the internal listener of the edge and
    /// the gateway.
    async fn peer_tenant(
        State(s): State<RuntimeApiService>,
        Json(q): Json<PeerTenantQuery>,
    ) -> Response {
        let Ok(_slot) = PEER_TENANT_SLOTS.try_acquire() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        match s.peer_tenant(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime peer tenant", &e),
        }
    }

    async fn peer(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<PeerQuery>,
    ) -> Response {
        let Some((c, d)) = authed(&s, &headers, &q.caller, true) else {
            return unauthenticated();
        };
        q.caller = c;
        // A delegated token bound to an instance (claim `ins`) works only from that instance.
        match s.check_peer_bound(&q, d.and_then(|d| d.instance)).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime peer", &e),
        }
    }

    /// `POST /internal/runtime/v1/call-done` (card G-3c): the final status of an allowed
    /// internal gateway call; the core writes the call's telemetry row from its ticket. The
    /// caller comes only from the token (the same token as the call's), and the ticket must be
    /// that caller's.
    async fn call_done(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<ApiCallDone>,
    ) -> Response {
        let Some((c, _)) = authed(&s, &headers, &q.caller, true) else {
            return unauthenticated();
        };
        q.caller = c;
        match s.call_done(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime call done", &e),
        }
    }

    /// `POST /internal/runtime/v1/binding-token` (card B-3b): mints a short-lived `app_binding`
    /// JWT for calling an external HTTP API through the app gateway. Caller and delegation come
    /// only from the token.
    async fn binding_token(
        State(s): State<RuntimeApiService>,
        headers: HeaderMap,
        Json(mut q): Json<BindingTokenQuery>,
    ) -> Response {
        let Some((c, d)) = authed(&s, &headers, &q.caller, true) else {
            return unauthenticated();
        };
        q.caller = c;
        q.delegation = d;
        match s.issue_binding_token(&q).await {
            Ok(a) => Json(a).into_response(),
            Err(e) => failed("runtime binding token", &e),
        }
    }
}

/// The routes of the job scheduler in the runtime API (card R-5; `ruum_core::apps::jobs`).
mod jobs {
    use crate::state::AppState;
    use axum::Router;
    use axum::extract::{Json, Request, State};
    use axum::http::{StatusCode, header};
    use axum::middleware::Next;
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use ruum_core::apps::jobs::JobService;
    use ruum_core::apps::jobs::wire::{
        ADDRESS, ALIVE, CLAIM, ClaimAnswer, ClaimQuery, DONE, RunDone, RunRef, START,
    };
    use ruum_core::apps::runtime_api::wire::PREFIX;

    /// At most this many `claim` requests at a time in a process (each does the queue's
    /// upkeep); more answer `503`, and the scheduler asks again in its next round.
    const CLAIMS: usize = 2;
    static CLAIM_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(CLAIMS);

    pub fn router(app: &AppState) -> Router {
        let svc = JobService::new(&app.services);
        Router::new()
            .route(&format!("{PREFIX}{CLAIM}"), post(claim))
            .route(&format!("{PREFIX}{START}"), post(start))
            .route(&format!("{PREFIX}{ADDRESS}"), post(address))
            .route(&format!("{PREFIX}{ALIVE}"), post(alive))
            .route(&format!("{PREFIX}{DONE}"), post(done))
            // Before the body is read: nothing of a request without the credential is.
            .layer(axum::middleware::from_fn_with_state(svc.clone(), admitted))
            .with_state(svc)
    }

    /// Exactly one `Authorization: Bearer` with the scheduler's credential, else `401`.
    async fn admitted(State(s): State<JobService>, req: Request, next: Next) -> Response {
        let mut all = req.headers().get_all(header::AUTHORIZATION).iter();
        let ok = match (all.next(), all.next()) {
            (Some(v), None) => {
                v.to_str()
                    .ok()
                    .and_then(|v| v.split_once(' '))
                    .is_some_and(|(scheme, t)| {
                        scheme.eq_ignore_ascii_case("bearer") && s.admits(t.trim())
                    })
            }
            _ => false,
        };
        if !ok {
            tracing::warn!(
                target: "ruum::security",
                event = "job_route_refused",
                "a request to the job scheduler's routes had no valid credential"
            );
            return StatusCode::UNAUTHORIZED.into_response();
        }
        next.run(req).await
    }

    fn answer<T: serde::Serialize>(what: &str, r: ruum_core::Result<T>) -> Response {
        match r {
            Ok(a) => Json(a).into_response(),
            Err(e) => {
                tracing::error!(target: "ruum::jobs", error = %e, "{what} failed");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }

    async fn claim(State(s): State<JobService>, Json(q): Json<ClaimQuery>) -> Response {
        let Ok(_slot) = CLAIM_SLOTS.try_acquire() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let runs = s.claim(q.limit).await;
        answer(
            "the claim of due jobs",
            runs.map(|runs| ClaimAnswer { runs }),
        )
    }

    async fn start(State(s): State<JobService>, Json(r): Json<RunRef>) -> Response {
        answer("the start of a job", s.start(&r).await)
    }

    async fn address(State(s): State<JobService>, Json(r): Json<RunRef>) -> Response {
        answer("the address of a job", s.address(&r).await)
    }

    async fn alive(State(s): State<JobService>, Json(r): Json<RunRef>) -> Response {
        answer("the sandbox of a job", s.alive(&r).await)
    }

    async fn done(State(s): State<JobService>, Json(d): Json<RunDone>) -> Response {
        answer("the end of a job", s.done(&d).await)
    }
}

/// The routes of the delivery of events in the runtime API (card R-6c;
/// `ruum_core::apps::events::delivery`), with the credential of the job scheduler.
mod events {
    use crate::state::AppState;
    use axum::Router;
    use axum::extract::{Json, Request, State};
    use axum::http::{StatusCode, header};
    use axum::middleware::Next;
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use ruum_core::apps::events::delivery::EventDelivery;
    use ruum_core::apps::events::delivery::wire::{
        ADDRESS, AddressQuery, CLAIM, ClaimAnswer, ClaimQuery, DONE, DeliveryDone, DeliveryRef,
        START,
    };
    use ruum_core::apps::runtime_api::wire::PREFIX;

    /// At most this many `claim` requests at a time in a process; more answer `503`, and the loop asks
    /// again in its next round.
    static CLAIM_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

    pub fn router(app: &AppState) -> Router {
        let svc = EventDelivery::new(&app.services);
        Router::new()
            .route(&format!("{PREFIX}{CLAIM}"), post(claim))
            .route(&format!("{PREFIX}{START}"), post(start))
            .route(&format!("{PREFIX}{ADDRESS}"), post(address))
            .route(&format!("{PREFIX}{DONE}"), post(done))
            // Before the body is read: nothing of a request without the credential is.
            .layer(axum::middleware::from_fn_with_state(svc.clone(), admitted))
            .with_state(svc)
    }

    /// Exactly one `Authorization: Bearer` with the credential, else `401`.
    async fn admitted(State(s): State<EventDelivery>, req: Request, next: Next) -> Response {
        let mut all = req.headers().get_all(header::AUTHORIZATION).iter();
        let bearer = match (all.next(), all.next()) {
            (Some(v), None) => v.to_str().ok().and_then(|v| v.split_once(' ')),
            _ => None,
        };
        let known = bearer
            .is_some_and(|(scheme, t)| scheme.eq_ignore_ascii_case("bearer") && s.admits(t.trim()));
        if !known {
            tracing::warn!(
                target: "ruum::security",
                event = "event_route_refused",
                "a request to the routes of event deliveries had no valid credential"
            );
            return StatusCode::UNAUTHORIZED.into_response();
        }
        next.run(req).await
    }

    fn answer<T: serde::Serialize>(what: &str, r: ruum_core::Result<T>) -> Response {
        match r {
            Ok(a) => Json(a).into_response(),
            Err(e) => {
                tracing::error!(target: "ruum::app_events", error = %e, "{what} failed");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }

    async fn claim(State(s): State<EventDelivery>, Json(q): Json<ClaimQuery>) -> Response {
        let Ok(_slot) = CLAIM_SLOTS.try_acquire() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let claimed = s.claim(q.limit).await;
        answer(
            "the claim of due events",
            claimed.map(|deliveries| ClaimAnswer { deliveries }),
        )
    }

    async fn start(State(s): State<EventDelivery>, Json(r): Json<DeliveryRef>) -> Response {
        answer("the start of a delivery", s.start(&r).await)
    }

    async fn address(State(s): State<EventDelivery>, Json(q): Json<AddressQuery>) -> Response {
        answer("the address of a delivery", s.address(&q).await)
    }

    async fn done(State(s): State<EventDelivery>, Json(d): Json<DeliveryDone>) -> Response {
        answer("the end of a delivery", s.done(&d).await)
    }
}

async fn tls_ask(State(s): State<AskState>, Query(q): Query<AskQuery>) -> StatusCode {
    let Some(domain) = q
        .domain
        .map(|d| d.trim().trim_end_matches('.').to_ascii_lowercase())
    else {
        return StatusCode::BAD_REQUEST;
    };
    // What the name must be: a content host of an existing tenant, an app host of an
    // existing app (card I-6), or a verified custom domain (card W-5).
    enum Wanted<'a> {
        Content(TenantId),
        App {
            tenant: &'a str,
            app: &'a str,
            short_id: Option<&'a str>,
        },
        CustomDomain(&'a str),
    }
    let content = domain
        .strip_suffix(&s.config.content_host)
        .and_then(|rest| rest.strip_suffix('.'));
    let wanted = if let Some(label) = content {
        // Exactly one label in front of the content host, and it is a tenant ID.
        if label.is_empty() || label.contains('.') {
            return StatusCode::NOT_FOUND;
        }
        let Some(tenant) = tenant_of_host(label) else {
            return StatusCode::NOT_FOUND;
        };
        Wanted::Content(tenant)
    } else if let Some((tenant, app, short_id)) = s
        .config
        .apps_domain
        .as_deref()
        .and_then(|apps| app_host_slugs(&domain, apps))
    {
        Wanted::App {
            tenant,
            app,
            short_id,
        }
    } else if s.config.custom_domains
        && ruum_core::apps::domains::is_valid_ascii_host(&domain)
        && !s
            .app
            .services
            .apps
            .deps()
            .config
            .custom_domains
            .is_forbidden_host(&domain)
    {
        Wanted::CustomDomain(&domain)
    } else {
        return StatusCode::NOT_FOUND;
    };
    {
        let w = s.window.lock().expect("ask window lock");
        let now = Instant::now();
        if w.allowed
            .get(&domain)
            .is_some_and(|at| now.duration_since(*at) < s.config.allowed_recheck)
        {
            return StatusCode::OK;
        }
        if w.denied
            .get(&domain)
            .is_some_and(|at| now.duration_since(*at) < s.config.denied_for)
        {
            return StatusCode::NOT_FOUND;
        }
    }
    // A bounded lookup: no free slot in a short wait means `503` (Caddy asks again at the next
    // handshake); a slow store means `404` without remembering it.
    let Ok(Ok(_permit)) = tokio::time::timeout(Duration::from_secs(1), s.lookups.acquire()).await
    else {
        tracing::warn!(
            target: "ruum::security",
            event = "tls.ask_busy",
            "too many certificate lookups at once; no certificate now"
        );
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let lookup = async {
        match wanted {
            // Only "no such tenant" is a refusal that is remembered; another error fails closed.
            Wanted::Content(tenant) => match s.app.services.tenants.find(tenant).await {
                Ok(_) => Ok(true),
                Err(e) if e.http_status() == 404 => Ok(false),
                Err(e) => Err(e),
            },
            Wanted::App {
                tenant,
                app,
                short_id,
            } => {
                s.app
                    .services
                    .apps
                    .store()
                    .app_host_known(tenant, app, short_id)
                    .await
            }
            Wanted::CustomDomain(host) => s.app.services.apps.custom_domain_tls_known(host).await,
        }
    };
    let exists = match tokio::time::timeout(ASK_LOOKUP_TIMEOUT, lookup).await {
        Ok(Ok(exists)) => exists,
        // An error or a timeout fails closed: no certificate, and nothing remembered.
        Ok(Err(_)) | Err(_) => return StatusCode::NOT_FOUND,
    };
    let mut w = s.window.lock().expect("ask window lock");
    let now = Instant::now();
    if !exists {
        w.deny(domain, now, s.config.denied_for);
        return StatusCode::NOT_FOUND;
    }
    // Allowed before (and still there): confirmed again, without counting again.
    if let Some(at) = w.allowed.get_mut(&domain) {
        *at = now;
        return StatusCode::OK;
    }
    while w
        .recent
        .front()
        .is_some_and(|t| now.duration_since(*t) >= HOUR)
    {
        w.recent.pop_front();
    }
    if w.recent.len() >= s.config.new_hosts_per_hour {
        tracing::warn!(
            target: "ruum::security",
            event = "tls.ask_rate_limited",
            "too many new hosts in the last hour; no certificate"
        );
        return StatusCode::TOO_MANY_REQUESTS;
    }
    w.recent.push_back(now);
    w.denied.remove(&domain);
    w.allowed.insert(domain, now);
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use ruum_core::identity::VerifiedLogin;
    use tower::ServiceExt;

    async fn ask(app: &Router, domain: &str) -> StatusCode {
        let uri = format!("/internal/tls-ask?domain={domain}");
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    /// A new user through the fake sign-in; their personal tenant exists.
    async fn tenant(state: &AppState, email: &str) -> ruum_core::TenantId {
        let user = state
            .services
            .identity
            .upsert_from_login(&VerifiedLogin {
                issuer: "https://issuer.example".into(),
                subject: email.into(),
                email: Some(email.into()),
                email_verified: true,
                name: None,
                id_token: None,
            })
            .await
            .unwrap();
        state
            .services
            .tenants
            .find(user.home_tenant_id)
            .await
            .unwrap();
        user.home_tenant_id
    }

    #[tokio::test]
    async fn only_existing_tenant_hosts_get_a_certificate() {
        let (_, _, state) = crate::routes::auth::tests::app();
        let t = tenant(&state, "owner@example.test").await;
        let app = router(
            state,
            TlsAskConfig::for_content_url("https://content.staging.ruumapps.net", 20),
        );
        let host = format!("{t}.content.staging.ruumapps.net");
        assert_eq!(ask(&app, &host).await, StatusCode::OK);
        assert_eq!(ask(&app, &host.to_uppercase()).await, StatusCode::OK);
        assert_eq!(ask(&app, &format!("{host}.")).await, StatusCode::OK);
        let unknown = format!("{}.content.staging.ruumapps.net", uuid::Uuid::now_v7());
        assert_eq!(ask(&app, &unknown).await, StatusCode::NOT_FOUND);
        for bad in [
            "content.staging.ruumapps.net",
            "x.content.staging.ruumapps.net",
            "staging.ruum.space",
            "evil.example",
            &format!("a.{t}.content.staging.ruumapps.net"),
            &format!("{t}.content.staging.ruumapps.net.evil.example"),
            &format!("{t}content.staging.ruumapps.net"),
        ] {
            assert_eq!(ask(&app, bad).await, StatusCode::NOT_FOUND, "{bad}");
        }
        let req = Request::builder()
            .uri("/internal/tls-ask")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }

    /// Card RT-SEC (backlog T-275): with a listener of its own, `peer/tenant` (the route without
    /// a token) is not on the internal listener that the edge and the gateway reach, and its own
    /// listener serves nothing else.
    #[tokio::test]
    async fn peer_tenant_has_a_listener_of_its_own() {
        let state = AppState::in_memory();
        let post = |app: &Router, path: &str| {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/internal/runtime/v1{path}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"peer":"10.0.0.7"}"#))
                .unwrap();
            let app = app.clone();
            async move { app.oneshot(req).await.unwrap().status() }
        };
        let config = || TlsAskConfig::for_content_url("https://content.staging.ruumapps.net", 20);
        // Without the setting: every route on the internal listener (the dev stack, as before).
        let all = router(state.clone(), config());
        assert_eq!(post(&all, "/peer/tenant").await, StatusCode::OK);
        // With it: not on the internal listener; its other routes stay.
        let internal = router_without_peer_tenant(state.clone(), config());
        assert_eq!(post(&internal, "/peer/tenant").await, StatusCode::NOT_FOUND);
        assert_ne!(
            post(&internal, "/peer").await,
            StatusCode::NOT_FOUND,
            "the peer route (with a token) stays"
        );
        let req = Request::builder()
            .uri("/internal/tls-ask")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            internal.clone().oneshot(req).await.unwrap().status(),
            StatusCode::BAD_REQUEST,
            "the ask route stays"
        );
        // Its own listener: that route only.
        let own = peer_tenant_router(state);
        assert_eq!(post(&own, "/peer/tenant").await, StatusCode::OK);
        for path in ["/peer", "/principal", "/exchange", "/holders"] {
            assert_eq!(post(&own, path).await, StatusCode::NOT_FOUND, "{path}");
        }
        let req = Request::builder()
            .uri("/internal/tls-ask?domain=x.example")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            own.clone().oneshot(req).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let req = Request::builder()
            .method("POST")
            .uri("/internal/gateway/v1/upstream")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(
            own.oneshot(req).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }

    /// A deployment row of `app` for the tests of app hosts.
    fn app_deployment(
        app: ruum_core::NodeId,
        environment: ruum_core::apps::store::Environment,
        state: ruum_core::apps::store::DeploymentState,
        short_id: &str,
    ) -> ruum_core::apps::store::NewDeployment {
        use ruum_core::apps::store::{Archive, DeploymentSource, NewDeployment};
        NewDeployment {
            image_digest: None,
            id: uuid::Uuid::now_v7(),
            app_node_id: app,
            environment,
            state,
            short_id: short_id.into(),
            label: None,
            draft: None,
            new_chunks: Vec::new(),
            source: DeploymentSource {
                kind: "file".into(),
                node_id: Some(ruum_core::NodeId::new()),
                version_id: Some(ruum_core::VersionId::new()),
                files: None,
            },
            archive: Archive {
                content_hash: [7; 32],
                size: 10,
                chunks: vec![1, 2, 3],
            },
            manifest: Some(serde_json::json!({ "runtime": "static" })),
            stages: serde_json::json!([]),
            migrations: serde_json::json!([]),
            published_from: None,
            expires_at: None,
        }
    }

    struct AppHosts {
        state: AppState,
        ctx: ruum_core::Context,
        /// The live app `plants` of tenant slug `garden`.
        plants: ruum_core::NodeId,
        /// The ready preview `ab12cd34` of `plants`.
        preview: uuid::Uuid,
    }

    /// Tenant `garden` with the published app `plants` (preview `ab12cd34--plants`), the app
    /// `seeds` that was never published (its preview `cd34ef56--seeds`), and tenant `orchard`.
    async fn app_hosts() -> AppHosts {
        use ruum_core::apps::settings::AppSettings;
        use ruum_core::apps::store::{DeploymentState, Environment, NewApp, Release, ReleaseKind};
        let (_, _, state) = crate::routes::auth::tests::app();
        let t = tenant(&state, "apps@example.test").await;
        let other = tenant(&state, "other@example.test").await;
        let store = state.services.apps.store().clone();
        store
            .ensure_tenant_settings(t, &["garden".into()])
            .await
            .unwrap();
        store
            .ensure_tenant_settings(other, &["orchard".into()])
            .await
            .unwrap();
        let ctx = ruum_core::Context {
            tenant: t,
            actor: ruum_core::Actor::user(ruum_core::UserId::new()),
            scope: None,
            idempotency_key: None,
        };
        let (plants, seeds) = (ruum_core::NodeId::new(), ruum_core::NodeId::new());
        for (node, slug) in [(plants, "plants"), (seeds, "seeds")] {
            store
                .insert_app(
                    &ctx,
                    NewApp {
                        node_id: node,
                        slug: slug.into(),
                        settings: AppSettings::default(),
                    },
                )
                .await
                .unwrap()
                .unwrap();
        }
        store
            .release(
                &ctx,
                app_deployment(plants, Environment::Live, DeploymentState::Live, "live0001"),
                Release {
                    kind: ReleaseKind::Publish,
                    expected_live: None,
                    restored_from: None,
                    rollback_of: None,
                    approval_id: None,
                    migrations_applied: 0,
                    rollback: None,
                },
            )
            .await
            .unwrap();
        let preview = store
            .insert_deployment(
                &ctx,
                app_deployment(
                    plants,
                    Environment::Preview,
                    DeploymentState::Ready,
                    "ab12cd34",
                ),
            )
            .await
            .unwrap()
            .id;
        store
            .insert_deployment(
                &ctx,
                app_deployment(
                    seeds,
                    Environment::Preview,
                    DeploymentState::Ready,
                    "cd34ef56",
                ),
            )
            .await
            .unwrap();
        AppHosts {
            state,
            ctx,
            plants,
            preview,
        }
    }

    /// Card I-6: an app host gets a certificate only when it can serve: the live host of an app
    /// with a live deployment, or the preview host of that app's preview with that short ID
    /// (review of I-6 1: any short ID in front of a known app got one before). The labels follow
    /// the gateway's host rules. Without an apps domain no app host does.
    #[tokio::test]
    async fn only_hosts_of_existing_apps_get_a_certificate() {
        let AppHosts { state, .. } = app_hosts().await;
        let config = TlsAskConfig::for_content_url("https://content.staging.ruumapps.net", 20);
        let without = router(state.clone(), config.clone());
        assert_eq!(
            ask(&without, "plants.garden.apps.staging.ruumapps.net").await,
            StatusCode::NOT_FOUND,
            "no apps domain: no app host"
        );
        let app = router(
            state,
            config.with_apps_domain(".Apps.Staging.RuumApps.net."),
        );
        for good in [
            "plants.garden.apps.staging.ruumapps.net",
            "PLANTS.Garden.apps.staging.ruumapps.net.",
            "ab12cd34--plants.garden.apps.staging.ruumapps.net",
            "cd34ef56--seeds.garden.apps.staging.ruumapps.net",
        ] {
            assert_eq!(ask(&app, good).await, StatusCode::OK, "{good}");
        }
        for bad in [
            // A made-up short ID, another app's short ID, the live deployment's short ID.
            "zz99zz99--plants.garden.apps.staging.ruumapps.net",
            "cd34ef56--plants.garden.apps.staging.ruumapps.net",
            "live0001--plants.garden.apps.staging.ruumapps.net",
            // An app that was never published (its live host serves nothing).
            "seeds.garden.apps.staging.ruumapps.net",
            // Another tenant's slug, an unknown app, an unknown tenant.
            "plants.orchard.apps.staging.ruumapps.net",
            "ab12cd34--plants.orchard.apps.staging.ruumapps.net",
            "weeds.garden.apps.staging.ruumapps.net",
            "plants.nobody.apps.staging.ruumapps.net",
            // Label count, the domain itself, a bad short ID, reserved and malformed slugs.
            "garden.apps.staging.ruumapps.net",
            "x.plants.garden.apps.staging.ruumapps.net",
            "apps.staging.ruumapps.net",
            "ab12cd3--plants.garden.apps.staging.ruumapps.net",
            "AB12CD34X--plants.garden.apps.staging.ruumapps.net",
            "plants.www.apps.staging.ruumapps.net",
            "plants.garden.apps.staging.ruumapps.net.evil.example",
            "plants.gardenapps.staging.ruumapps.net",
        ] {
            assert_eq!(ask(&app, bad).await, StatusCode::NOT_FOUND, "{bad}");
        }
    }

    /// Review of I-6 (Kimi 2 and 3): an allowed name is checked again after the recheck time,
    /// so an ended preview loses it; a refused name is answered from memory for a while, so a
    /// repeated made-up name does not reach the store again.
    #[tokio::test]
    async fn allowed_names_are_checked_again_and_refused_names_are_remembered() {
        use ruum_core::apps::store::DeploymentState;
        let AppHosts {
            state,
            ctx,
            plants,
            preview,
        } = app_hosts().await;
        let store = state.services.apps.store().clone();
        let mut config = TlsAskConfig::for_content_url("https://content.staging.ruumapps.net", 20)
            .with_apps_domain("apps.staging.ruumapps.net");
        config.allowed_recheck = Duration::ZERO;
        let app = router(state.clone(), config.clone());
        let host = "ab12cd34--plants.garden.apps.staging.ruumapps.net";
        assert_eq!(ask(&app, host).await, StatusCode::OK);
        assert_eq!(
            ask(&app, host).await,
            StatusCode::OK,
            "still there: allowed"
        );
        assert!(
            store
                .set_deployment_state(ctx.tenant, preview, DeploymentState::Expired)
                .await
                .unwrap()
        );
        assert_eq!(ask(&app, host).await, StatusCode::NOT_FOUND, "expired");
        // The default recheck time keeps the answer for a while.
        let cached = router(
            state.clone(),
            TlsAskConfig::for_content_url("https://content.staging.ruumapps.net", 20)
                .with_apps_domain("apps.staging.ruumapps.net"),
        );
        let live = "plants.garden.apps.staging.ruumapps.net";
        assert_eq!(ask(&cached, live).await, StatusCode::OK);
        // A refused name: remembered for `denied_for`, then asked again.
        let fresh = "fe12dc34--plants.garden.apps.staging.ruumapps.net";
        assert_eq!(ask(&cached, fresh).await, StatusCode::NOT_FOUND);
        store
            .insert_deployment(
                &ctx,
                app_deployment(
                    plants,
                    ruum_core::apps::store::Environment::Preview,
                    DeploymentState::Pending,
                    "fe12dc34",
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            ask(&cached, fresh).await,
            StatusCode::NOT_FOUND,
            "refused a moment ago: not asked again"
        );
        config.denied_for = Duration::ZERO;
        let uncached = router(state, config);
        assert_eq!(
            ask(&uncached, fresh).await,
            StatusCode::OK,
            "a fresh preview"
        );
    }

    #[tokio::test]
    async fn new_hosts_are_rate_limited_and_known_hosts_are_not() {
        let (_, _, state) = crate::routes::auth::tests::app();
        let a = tenant(&state, "a@example.test").await;
        let b = tenant(&state, "b@example.test").await;
        let app = router(
            state,
            TlsAskConfig::for_content_url("https://content.staging.ruumapps.net/", 1),
        );
        let ha = format!("{a}.content.staging.ruumapps.net");
        let hb = format!("{b}.content.staging.ruumapps.net");
        assert_eq!(ask(&app, &ha).await, StatusCode::OK);
        assert_eq!(ask(&app, &hb).await, StatusCode::TOO_MANY_REQUESTS);
        // The host allowed before stays allowed.
        assert_eq!(ask(&app, &ha).await, StatusCode::OK);
    }

    /// The `upstream` route of the gateway (card G-1b).
    mod upstream_route {
        use super::*;
        use ruum_core::actor::{Actor, Context};
        use ruum_core::apps::sandboxes::{Locator, SandboxDirectory, Upstream};
        use ruum_core::apps::store::{
            Archive, DeploymentSource, DeploymentState, Environment, NewDeployment,
        };
        use ruum_core::identity::app_sign_in::AppEnv;
        use ruum_core::identity::app_sign_in::wire::{PREFIX, UpstreamAnswer, UpstreamQuery};
        use ruum_core::nodes::OnConflict;
        use ruum_core::runtime::{
            ImageRef, InstanceStatus, Limits, MemoryDriver, MemoryRegistry, MemoryUsage, OciDigest,
            RuntimeDriver, SecretValue, ServiceSpec, WorkloadIdentity, WorkloadKind, WorkloadSpec,
        };
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Seed {
            query: UpstreamQuery,
            other_tenant: ruum_core::TenantId,
        }

        async fn seed(state: &AppState, runtime: &str) -> Seed {
            let owner = state
                .services
                .identity
                .upsert_from_login(&VerifiedLogin {
                    issuer: "https://issuer.example".into(),
                    subject: format!("g1b-{}", uuid::Uuid::now_v7()),
                    email: Some(format!("g1b-{}@example.test", uuid::Uuid::now_v7())),
                    email_verified: true,
                    name: None,
                    id_token: None,
                })
                .await
                .unwrap();
            let run = uuid::Uuid::now_v7().simple().to_string();
            let slug = format!("g1b{}", &run[run.len() - 10..]);
            let team = state
                .services
                .tenants
                .create_team(&Actor::user(owner.id), slug.clone())
                .await
                .unwrap();
            let store = state.services.apps.store();
            store
                .ensure_tenant_settings(team.id, &[slug])
                .await
                .unwrap();
            let ctx = Context {
                tenant: team.id,
                actor: Actor::user(owner.id),
                scope: None,
                idempotency_key: None,
            };
            let app = state
                .services
                .apps
                .create(
                    &ctx,
                    ruum_core::apps::CreateApp {
                        reuse_retired_address: false,
                        parent_id: team.root_node_id,
                        name: "garden".into(),
                        settings: None,
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value;
            let id = uuid::Uuid::now_v7();
            store
                .insert_deployment(
                    &ctx,
                    NewDeployment {
                        image_digest: None,
                        id,
                        app_node_id: app.node.id,
                        environment: Environment::Preview,
                        state: DeploymentState::Ready,
                        short_id: ruum_core::apps::slugs::short_id(),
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
                            content_hash: [7u8; 32],
                            size: 1,
                            chunks: Vec::new(),
                        },
                        manifest: Some(serde_json::json!({ "runtime": runtime, "start": "x" })),
                        stages: serde_json::json!([]),
                        migrations: serde_json::json!([]),
                        published_from: None,
                        expires_at: None,
                    },
                )
                .await
                .unwrap();
            Seed {
                query: UpstreamQuery {
                    tenant_id: team.id,
                    app_id: app.node.id,
                    deployment_id: id,
                    environment: AppEnv::Preview,
                },
                // The owner's personal tenant: a real tenant that does not own the app.
                other_tenant: owner.home_tenant_id,
            }
        }

        async fn ask(app: &Router, q: &UpstreamQuery) -> (StatusCode, Option<UpstreamAnswer>) {
            let req = Request::builder()
                .method("POST")
                .uri(format!("{PREFIX}/upstream"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(q).unwrap()))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let body = http_body_util::BodyExt::collect(resp.into_body())
                .await
                .unwrap()
                .to_bytes();
            (status, serde_json::from_slice(&body).ok())
        }

        fn routes(state: AppState) -> Router {
            router(
                state,
                TlsAskConfig::for_content_url("https://content.example.test", 20),
            )
        }

        /// `state` with one hard cap (card I-8): 10 requests a month, for the previews or for
        /// the space. The caps are checked now.
        async fn capped(state: &AppState, space: bool) -> AppState {
            use ruum_core::usage::caps::{MeterCaps, UsageCaps};
            use ruum_core::usage::{UsageParts, UsageService};
            let at = MeterCaps {
                requests: Some(10),
                ..MeterCaps::OFF
            };
            let caps = UsageCaps {
                previews: at,
                space: if space { at } else { MeterCaps::OFF },
            };
            let parts = UsageParts::new(state.services.usage.store().clone());
            let usage = UsageService::new(parts, state.services.apps.clone());
            let usage = usage.with_caps(move |_| caps);
            usage.enforce(ruum_core::now()).await.unwrap();
            let mut state = state.clone();
            state.services.usage = std::sync::Arc::new(usage);
            state
        }

        /// Makes the seeded app live and sends the core a gateway's report of `requests`
        /// requests of it.
        async fn report_requests(state: &AppState, q: &UpstreamQuery, requests: u64) {
            use ruum_core::identity::app_sign_in::wire::{
                GatewayMetricSample, GatewayMetricsReport,
            };
            let store = state.services.apps.store();
            let page = store
                .list_deployments(q.tenant_id, q.app_id, None, Default::default())
                .await
                .unwrap();
            let seeded = page.items.into_iter().next().unwrap();
            let id = uuid::Uuid::now_v7();
            let ctx = Context {
                tenant: q.tenant_id,
                actor: seeded.created_by,
                scope: None,
                idempotency_key: None,
            };
            // It has an API for partners, for the questions about their keys.
            let mut manifest = seeded.manifest.unwrap();
            manifest["apis"] = serde_json::json!({ "orders": {
                "visibility": "external",
                "protocol": "http",
                "audience": ["partners"],
                "scopes": ["orders.read"],
            } });
            let live = NewDeployment {
                image_digest: None,
                id,
                app_node_id: q.app_id,
                environment: Environment::Live,
                state: DeploymentState::Live,
                short_id: ruum_core::apps::slugs::short_id(),
                label: None,
                draft: None,
                new_chunks: Vec::new(),
                source: seeded.source,
                archive: seeded.archive,
                manifest: Some(manifest),
                stages: serde_json::json!([]),
                migrations: serde_json::json!([]),
                published_from: None,
                expires_at: None,
            };
            store.insert_deployment(&ctx, live).await.unwrap();
            let report = GatewayMetricsReport {
                gateway_id: uuid::Uuid::now_v7(),
                samples: vec![GatewayMetricSample {
                    tenant_id: q.tenant_id,
                    app_id: q.app_id,
                    deployment_id: id,
                    slot_at: ruum_core::now(),
                    requests,
                    upstream_5xx: 0,
                    gateway_5xx: 0,
                    sources: 0,
                    error_sources: 0,
                    anonymous: true,
                    anonymous_error: false,
                    people: 0,
                    error_people: 0,
                }],
            };
            const TOKEN: &str = "gw-i8-test-token-0123456789abcdef";
            let send = async |auth: &[&str]| {
                let mut req = Request::builder()
                    .method("POST")
                    .uri(format!("{PREFIX}/metrics"))
                    .header("content-type", "application/json");
                for a in auth {
                    req = req.header("authorization", *a);
                }
                let req = req
                    .body(Body::from(serde_json::to_vec(&report).unwrap()))
                    .unwrap();
                routes(state.clone()).oneshot(req).await.unwrap().status()
            };
            let (good, other) = (format!("Bearer {TOKEN}"), format!("Bearer {TOKEN}x"));
            let (good, other) = (good.as_str(), other.as_str());
            // A core without the credential takes no report; with it, only the gateway's. A
            // refused report changes neither the usage nor the counts of the rollback (I8-01).
            assert_eq!(send(&[good]).await, StatusCode::UNAUTHORIZED);
            let auth = ruum_core::telemetry::source::BrowserSourceAuthenticator::with_token(
                ruum_core::runtime::SecretValue::new(TOKEN),
            );
            state
                .services
                .telemetry
                .set_browser_auth(std::sync::Arc::new(auth));
            for bad in [&[][..], &[other], &[TOKEN], &[good, good]] {
                assert_eq!(send(bad).await, StatusCode::UNAUTHORIZED, "{bad:?}");
            }
            state.services.usage.flush().await;
            let used = state.services.usage.app_usage(q.tenant_id).await.unwrap();
            assert_eq!(used.requests, 0);
            let hour = time::Duration::hours(1);
            let (from, to) = (ruum_core::now() - hour, ruum_core::now() + hour);
            let counts = store
                .gateway_metric_totals(q.tenant_id, q.app_id, id, from, to)
                .await
                .unwrap();
            assert_eq!(counts.requests, 0);
            // The report comes twice (its answer was lost).
            for _ in 0..2 {
                assert_eq!(send(&[good]).await, StatusCode::NO_CONTENT);
            }
            state.services.usage.flush().await;
        }

        /// The gateway's report reaches the request meter. A usage cap (card I-8) answers
        /// `over_limit` before anything starts, for the stopped environment only.
        #[tokio::test]
        async fn a_usage_cap_stops_the_upstream() {
            let state = AppState::in_memory();
            let q = seed(&state, "node22").await.query;
            report_requests(&state, &q, 10).await;
            let usage = &state.services.usage;
            assert_eq!(usage.app_usage(q.tenant_id).await.unwrap().requests, 10);
            let over = (StatusCode::OK, Some(UpstreamAnswer::OverLimit));
            let open = (StatusCode::OK, Some(UpstreamAnswer::NotRunning));
            let live = UpstreamQuery {
                environment: AppEnv::Live,
                ..q.clone()
            };
            let app = routes(capped(&state, false).await);
            assert_eq!(ask(&app, &q).await, over);
            // The live environment goes on (here: no directory).
            assert_eq!(ask(&app, &live).await, open);
            let app = routes(capped(&state, true).await);
            assert_eq!(ask(&app, &live).await, over);
        }

        /// Card LR-2: a report ends in its time, however long its items take, and an item that hangs
        /// or fails does not hold up the others.
        #[tokio::test]
        async fn an_activity_report_ends_in_its_time() {
            use std::sync::atomic::AtomicUsize;
            use std::time::Duration;
            let ms = Duration::from_millis;
            let looked = AtomicUsize::new(0);
            // Every third item hangs, and every third one fails.
            let looked = &looked;
            let look = |i: usize| async move {
                looked.fetch_add(1, Ordering::SeqCst);
                match i % 3 {
                    0 => std::future::pending().await,
                    1 => Err(ruum_core::Error::Internal("test".into())),
                    _ => Ok(()),
                }
            };
            assert!(!gateway::all_within((0..30).map(look), ms(50), Duration::from_secs(60)).await);
            assert_eq!(looked.swap(0, Ordering::SeqCst), 30);
            // 500 hanging items would take 63 times 50 ms.
            let t = std::time::Instant::now();
            let hang = (0..500).map(|i| look(i * 3));
            assert!(!gateway::all_within(hang, ms(50), ms(300)).await);
            assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
            assert!(looked.swap(0, Ordering::SeqCst) < 100);
            let good = [2, 5, 8].into_iter().map(look);
            assert!(gateway::all_within(good, ms(50), Duration::from_secs(60)).await);
        }

        /// Card LR-2: the reports of open connections. Only the gateway's credential counts, and
        /// the limits hold. A report keeps the running instance awake, but not in a space that a
        /// usage cap stops.
        #[tokio::test]
        async fn the_activity_route_keeps_a_running_app_awake() {
            use ruum_core::identity::app_sign_in::wire::{
                ActivityItem, GatewayActivityReport, MAX_ACTIVITY_AGE_SECS, MAX_ACTIVITY_ITEMS,
                MAX_ACTIVITY_REPORT_BYTES,
            };
            use ruum_core::runtime::InstanceState;
            const TOKEN: &str = "gw-lr2-test-token-0123456789abcdef";
            const IDLE: std::time::Duration = std::time::Duration::from_millis(800);
            let send = async |state: &AppState, token: &str, body: Vec<u8>| {
                let req = Request::builder()
                    .method("POST")
                    .uri(format!("{PREFIX}/activity"))
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(body))
                    .unwrap();
                routes(state.clone()).oneshot(req).await.unwrap().status()
            };
            let report = |q: &UpstreamQuery, age_secs: u64, n: usize| {
                let item = ActivityItem {
                    of: q.clone(),
                    age_secs,
                };
                serde_json::to_vec(&GatewayActivityReport {
                    items: vec![item; n],
                })
                .unwrap()
            };
            let state = AppState::in_memory();
            let q = seed(&state, "node22").await.query;
            // For the cap of the last part; it also sets a credential.
            report_requests(&state, &q, 10).await;
            let auth = ruum_core::telemetry::source::BrowserSourceAuthenticator::with_token(
                SecretValue::new(TOKEN),
            );
            state.services.telemetry.set_browser_auth(Arc::new(auth));
            // Without a directory there is nothing to do.
            assert_eq!(
                send(&state, TOKEN, report(&q, 0, 1)).await,
                StatusCode::NO_CONTENT
            );
            let registry = MemoryRegistry::new();
            let driver = Arc::new(MemoryDriver::new(
                registry.clone(),
                Arc::new(MemoryUsage::new()),
            ));
            let identity = WorkloadIdentity {
                tenant: q.tenant_id,
                app: q.app_id,
                deployment: q.deployment_id,
                environment: ruum_core::runtime::Environment::Preview,
            };
            let digest = OciDigest::of(b"lr2 route image");
            registry.push(&identity, &digest);
            let spec = move || WorkloadSpec {
                identity,
                kind: WorkloadKind::Service(ServiceSpec {
                    port: 3000,
                    health: None,
                    idle_timeout: Some(IDLE),
                }),
                image: ImageRef::Oci(digest.clone()),
                command: Vec::new(),
                env: Vec::new(),
                previous_secrets: Vec::new(),
                workload_token: SecretValue::new("lr2-route-token"),
                limits: Limits {
                    cpu_millis: 100,
                    memory_bytes: 1 << 26,
                    disk_bytes: 1 << 26,
                },
                routes: Vec::new(),
                egress_allow: None,
            };
            let with_directory = |mut state: AppState| {
                let locator: Locator = Arc::new(|_: &InstanceStatus| None);
                let gate = state.services.run_gate();
                let dir = SandboxDirectory::new(gate, driver.clone(), locator);
                state.services.sandboxes = Some(Arc::new(dir));
                state
            };
            let state = with_directory(state);
            // Sends `body` for two idle times and gives the state of a new instance after that.
            let after = async |state: &AppState, token: &str, body: Vec<u8>, want: StatusCode| {
                let id = driver.start(spec()).await.unwrap().id;
                let dir = state.services.sandboxes.clone().unwrap();
                dir.register(q.tenant_id, id).await.unwrap();
                for _ in 0..16 {
                    tokio::time::sleep(IDLE / 8).await;
                    assert_eq!(send(state, token, body.clone()).await, want);
                }
                driver.status(q.tenant_id, id).await.unwrap().state
            };
            let ok = StatusCode::NO_CONTENT;
            let awake = InstanceState::Running;
            let asleep = InstanceState::ScaledToZero;
            assert_eq!(after(&state, TOKEN, report(&q, 0, 1), ok).await, awake);
            // The oldest age that counts, and the same deployment as often as a report may hold.
            let most = report(&q, MAX_ACTIVITY_AGE_SECS, MAX_ACTIVITY_ITEMS);
            assert_eq!(after(&state, TOKEN, most, ok).await, awake);
            for (token, body, want) in [
                ("another", report(&q, 0, 1), StatusCode::UNAUTHORIZED),
                ("", report(&q, 0, 1), StatusCode::UNAUTHORIZED),
                (TOKEN, report(&q, MAX_ACTIVITY_AGE_SECS + 1, 1), ok),
                (
                    TOKEN,
                    report(&q, 0, MAX_ACTIVITY_ITEMS + 1),
                    StatusCode::BAD_REQUEST,
                ),
                (TOKEN, b"{}".to_vec(), StatusCode::BAD_REQUEST),
                (
                    TOKEN,
                    vec![b' '; MAX_ACTIVITY_REPORT_BYTES + 1],
                    StatusCode::PAYLOAD_TOO_LARGE,
                ),
            ] {
                assert_eq!(after(&state, token, body, want).await, asleep, "{want}");
            }
            let stopped = with_directory(capped(&state, false).await);
            assert_eq!(after(&stopped, TOKEN, report(&q, 0, 1), ok).await, asleep);
        }

        /// In a space over its cap, no new preview starts, and nothing goes live.
        #[tokio::test]
        async fn a_usage_cap_stops_deployments() {
            use crate::auth::{JsonBody, RequestContext};
            use crate::routes::apps::deployments;
            use axum::extract::Path;
            use ruum_core::apps::deployments::{CreateDeployment, SourceRequest};
            let state = AppState::in_memory();
            let q = seed(&state, "static").await.query;
            report_requests(&state, &q, 10).await;
            let store = state.services.apps.store();
            let row = store.get_app(q.tenant_id, q.app_id).await.unwrap().unwrap();
            let live = row.live_deployment_id.unwrap();
            let live = store.get_deployment(q.tenant_id, q.app_id, live).await;
            let live = live.unwrap().unwrap();
            let who = std::cell::Cell::new(live.created_by);
            let ctx = || {
                RequestContext(Context {
                    tenant: q.tenant_id,
                    actor: who.get(),
                    scope: None,
                    idempotency_key: None,
                })
            };
            let app = q.app_id.0;
            // Whether the cap refuses create, publish and restore.
            let refused = async |state: &AppState| {
                let body = CreateDeployment {
                    source: SourceRequest {
                        kind: "file".into(),
                        node_id: ruum_core::NodeId::new(),
                        version_id: None,
                    },
                    label: None,
                    draft: None,
                };
                let st = || State(state.clone());
                let create =
                    deployments::create_app_deployment(st(), ctx(), Ok(Path(app)), JsonBody(body))
                        .await
                        .err();
                let ids = Path((app, uuid::Uuid::now_v7()));
                let publish = deployments::publish_app_deployment(
                    st(),
                    ctx(),
                    Ok(ids),
                    axum::body::Bytes::new(),
                )
                .await
                .err();
                let ids = Path((app, live.version_id.unwrap().0));
                let restore = crate::routes::versions::restore_version(st(), ctx(), Ok(ids))
                    .await
                    .err();
                [create, publish, restore].map(|e| {
                    let r = e.map(axum::response::IntoResponse::into_response);
                    r.is_some_and(|r: axum::response::Response| r.status() == StatusCode::FORBIDDEN)
                })
            };
            assert_eq!(refused(&state).await, [false, false, false]);
            let previews = capped(&state, false).await;
            assert_eq!(refused(&previews).await, [true, false, false]);
            let space = capped(&state, true).await;
            assert_eq!(refused(&space).await, [true, true, true]);
            // Card PROVSAFE: who may not deploy the app does not learn of the cap.
            who.set(ruum_core::actor::Actor::user(ruum_core::UserId::new()));
            assert_eq!(refused(&space).await, [false, false, false]);
        }

        #[tokio::test]
        async fn without_a_directory_the_answer_is_not_running() {
            let state = AppState::in_memory();
            let s = seed(&state, "node22").await;
            let app = routes(state);
            assert_eq!(
                ask(&app, &s.query).await,
                (StatusCode::OK, Some(UpstreamAnswer::NotRunning))
            );
        }

        #[tokio::test]
        async fn the_answer_comes_from_the_cores_record() {
            let mut state = AppState::in_memory();
            let s = seed(&state, "node22").await;
            let q = s.query.clone();
            let registry = MemoryRegistry::new();
            let driver = Arc::new(MemoryDriver::new(
                registry.clone(),
                Arc::new(MemoryUsage::new()),
            ));
            let identity = WorkloadIdentity {
                tenant: q.tenant_id,
                app: q.app_id,
                deployment: q.deployment_id,
                environment: ruum_core::runtime::Environment::Preview,
            };
            let digest = OciDigest::of(b"g1b route image");
            registry.push(&identity, &digest);
            let st = driver
                .start(WorkloadSpec {
                    identity,
                    kind: WorkloadKind::Service(ServiceSpec {
                        port: 3000,
                        health: None,
                        idle_timeout: None,
                    }),
                    image: ImageRef::Oci(digest),
                    command: Vec::new(),
                    env: Vec::new(),
                    previous_secrets: Vec::new(),
                    workload_token: SecretValue::new("g1b-route-token"),
                    limits: Limits {
                        cpu_millis: 100,
                        memory_bytes: 1 << 26,
                        disk_bytes: 1 << 26,
                    },
                    routes: Vec::new(),
                    egress_allow: None,
                })
                .await
                .unwrap();
            // The locator notes whether it runs inside the request's freshness scope.
            let in_request = Arc::new(AtomicBool::new(false));
            let seen = in_request.clone();
            let locator: Locator = Arc::new(move |_st: &InstanceStatus| {
                seen.store(ruum_core::authz::in_request(), Ordering::SeqCst);
                Some(Upstream {
                    host: "10.89.0.7".into(),
                    port: 3000,
                })
            });
            let dir = SandboxDirectory::new(state.services.run_gate(), driver, locator);
            dir.register(q.tenant_id, st.id).await.unwrap();
            state.services.sandboxes = Some(Arc::new(dir));
            let app = routes(state);
            assert_eq!(
                ask(&app, &q).await,
                (
                    StatusCode::OK,
                    Some(UpstreamAnswer::Ready {
                        url: "http://10.89.0.7:3000".into()
                    })
                )
            );
            assert!(
                in_request.load(Ordering::SeqCst),
                "the upstream route runs outside with_request_freshness"
            );
            // Another tenant, a forged deployment, the other environment: no upstream.
            for bad in [
                UpstreamQuery {
                    tenant_id: s.other_tenant,
                    ..q.clone()
                },
                UpstreamQuery {
                    deployment_id: uuid::Uuid::now_v7(),
                    ..q.clone()
                },
                UpstreamQuery {
                    environment: AppEnv::Live,
                    ..q.clone()
                },
            ] {
                assert_eq!(
                    ask(&app, &bad).await,
                    (StatusCode::OK, Some(UpstreamAnswer::NotRunning)),
                    "{bad:?}"
                );
            }
        }

        #[tokio::test]
        async fn the_deployment_route_says_whether_it_is_a_sandbox() {
            let state = AppState::in_memory();
            let node = seed(&state, "node22").await.query;
            let stat = seed(&state, "static").await.query;
            for (q, want) in [(node, true), (stat, false)] {
                let info = gateway::deployment_info(&state, q.tenant_id, q.app_id, q.deployment_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(info.sandbox, want);
            }
        }

        async fn register_preview_agent(state: &AppState, q: &UpstreamQuery) -> String {
            let dep = state
                .services
                .apps
                .store()
                .get_deployment(q.tenant_id, q.app_id, q.deployment_id)
                .await
                .unwrap()
                .unwrap();
            let owner = dep.created_by.effective_user().unwrap();
            let ctx = Context {
                tenant: q.tenant_id,
                actor: Actor::user(owner),
                scope: None,
                idempotency_key: None,
            };
            let agent = state
                .services
                .agents
                .register(
                    &ctx,
                    ruum_core::agents::NewAgent {
                        name: "preview-bot".into(),
                        description: None,
                        scope: ruum_core::agents::AgentScope {
                            subtree: None,
                            max_role: ruum_core::authz::Role::Edit,
                            expires_at: None,
                            budget: ruum_core::agents::Budget::default(),
                        },
                    },
                )
                .await
                .unwrap();
            let mut claims = ruum_core::identity::AccessClaims::new(
                state.services.tokens.as_ref(),
                ruum_core::identity::TokenType::Agent,
                agent.id.0,
                300,
            );
            claims.aud = ruum_core::identity::APPS_AGENT_AUDIENCE.into();
            claims.tid = Some(q.tenant_id);
            claims.obo = Some(owner);
            claims.agent = Some(agent.id);
            state.services.tokens.issue(&claims).unwrap()
        }

        #[tokio::test]
        async fn trashed_app_is_refused_by_deployment_upstream_and_agent() {
            use ruum_core::identity::app_sign_in::AppBinding;
            use ruum_core::identity::app_sign_in::wire::{
                AgentAnswer, AgentRequest, DeploymentQuery,
            };

            let mut state = AppState::in_memory();
            let q = seed(&state, "node22").await.query;
            let token = register_preview_agent(&state, &q).await;

            // Wire a running sandbox directory so `upstream` would answer `Ready` if not trashed.
            let registry = MemoryRegistry::new();
            let driver = Arc::new(MemoryDriver::new(
                registry.clone(),
                Arc::new(MemoryUsage::new()),
            ));
            let identity = WorkloadIdentity {
                tenant: q.tenant_id,
                app: q.app_id,
                deployment: q.deployment_id,
                environment: ruum_core::runtime::Environment::Preview,
            };
            let digest = OciDigest::of(b"trash-check-image");
            registry.push(&identity, &digest);
            let st = driver
                .start(WorkloadSpec {
                    identity,
                    kind: WorkloadKind::Service(ServiceSpec {
                        port: 3000,
                        health: None,
                        idle_timeout: None,
                    }),
                    image: ImageRef::Oci(digest),
                    command: Vec::new(),
                    env: Vec::new(),
                    previous_secrets: Vec::new(),
                    workload_token: SecretValue::new("trash-check-token"),
                    limits: Limits {
                        cpu_millis: 100,
                        memory_bytes: 1 << 26,
                        disk_bytes: 1 << 26,
                    },
                    routes: Vec::new(),
                    egress_allow: None,
                })
                .await
                .unwrap();
            let locator: Locator = Arc::new(|_| {
                Some(Upstream {
                    host: "10.89.0.8".into(),
                    port: 3000,
                })
            });
            let dir = SandboxDirectory::new(state.services.run_gate(), driver, locator);
            dir.register(q.tenant_id, st.id).await.unwrap();
            state.services.sandboxes = Some(Arc::new(dir));

            let app = routes(state.clone());
            let dep_req = || {
                Request::builder()
                    .method("POST")
                    .uri(format!("{PREFIX}/deployment"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&DeploymentQuery {
                            tenant_id: q.tenant_id,
                            app_id: q.app_id,
                            deployment_id: q.deployment_id,
                        })
                        .unwrap(),
                    ))
                    .unwrap()
            };
            let agent_req = || {
                Request::builder()
                    .method("POST")
                    .uri(format!("{PREFIX}/agent"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&AgentRequest {
                            binding: AppBinding::preview(q.tenant_id, q.app_id, q.deployment_id),
                            token: token.clone(),
                        })
                        .unwrap(),
                    ))
                    .unwrap()
            };

            // Before trashing: deployment is 200, upstream is Ready, agent is allowed.
            assert_eq!(
                app.clone().oneshot(dep_req()).await.unwrap().status(),
                StatusCode::OK
            );
            assert_eq!(
                ask(&app, &q).await,
                (
                    StatusCode::OK,
                    Some(UpstreamAnswer::Ready {
                        url: "http://10.89.0.8:3000".into(),
                    })
                )
            );
            let before_agent = app.clone().oneshot(agent_req()).await.unwrap();
            assert_eq!(before_agent.status(), StatusCode::OK);
            let before_body = http_body_util::BodyExt::collect(before_agent.into_body())
                .await
                .unwrap()
                .to_bytes();
            let before_ans: AgentAnswer = serde_json::from_slice(&before_body).unwrap();
            assert!(matches!(
                before_ans,
                AgentAnswer::Agent { allowed: true, .. }
            ));

            // Trash the app node.
            let dep = state
                .services
                .apps
                .store()
                .get_deployment(q.tenant_id, q.app_id, q.deployment_id)
                .await
                .unwrap()
                .unwrap();
            let owner_ctx = Context {
                tenant: q.tenant_id,
                actor: dep.created_by,
                scope: None,
                idempotency_key: None,
            };
            state
                .services
                .nodes
                .trash(&owner_ctx, q.app_id, None)
                .await
                .unwrap();

            // After trashing: deployment is 404, upstream is NotRunning, agent is allowed: false.
            assert_eq!(
                app.clone().oneshot(dep_req()).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                ask(&app, &q).await,
                (StatusCode::OK, Some(UpstreamAnswer::NotRunning))
            );
            let after_agent = app.clone().oneshot(agent_req()).await.unwrap();
            assert_eq!(after_agent.status(), StatusCode::OK);
            let after_body = http_body_util::BodyExt::collect(after_agent.into_body())
                .await
                .unwrap()
                .to_bytes();
            let after_ans: AgentAnswer = serde_json::from_slice(&after_body).unwrap();
            assert!(matches!(
                after_ans,
                AgentAnswer::Agent { allowed: false, .. }
            ));
        }

        /// Card TRASHSTOP: the questions of the gateway follow the one rule. An app over a usage cap
        /// stays visible (the gateway shows a status page, and a report still arrives), one that the
        /// platform stopped does not serve, and one in the trash is gone.
        #[tokio::test]
        async fn the_questions_of_the_gateway_follow_the_state_of_an_app() {
            use ruum_core::identity::app_sign_in::AppBinding;
            use ruum_core::providers::{ProviderState, ProviderStatus};
            const TOKEN: &str = "gw-trashstop-test-token-0123456789";
            let state = AppState::in_memory();
            let q = seed(&state, "node22").await.query;
            let agent = register_preview_agent(&state, &q).await;
            report_requests(&state, &q, 10).await;
            let auth = ruum_core::telemetry::source::BrowserSourceAuthenticator::with_token(
                SecretValue::new(TOKEN),
            );
            state.services.telemetry.set_browser_auth(Arc::new(auth));
            // Whether the deployment serves (`None`: it is not found), a report arrives and the
            // agent gets in.
            let ways = async |state: &AppState| {
                let post = async |path: &str, body: serde_json::Value| {
                    let req = Request::builder()
                        .method("POST")
                        .uri(format!("{PREFIX}/{path}"))
                        .header("content-type", "application/json")
                        .header("authorization", format!("Bearer {TOKEN}"))
                        .body(Body::from(body.to_string()))
                        .unwrap();
                    let resp = routes(state.clone()).oneshot(req).await.unwrap();
                    let status = resp.status();
                    let body = http_body_util::BodyExt::collect(resp.into_body());
                    let body = body.await.unwrap().to_bytes();
                    let body: Option<serde_json::Value> = serde_json::from_slice(&body).ok();
                    (status, body.unwrap_or_default())
                };
                let of = serde_json::json!({
                    "tenant_id": q.tenant_id,
                    "app_id": q.app_id,
                    "deployment_id": q.deployment_id,
                });
                let (_, info) = post("deployment", of.clone()).await;
                let (report, _) = post("reports/app", of).await;
                let binding = AppBinding::preview(q.tenant_id, q.app_id, q.deployment_id);
                let ask = serde_json::json!({ "binding": binding, "token": agent });
                let (_, admitted) = post("agent", ask).await;
                (
                    info["serving"].as_bool(),
                    report == StatusCode::OK,
                    admitted["allowed"].as_bool().unwrap(),
                )
            };
            assert_eq!(ways(&state).await, (Some(true), true, true));
            let over = capped(&state, false).await;
            assert_eq!(ways(&over).await, (Some(true), true, true));
            // Card PROVSAFE: the check of a session, a login and the check of a partner key.
            let store = state.services.apps.store();
            let dep = store.get_deployment(q.tenant_id, q.app_id, q.deployment_id);
            let owner = Context {
                tenant: q.tenant_id,
                actor: dep.await.unwrap().unwrap().created_by,
                scope: None,
                idempotency_key: None,
            };
            let user = ruum_core::actor::require_user_actor(&owner).unwrap();
            let identity = &state.services.identity;
            let (platform, cookie) = identity.create_session(user, None).await.unwrap();
            let binding = AppBinding::preview(q.tenant_id, q.app_id, q.deployment_id);
            let code = ruum_core::identity::app_sign_in::NewAppCode {
                binding,
                user,
                platform_session: platform.id,
                state: "validstatevalue12345".into(),
            };
            let code = identity.create_app_code(code).await.unwrap();
            let redeemed = identity.redeem_app_code(&binding, &code, "validstatevalue12345");
            let (_, session) = redeemed.await.unwrap().unwrap();
            let key = ruum_core::apps::apis::CreateAppApiKey {
                name: "partner".into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            };
            let key = state
                .services
                .apps
                .create_app_api_key(&owner, q.app_id, key);
            let key = key.await.unwrap().value.key.id;
            let admits = async |state: &AppState| {
                let post = async |path: &str, body: serde_json::Value| {
                    let req = Request::builder()
                        .method("POST")
                        .uri(format!("{PREFIX}/{path}"))
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap();
                    let resp = routes(state.clone()).oneshot(req).await.unwrap();
                    let body = http_body_util::BodyExt::collect(resp.into_body());
                    let body = body.await.unwrap().to_bytes();
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default()
                };
                let ask = serde_json::json!({ "binding": binding, "session": session });
                let of_session = post("session", ask).await;
                let ask = serde_json::json!({
                    "tenant_id": q.tenant_id, "app_id": q.app_id, "key_id": key,
                });
                let of_key = post("partner-key", ask).await;
                let login = Request::builder()
                    .uri(format!(
                        "/v1/auth/login?app_tenant={}&app_id={}&app_deployment={}\
                         &app_state=validstatevalue12345",
                        q.tenant_id, q.app_id, q.deployment_id
                    ))
                    .header("cookie", format!("ruum_session={cookie}"))
                    .body(Body::empty())
                    .unwrap();
                let login = crate::router(state.clone()).oneshot(login).await.unwrap();
                (
                    of_session["allowed"].as_bool().unwrap_or(false),
                    login.status() == StatusCode::OK,
                    of_key["api_open"].as_bool().unwrap(),
                )
            };
            assert_eq!(admits(&state).await, (true, true, true));
            assert_eq!(admits(&over).await, (true, true, true));

            let typed = &state.services.typed_nodes;
            let row = typed.get(q.tenant_id, q.app_id).await.unwrap().unwrap();
            let status = ProviderStatus {
                node_id: q.app_id,
                state: ProviderState::Suspended,
                generation: row.generation + 1,
                observed_version_id: None,
                reason: Some("over_quota".into()),
                message: None,
                detail: None,
                export: None,
                at: ruum_core::now(),
            };
            typed.report(q.tenant_id, &status).await.unwrap();
            assert_eq!(ways(&state).await, (Some(false), false, false));
            assert_eq!(admits(&state).await, (false, false, false));

            let nodes = &state.services.nodes;
            nodes.trash(&owner, q.app_id, None).await.unwrap();
            assert_eq!(ways(&state).await, (None, false, false));
            assert_eq!(admits(&state).await, (false, false, false));
        }

        /// The gateway passes only what this route calls foreign: a token that Ruum signed for a
        /// running app never is, of whatever kind and also after its end.
        #[tokio::test]
        async fn tokens_of_the_runtime_are_the_platforms_own() {
            use ruum_core::apps::runtime_tokens::{BindingTokenClaims, CallTicketClaims, Workload};
            use ruum_core::apps::workload_tokens::WorkloadTokenIssuer;
            use ruum_core::identity::app_sign_in::AppBinding;
            use ruum_core::identity::app_sign_in::wire::{AgentAnswer, AgentRequest};
            use ruum_core::identity::{JwtTokenIssuer, issue_user_token};
            use ruum_core::{NodeId, UserId};

            const ISSUER: &str = "https://ruum.test";
            let mut state = AppState::in_memory();
            let q = seed(&state, "node22").await.query;
            let issuer = Arc::new(WorkloadTokenIssuer::generate(ISSUER));
            state.services.workload_tokens = Some(issuer.clone());
            let app = routes(state.clone());

            let identity = WorkloadIdentity {
                tenant: q.tenant_id,
                app: q.app_id,
                deployment: q.deployment_id,
                environment: ruum_core::runtime::Environment::Live,
            };
            let w = Workload {
                tenant: q.tenant_id,
                app: q.app_id,
                principal: q.app_id.0,
                deployment: q.deployment_id,
                environment: AppEnv::Live,
            };
            let mut ended = issuer.claims(&identity);
            ended.iat -= 7200;
            ended.nbf -= 7200;
            ended.exp = ended.iat + 60;
            let of_ruum = [
                ("workload", issuer.issue(&identity)),
                ("ended workload", issuer.sign(&ended)),
                (
                    "delegated",
                    issuer.sign_delegated(&w, vec!["doc".into()], uuid::Uuid::now_v7(), None),
                ),
                (
                    "binding",
                    issuer.sign_binding_token(&BindingTokenClaims::new(
                        ISSUER,
                        &w,
                        NodeId::new(),
                        uuid::Uuid::now_v7(),
                        "orders".into(),
                        vec!["orders.read".into()],
                        None,
                        None,
                        Vec::new(),
                    )),
                ),
                (
                    "call ticket",
                    issuer.sign_call_ticket(&CallTicketClaims::new(
                        ISSUER,
                        &w,
                        NodeId::new(),
                        uuid::Uuid::now_v7(),
                        "orders".into(),
                        vec!["orders.read".into()],
                        None,
                        Vec::new(),
                    )),
                ),
            ];
            let ask_agent = async |token: String| {
                let request = Request::builder()
                    .method("POST")
                    .uri(format!("{PREFIX}/agent"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&AgentRequest {
                            binding: AppBinding::preview(q.tenant_id, q.app_id, q.deployment_id),
                            token,
                        })
                        .unwrap(),
                    ))
                    .unwrap();
                let answer = app.clone().oneshot(request).await.unwrap();
                assert_eq!(answer.status(), StatusCode::OK);
                let body = http_body_util::BodyExt::collect(answer.into_body())
                    .await
                    .unwrap()
                    .to_bytes();
                serde_json::from_slice::<AgentAnswer>(&body).unwrap()
            };
            for (kind, token) in of_ruum {
                let answer = ask_agent(token.unwrap().expose().to_string()).await;
                assert!(matches!(answer, AgentAnswer::Platform), "{kind}");
            }

            // The same algorithm with a key that is not Ruum's is the app's own.
            let other = JwtTokenIssuer::generate(ISSUER, ISSUER);
            let own = issue_user_token(&other, UserId::new(), 60).unwrap();
            assert!(matches!(ask_agent(own).await, AgentAnswer::Foreign));
        }

        #[tokio::test]
        async fn agent_answer_propagates_authz_internal_errors_as_500() {
            use ruum_core::authz::{
                Authz, ConsistencyToken, ObjectRef, Relationship, RelationshipUpdate, SubjectRef,
            };
            use ruum_core::identity::app_sign_in::AppBinding;
            use ruum_core::identity::app_sign_in::wire::AgentRequest;

            struct FailingEditAuthz {
                inner: Arc<dyn Authz>,
            }

            #[async_trait::async_trait]
            impl Authz for FailingEditAuthz {
                async fn check(
                    &self,
                    subject: &SubjectRef,
                    permission: &str,
                    object: &ObjectRef,
                    at_least: Option<&ConsistencyToken>,
                ) -> ruum_core::Result<bool> {
                    if permission == "edit" {
                        return Err(ruum_core::Error::Internal("authz unavailable".into()));
                    }
                    self.inner
                        .check(subject, permission, object, at_least)
                        .await
                }

                async fn check_bulk(
                    &self,
                    subject: &SubjectRef,
                    permission: &str,
                    objects: &[ObjectRef],
                ) -> ruum_core::Result<Vec<bool>> {
                    self.inner.check_bulk(subject, permission, objects).await
                }

                async fn write(
                    &self,
                    updates: Vec<RelationshipUpdate>,
                ) -> ruum_core::Result<ConsistencyToken> {
                    self.inner.write(updates).await
                }

                async fn read(&self, object: &ObjectRef) -> ruum_core::Result<Vec<Relationship>> {
                    self.inner.read(object).await
                }

                async fn find(
                    &self,
                    object_type: &str,
                    object_id: Option<&str>,
                    relation: &str,
                    subject: &SubjectRef,
                    limit: u32,
                ) -> ruum_core::Result<Vec<Relationship>> {
                    self.inner
                        .find(object_type, object_id, relation, subject, limit)
                        .await
                }
            }

            let mut state = AppState::in_memory();
            let q = seed(&state, "node22").await.query;
            let token = register_preview_agent(&state, &q).await;
            state.services.authz = Arc::new(FailingEditAuthz {
                inner: state.services.authz.clone(),
            });
            let app = routes(state);
            let req = Request::builder()
                .method("POST")
                .uri(format!("{PREFIX}/agent"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&AgentRequest {
                        binding: AppBinding::preview(q.tenant_id, q.app_id, q.deployment_id),
                        token,
                    })
                    .unwrap(),
                ))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    #[test]
    fn the_content_host_comes_from_the_url() {
        let c = TlsAskConfig::for_content_url("https://Content.Staging.ruumapps.net/", 5);
        assert_eq!(c.content_host, "content.staging.ruumapps.net");
    }

    /// Card W-5: `tls_ask` answers `200` for custom domains only when the switch is on and the
    /// host is verified (`pending_certificate` or `active`, not expired). `pending_dns`, `failed`,
    /// unknown hosts, and forbidden Ruum domains all get `404`.
    #[tokio::test]
    async fn only_verified_custom_domains_get_a_certificate() {
        use ruum_core::apps::domains::{CheckUpdate, NewDomain, generate_txt_token};
        let AppHosts {
            state, ctx, plants, ..
        } = app_hosts().await;
        state.services.apps.set_custom_domains_enabled(true);
        let domains = state.services.apps.domains().clone();
        let now = ruum_core::now();

        let mk = |host: &str| {
            let (tok, hash) = generate_txt_token();
            NewDomain {
                id: uuid::Uuid::now_v7(),
                app_node_id: plants,
                host: host.into(),
                txt_token_hash: hash,
                txt_token: tok,
                pending_expires_at: now + time::Duration::days(7),
                created_at: now,
            }
        };

        let pending_dns = match domains
            .insert(&ctx, mk("pending.example.ee"))
            .await
            .unwrap()
        {
            ruum_core::apps::domains::InsertOutcome::Inserted(r) => r,
            _ => panic!("insert pending_dns"),
        };
        let pending_cert = match domains.insert(&ctx, mk("cert.example.ee")).await.unwrap() {
            ruum_core::apps::domains::InsertOutcome::Inserted(r) => r,
            _ => panic!("insert pending_cert"),
        };
        domains
            .record_check(
                ctx.tenant,
                pending_cert.id,
                CheckUpdate::PendingVerified { now },
            )
            .await
            .unwrap();
        let active_dom = match domains.insert(&ctx, mk("active.example.ee")).await.unwrap() {
            ruum_core::apps::domains::InsertOutcome::Inserted(r) => r,
            _ => panic!("insert active"),
        };
        domains
            .record_check(
                ctx.tenant,
                active_dom.id,
                CheckUpdate::PendingVerified { now },
            )
            .await
            .unwrap();
        domains
            .activate_pending("active.example.ee", now)
            .await
            .unwrap();
        let _ = pending_dns;

        // Switch off in TlsAskConfig: even active custom host is refused.
        let mut off_cfg = TlsAskConfig::for_content_url("https://content.staging.ruumapps.net", 20)
            .with_apps_domain("apps.staging.ruumapps.net");
        off_cfg.denied_for = Duration::ZERO;
        let off = router(state.clone(), off_cfg.clone());
        assert_eq!(ask(&off, "active.example.ee").await, StatusCode::NOT_FOUND);
        assert_eq!(ask(&off, "cert.example.ee").await, StatusCode::NOT_FOUND);

        // Switch on: pending_certificate and active get 200; pending_dns, unknown and Ruum names get 404.
        let on = router(state.clone(), off_cfg.with_custom_domains(true));
        assert_eq!(ask(&on, "cert.example.ee").await, StatusCode::OK);
        assert_eq!(ask(&on, "ACTIVE.Example.EE.").await, StatusCode::OK);
        assert_eq!(ask(&on, "pending.example.ee").await, StatusCode::NOT_FOUND);
        assert_eq!(ask(&on, "unknown.example.ee").await, StatusCode::NOT_FOUND);
        assert_eq!(ask(&on, "evil.ruum.space").await, StatusCode::NOT_FOUND);
        assert_eq!(ask(&on, "evil.ruumapps.net").await, StatusCode::NOT_FOUND);
    }

    /// Rule 6: `GET /internal/gateway/v1/invalidations` requires the gateway's bearer token,
    /// is served only on the internal listener (not on the public router), bounds concurrent
    /// waiters, returns only IDs/kinds/hosts, and wakes immediately on commit.
    #[tokio::test]
    async fn invalidations_endpoint_auth_bounds_and_long_poll() {
        use ruum_core::gateway_invalidations::{FeedPage, NewInvalidation};
        use ruum_core::identity::app_sign_in::wire::PREFIX;

        const TOKEN: &str = "gw-feed-test-token-0123456789abcdef";
        let (services, handles) = ruum_core::Services::in_memory_with_handles();
        let state =
            AppState::new(services, crate::ApiConfig::default()).with_invalidation_waiter_limit(1);

        async fn get_inv(app: Router, uri: String, auth: Option<&str>) -> axum::response::Response {
            let mut b = Request::builder().method("GET").uri(uri);
            if let Some(a) = auth {
                b = b.header("authorization", a);
            }
            app.oneshot(b.body(Body::empty()).unwrap()).await.unwrap()
        }

        let internal = gateway::router(state.clone());
        let good = format!("Bearer {TOKEN}");

        // Without configured credential -> 401.
        assert_eq!(
            get_inv(
                internal.clone(),
                format!("{PREFIX}/invalidations?after=latest"),
                Some(&good)
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );

        // Configure gateway credential.
        let auth = ruum_core::telemetry::source::BrowserSourceAuthenticator::with_token(
            ruum_core::runtime::SecretValue::new(TOKEN),
        );
        state
            .services
            .telemetry
            .set_browser_auth(std::sync::Arc::new(auth));

        // Missing or wrong credential -> 401.
        assert_eq!(
            get_inv(
                internal.clone(),
                format!("{PREFIX}/invalidations?after=latest"),
                None
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            get_inv(
                internal.clone(),
                format!("{PREFIX}/invalidations?after=latest"),
                Some("Bearer wrong-token")
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );

        // Public platform router MUST NOT expose the internal invalidations path (404).
        let public = crate::router(state.clone());
        assert_eq!(
            get_inv(
                public,
                format!("{PREFIX}/invalidations?after=latest"),
                Some(&good)
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );

        // Valid latest cursor returns empty items.
        let resp = get_inv(
            internal.clone(),
            format!("{PREFIX}/invalidations?after=latest"),
            Some(&good),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let head: FeedPage = serde_json::from_slice(&bytes).unwrap();
        assert!(!head.resync);
        assert!(head.items.is_empty());

        // Malformed cursor -> 400.
        assert_eq!(
            get_inv(
                internal.clone(),
                format!("{PREFIX}/invalidations?after=not-a-cursor"),
                Some(&good)
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );

        // Long-poll waiter bound (limit = 1): first waiter blocks, second gets 503 with Retry-After,
        // and committing an invalidation wakes the first waiter immediately with minimal fields.
        let uri = format!("{PREFIX}/invalidations?after={}&wait=10", head.cursor);
        let first_app = internal.clone();
        let first_uri = uri.clone();
        let first_auth = good.clone();
        let first =
            tokio::spawn(async move { get_inv(first_app, first_uri, Some(&first_auth)).await });
        while state.gateway_invalidation_waiters.available_permits() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let second = get_inv(internal.clone(), uri, Some(&good)).await;
        assert_eq!(second.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            second
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .unwrap(),
            "1"
        );

        let tid = TenantId::new();
        let app_id = ruum_core::NodeId::new();
        handles
            .gateway_invalidations
            .record(NewInvalidation::domain_changed(
                tid,
                Some(app_id),
                Some("shop.example.ee"),
            ));

        let woke = tokio::time::timeout(Duration::from_secs(2), first)
            .await
            .expect("long poll must wake quickly")
            .unwrap();
        assert_eq!(woke.status(), StatusCode::OK);
        let body = axum::body::to_bytes(woke.into_body(), 64 * 1024)
            .await
            .unwrap();
        let raw_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let item_obj = raw_json["items"][0].as_object().unwrap();
        // Rule 6: only IDs, kind and host names — never emails, secrets or payloads.
        for key in item_obj.keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "kind" | "tenant_id" | "app_id" | "target_id" | "host"
                ),
                "unexpected field in invalidation wire item: {key}"
            );
        }
        let page: FeedPage = serde_json::from_slice(&body).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].kind, "domain_changed");
        assert_eq!(page.items[0].host.as_deref(), Some("shop.example.ee"));
    }
}
