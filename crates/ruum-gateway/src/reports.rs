//! The report origin and the report handoff (card G-4; `contracts/apps/gateway.openapi.yaml`
//! "The report origin", `handOffAppReport`, `createReportSession`, `previewAppReport`,
//! `createAppReport`; design 9.7; decision 0006-15 and 0006-19).
//!
//! The consent step of a report runs where app code cannot script it: the report page of the
//! platform origin (`https://ruum.space/report`; the web UI, card U-4b) with the paths under
//! `/.ruum-report/v1/` that Caddy routes to this gateway.
//!
//! - `POST /.ruum/v1/reports/open` on the **app origin** (card CONSENT-1): the press of the
//!   widget's button, a form that opens a window. Its body has the code of the page and the proofs
//!   of its traces. The answer sends the window to the report page with a sealed reference to the
//!   page ([`page_ref`]) in the fragment of the address. It sets **no cookie**: a script of the app
//!   can send this form without a press, and two windows can be open at once. A script that does
//!   so only opens the report page; the visitor sends the report there.
//! - `GET /.ruum/v1/reports/handoff?state=&page=` on the **app origin**: only a top-level navigation
//!   of a window (`Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest: document`, so neither a
//!   script of the app nor a frame can collect a code; backlog T-235). The gateway
//!   checks the visitor as for any request of the app (an app session, or a visitor of a public
//!   app), makes a one-time code bound to the app, the deployment, the session, the page and
//!   `state`, and redirects to `<platform origin>/report/callback?code=...&state=...`. `page` is
//!   the reference of the press. Without one that holds here the report has no records.
//! - `POST /.ruum-report/v1/session` on the **platform origin**: redeems the code once, within
//!   [`CODE_TTL`], only with the state cookie [`STATE_COOKIE`] that the report page set before
//!   the handoff. The code is spent on any try. Sets [`REPORT_COOKIE`] (host-only, `HttpOnly`,
//!   `SameSite=Strict`, [`SESSION_TTL`]) and answers the CSRF token that only the page holds.
//! - `GET /.ruum-report/v1/preview` and `POST /.ruum-report/v1/reports`: only with the report
//!   session cookie **and** the header [`CSRF_HEADER`]. The core reads the records of the visit
//!   by what the gateway knows (its cookies, its visit-to-trace map and the raw-copy locators of
//!   the visit), never by a client value. A filed report ends the session.
//!
//! On an app origin every path under `/.ruum-report/` answers the gateway's `404` and never
//! reaches the app. On the platform origin every other path answers `404`.
//!
//! Limits (decision 0006-19, design 9.7 "Public apps limit reports per visitor and per app"):
//! handoffs and reports per visitor, per app and per tenant in fixed windows ([`ReportLimits`]).
//! An anonymous visitor of a public app counts in the tenant's and the app's buckets first; a
//! request that a bucket refuses counts nowhere. An anonymous visit without a page
//! gets no entry of its own, so a client cannot make an entry per request. An
//! anonymous visitor also counts by its client address (an IPv4 address or an IPv6 `/64`, and
//! its IPv6 `/48`; [`address`]), so a client that names a fresh page (or none) on each
//! request gets no fresh allowance (card REPORT-LIM, backlog T-233). The store keeps only a
//! keyed hash of the address, never the address. The
//! codes and the sessions of one tenant may take only [`ReportLimits::pending_per_tenant`] of
//! their map, its windows only [`ReportLimits::windows_per_tenant`] of theirs, and a request
//! never ends a live code,
//! session or window of another tenant (Kimi review of G-4, round 4, finding 1; Kimi review of
//! GW-SHARED, round 3): a new window of a tenant that holds its share lets go its own oldest
//! window, and a full map lets go the requesting tenant's own oldest entry, or refuses only
//! that tenant when it holds none. So the visitors of one tenant can never cancel the reports
//! or reset the limits of another tenant; to fill a map, at least
//! `max_pending / pending_per_tenant` tenants (20 for codes and sessions with the defaults, card
//! REPORT-LIM) or `max_pending / windows_per_tenant` tenants (8 for windows) must each hold their
//! whole share at once. The
//! codes, the sessions and the windows live in a [`ReportStore`] that every gateway replica
//! shares (card GW-SHARED, backlog T-235): in
//! production the platform's Postgres through the narrow functions of migration 0045
//! ([`PgReportStore`]), so a code made on one replica is redeemed on another and the limits
//! count the requests of all replicas together. The visit-to-trace map and the raw-copy
//! locators of a visit ([`session::Visits`]) live in each process and, with the shared visit map
//! on, in `crate::visit_store` too (card REPORT-5, backlog T-325; see `visit_wire`).
//!
//! The screenshot and the drawing are not stored yet (U-4b stores them): a report with a
//! non-empty `screenshot` or `drawing` part is refused with `422`, never accepted and dropped.

use crate::check::{self, Visitor};
use crate::core_api::{CoreError, CoreResult, credential_key};
use crate::proxy::{self, Frame, gateway_cookie};
use crate::session::{self, VisitSite};
use crate::token::UserTokenSigner;
use crate::turns::InFlight;
use crate::{Gateway, Site, pages};
use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::{
    AppReportFiled, AppReportWire, PREFIX, REPORT_NOT_STORED, ReportAppInfo, ReportAppQuery,
    ReportPreviewWire, ReportVisitWire,
};
use ruum_core::identity::secret::constant_time_eq;
use ruum_core::runtime::SecretValue;
use ruum_core::{NodeId, TenantId};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub mod address;
pub mod store;

pub use store::{
    AdmitOutcome, Bucket, FullBucket, Kind, MemoryReportStore, PendingSizes, PgReportStore,
    Preview, ReportStore, StoreError, StoreResult,
};

/// The handoff path on the app origin.
pub const HANDOFF_PATH: &str = "/.ruum/v1/reports/handoff";
/// The press of the report button on the app origin.
pub const OPEN_PATH: &str = "/.ruum/v1/reports/open";
/// The largest body of [`OPEN_PATH`]: a page code and [`session::TRACES_PER_VISIT`] proofs of
/// about 65 bytes, with room.
const MAX_OPEN_BODY: usize = 8 * 1024;
/// The prefix of the report origin's paths.
pub const REPORT_PREFIX: &str = "/.ruum-report/";
/// The report session cookie on the platform origin.
pub const REPORT_COOKIE: &str = "__Host-ruum_report";
/// The cookie that the report page sets with its random `state` before the handoff.
pub const STATE_COOKIE: &str = "__Host-ruum_report_state";
/// The header with the CSRF token of the report session.
pub const CSRF_HEADER: &str = "Ruum-Report-Csrf";
/// How long a handoff code may be redeemed.
pub const CODE_TTL: Duration = Duration::from_secs(60);
/// How long a report session lives.
pub const SESSION_TTL: Duration = Duration::from_secs(15 * 60);
/// The largest screenshot (`413` above it).
pub const MAX_SCREENSHOT: usize = 5 * 1024 * 1024;
/// The largest report body (the screenshot and the text parts).
pub const MAX_REPORT_BODY: usize = MAX_SCREENSHOT + 256 * 1024;
/// The largest `createReportSession` body.
const MAX_SESSION_BODY: usize = 4 * 1024;
/// The most codes and sessions the gateway keeps at once (each), and the most entries of each
/// window map (the default of [`ReportLimits::max_pending`]).
pub const MAX_PENDING: usize = 20_000;
/// The longest description (`AppReport.description.maxLength`; the core checks it again).
const MAX_DESCRIPTION: usize = 5000;
/// The most parts of a report body.
const MAX_PARTS: usize = 12;

// ---------------------------------------------------------------------------- the core

/// The core's side of reports (`POST /internal/gateway/v1/reports/...` with the gateway's
/// credential).
#[async_trait]
pub trait ReportCore: Send + Sync {
    /// The app's name, `None` when it does not serve.
    async fn app(&self, q: &ReportAppQuery) -> CoreResult<Option<ReportAppInfo>>;
    /// `previewAppReport`; `Err(status)` when the core refuses the visit (`403`, `404`) or is
    /// busy (`503`).
    async fn preview(&self, v: &ReportVisitWire) -> CoreResult<Result<ReportPreviewWire, u16>>;
    /// `createAppReport`; `Err((status, error JSON))` when the core refuses it, or was busy
    /// before it stored anything (`503`, [`REPORT_NOT_STORED`]).
    async fn file(&self, r: &AppReportWire) -> CoreResult<Result<AppReportFiled, (u16, Value)>>;
}

/// No core for reports: every call fails closed (`503`).
pub struct NoReportCore;

#[async_trait]
impl ReportCore for NoReportCore {
    async fn app(&self, _: &ReportAppQuery) -> CoreResult<Option<ReportAppInfo>> {
        Err(CoreError("reports are not configured".into()))
    }
    async fn preview(&self, _: &ReportVisitWire) -> CoreResult<Result<ReportPreviewWire, u16>> {
        Err(CoreError("reports are not configured".into()))
    }
    async fn file(&self, _: &AppReportWire) -> CoreResult<Result<AppReportFiled, (u16, Value)>> {
        Err(CoreError("reports are not configured".into()))
    }
}

/// [`ReportCore`] over HTTP with the gateway's bearer credential (the one of browser telemetry,
/// `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`).
pub struct HttpReportCore {
    base: String,
    token: Option<SecretValue>,
    client: reqwest::Client,
}

impl HttpReportCore {
    /// A client of the core's internal listener at `base`. Never through a proxy of the
    /// environment, never following redirects (the bodies carry session secrets).
    pub fn new(base: &str, token: Option<SecretValue>) -> CoreResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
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

    async fn post<B: serde::Serialize + Sync>(
        &self,
        path: &str,
        body: &B,
    ) -> CoreResult<reqwest::Response> {
        let Some(token) = &self.token else {
            return Err(CoreError("no gateway credential for reports".into()));
        };
        self.client
            .post(format!("{}{PREFIX}{path}", self.base))
            .bearer_auth(token.expose())
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError(format!("{path}: {}", e.without_url())))
    }
}

#[async_trait]
impl ReportCore for HttpReportCore {
    async fn app(&self, q: &ReportAppQuery) -> CoreResult<Option<ReportAppInfo>> {
        let r = self.post("/reports/app", q).await?;
        match r.status() {
            s if s.is_success() => r
                .json()
                .await
                .map(Some)
                .map_err(|e| CoreError(format!("/reports/app: {}", e.without_url()))),
            reqwest::StatusCode::NOT_FOUND => Ok(None),
            s => Err(CoreError(format!("/reports/app: status {s}"))),
        }
    }

    async fn preview(&self, v: &ReportVisitWire) -> CoreResult<Result<ReportPreviewWire, u16>> {
        let r = self.post("/reports/preview", v).await?;
        match r.status() {
            s if s.is_success() => r
                .json()
                .await
                .map(Ok)
                .map_err(|e| CoreError(format!("/reports/preview: {}", e.without_url()))),
            s @ (reqwest::StatusCode::FORBIDDEN
            | reqwest::StatusCode::NOT_FOUND
            | reqwest::StatusCode::SERVICE_UNAVAILABLE) => Ok(Err(s.as_u16())),
            s => Err(CoreError(format!("/reports/preview: status {s}"))),
        }
    }

    async fn file(&self, rep: &AppReportWire) -> CoreResult<Result<AppReportFiled, (u16, Value)>> {
        let r = self.post("/reports/file", rep).await?;
        match r.status() {
            s if s.is_success() => r
                .json()
                .await
                .map(Ok)
                .map_err(|e| CoreError(format!("/reports/file: {}", e.without_url()))),
            // Only the core's own word that nothing was stored; any other 503 says nothing.
            reqwest::StatusCode::SERVICE_UNAVAILABLE => {
                let body = r.json::<Value>().await.unwrap_or(Value::Null);
                match body.pointer("/error/code").and_then(Value::as_str) {
                    Some(REPORT_NOT_STORED) => Ok(Err((503, body))),
                    _ => Err(CoreError("/reports/file: status 503".into())),
                }
            }
            s @ (reqwest::StatusCode::FORBIDDEN
            | reqwest::StatusCode::NOT_FOUND
            | reqwest::StatusCode::UNPROCESSABLE_ENTITY) => {
                let body = r.json::<Value>().await.unwrap_or(Value::Null);
                Ok(Err((s.as_u16(), body)))
            }
            s => Err(CoreError(format!("/reports/file: status {s}"))),
        }
    }
}

// ---------------------------------------------------------------------------- settings

/// Limits of reports, per fixed window. The defaults are chosen from the measurements of card
/// REPORT-LIM (`panel/impl-reportlim.md`, backlog T-232), provisional until the person
/// confirms them.
#[derive(Clone, Copy, Debug)]
pub struct ReportLimits {
    pub window: Duration,
    /// Handoffs per visitor (a code costs a little memory; a report page opens one).
    pub handoffs_per_visitor: u32,
    /// Handoffs per app from anonymous visitors of a public app.
    pub handoffs_per_app: u32,
    /// Handoffs per tenant from anonymous visitors of its public apps.
    pub handoffs_per_tenant: u32,
    /// Reports per visitor.
    pub reports_per_visitor: u32,
    /// Reports per app from anonymous visitors of a public app.
    pub reports_per_app: u32,
    /// Reports per tenant from anonymous visitors of its public apps.
    pub reports_per_tenant: u32,
    /// Handoffs per client address (an IPv4 address or an IPv6 `/64`) of anonymous visitors of
    /// an app's tenant: a fresh page gives no fresh allowance (backlog T-233).
    pub handoffs_per_address: u32,
    /// Handoffs per IPv6 `/48` of anonymous visitors of a tenant.
    pub handoffs_per_network: u32,
    /// Reports per client address (an IPv4 address or an IPv6 `/64`) of anonymous visitors of
    /// a tenant (backlog T-233).
    pub reports_per_address: u32,
    /// Reports per IPv6 `/48` of anonymous visitors of a tenant.
    pub reports_per_network: u32,
    /// Previews per report session.
    pub previews_per_session: u32,
    /// The most codes, sessions and window entries the gateway keeps (each map). A full map
    /// lets go the requesting tenant's own oldest entry (code, session or window), or refuses
    /// only that tenant when it holds none.
    pub max_pending: usize,
    /// The most codes (and the most sessions) of one tenant at once: above it only that
    /// tenant's handoffs and sessions are refused. Twice the reports a tenant may file in a
    /// window is enough for its sessions, and then 20 tenants (not 8) must hold their whole
    /// share to fill a map (card REPORT-LIM, backlog T-234).
    pub pending_per_tenant: usize,
    /// The most windows of one tenant in each window map: above it a new window of that tenant
    /// lets go its own oldest window (Kimi review of GW-SHARED, round 3). Larger than
    /// [`ReportLimits::pending_per_tenant`]: an anonymous visitor has up to three windows (its
    /// cookie, its address and its IPv6 `/48`).
    pub windows_per_tenant: usize,
    /// The most admissions (calls of [`ReportStore::admit_all`]) of one tenant at once in this
    /// replica; another waits at most [`ADMIT_WAIT`] for its turn, then is answered `503`. A
    /// flood of refused requests of one tenant (each still takes a connection of the report
    /// pool and the store's lock of the windows) so holds at most this many of the
    /// [`store::REPORT_POOL_SIZE`] connections, and the other tenants keep the rest (Kimi review
    /// of REPORT-LIM).
    pub admits_per_tenant_at_once: usize,
    /// The most admissions of all tenants at once in this replica: fewer than the
    /// [`store::REPORT_POOL_SIZE`] connections of the report pool, so the codes and sessions
    /// (and the sweep) always have a connection (the visit map has a pool of its own,
    /// `visit_store::VISIT_POOL_SIZE`), and the store's lock of the windows has at
    /// most this many admissions of a replica waiting for it. A request waits in one queue
    /// (first come, first served) with at most [`ReportLimits::admits_per_tenant_at_once`] of
    /// each tenant, so many flooded tenants do not stop another one either (Kimi re-check of
    /// REPORT-LIM, finding 1).
    pub admits_at_once: usize,
}

/// How long an admission waits for its tenant's turn ([`ReportLimits::admits_per_tenant_at_once`]).
pub const ADMIT_WAIT: Duration = Duration::from_secs(1);

/// Provisional (backlog T-344): most full-bucket entries remembered in one gateway replica before
/// dropping the oldest entries.
pub const FULL_BUCKET_CACHE_MAX: usize = 50_000;

/// Provisional (backlog T-344): longest time a gateway replica remembers that a report limit
/// bucket is full before asking the store again.
pub const FULL_BUCKET_CACHE_MAX_TTL: Duration = Duration::from_secs(60);

impl Default for ReportLimits {
    fn default() -> Self {
        ReportLimits {
            window: Duration::from_secs(3600),
            handoffs_per_visitor: 30,
            handoffs_per_app: 600,
            handoffs_per_tenant: 3000,
            reports_per_visitor: 10,
            reports_per_app: 100,
            reports_per_tenant: 500,
            handoffs_per_address: 60,
            handoffs_per_network: 120,
            reports_per_address: 20,
            reports_per_network: 40,
            previews_per_session: 60,
            max_pending: MAX_PENDING,
            pending_per_tenant: 1000,
            windows_per_tenant: MAX_PENDING / 8,
            admits_per_tenant_at_once: 1,
            admits_at_once: store::REPORT_POOL_SIZE as usize - 1,
        }
    }
}

/// Where the report origin is.
#[derive(Clone, Debug)]
pub struct ReportConfig {
    /// The host of the platform origin (lower case, no port), for example `ruum.space`.
    pub platform_host: String,
    /// The platform origin of the report page and its callback, for example
    /// `https://ruum.space`.
    pub platform_origin: String,
    pub limits: ReportLimits,
}

impl ReportConfig {
    /// The report origin of the platform origin `url` (`https://ruum.space`): its host.
    pub fn of_platform_url(url: &str) -> Option<Self> {
        let parsed = url::Url::parse(url).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        Some(ReportConfig {
            platform_host: host,
            platform_origin: parsed.origin().ascii_serialization(),
            limits: ReportLimits::default(),
        })
    }
}

// ---------------------------------------------------------------------------- state

/// The visit that a handoff names: only values the gateway itself knows. It is kept in the
/// report store (sealed there), never sent to a browser. No `Debug`: it holds the app session
/// secret of a signed-in visitor.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Visit {
    tenant: TenantId,
    app: NodeId,
    deployment: Uuid,
    environment: AppEnv,
    /// The app session secret of a signed-in visitor.
    session: Option<String>,
    /// The visit of the page the report is about ([`session::page_visit`]; of a random code when
    /// the window came without one).
    visit: String,
    /// The app is open to everyone (the gateway's `public_open`): its reports count in the
    /// tenant's and the app's buckets, signed in or not.
    public: bool,
    /// The pairwise subject of a signed-in visitor (stable over the person's app sessions).
    subject: Option<String>,
    /// The host name the reporter used the app at (empty in a row of an older gateway).
    #[serde(default)]
    host: String,
}

impl Visit {
    /// The key of the visitor in the limits: the pairwise subject of a signed-in visitor (so a
    /// new app session does not give a new allowance; Kimi review of G-4 round 2, finding 1),
    /// or the visit.
    fn visitor_key(&self) -> [u8; 32] {
        match &self.subject {
            Some(sub) => credential_key(&format!("report-subject\0{}\0{sub}", self.app)),
            None => credential_key(&self.visit),
        }
    }
}

/// What the store keeps of a code or a session: the visit and the hash of the `state` (a code)
/// or of the CSRF token (a session). The store gets it as JSON text.
#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    visit: Visit,
    check: [u8; 32],
}

impl Stored {
    fn text(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    /// The stored entry of `tenant`: `None` for a payload that does not parse or names another
    /// tenant than its row.
    fn of(tenant: TenantId, text: &str) -> Option<Self> {
        serde_json::from_str::<Stored>(text)
            .ok()
            .filter(|s| s.visit.tenant == tenant)
    }

    /// Whether `value` is the stored state or CSRF token.
    fn matches(&self, value: &str) -> bool {
        constant_time_eq(&credential_key(value), &self.check)
    }
}

const HANDOFF_VISITOR: u8 = 1;
const HANDOFF_APP: u8 = 2;
const REPORT_VISITOR: u8 = 3;
const REPORT_APP: u8 = 4;
const HANDOFF_TENANT: u8 = 5;
const REPORT_TENANT: u8 = 6;
const HANDOFF_ADDRESS: u8 = 7;
const HANDOFF_NETWORK: u8 = 8;
const REPORT_ADDRESS: u8 = 9;
const REPORT_NETWORK: u8 = 10;

/// Per-replica cache of report-limit buckets known to be full until their window ends (backlog
/// T-344), so repeated refused requests answer `429` before taking a tenant turn or hitting
/// Postgres. Bounded LRU (never clears all at once).
struct FullBuckets {
    entries: crate::cache::LruTtlMap<(TenantId, u8, [u8; 32]), ()>,
}

impl FullBuckets {
    fn new() -> Self {
        Self {
            entries: crate::cache::LruTtlMap::new(FULL_BUCKET_CACHE_MAX),
        }
    }

    fn any_full(&self, tenant: TenantId, scopes: &[Bucket], visitors: &[Bucket]) -> bool {
        scopes
            .iter()
            .chain(visitors.iter())
            .any(|(kind, bucket, _)| self.entries.get(&(tenant, *kind, *bucket)).is_some())
    }

    /// `ago`: the time since the store was asked.
    fn remember(&self, tenant: TenantId, full: FullBucket, ago: Duration) {
        let ttl = full
            .until
            .saturating_sub(ago)
            .min(FULL_BUCKET_CACHE_MAX_TTL);
        if !ttl.is_zero() {
            self.entries.put((tenant, full.kind, full.bucket), (), ttl);
        }
    }
}

/// The reports part of a gateway.
pub struct ReportState {
    config: Option<ReportConfig>,
    core: Arc<dyn ReportCore>,
    /// The codes, sessions and windows: shared by every replica in production (card
    /// GW-SHARED), in this process in tests.
    store: Arc<dyn ReportStore>,
    /// The admissions of each tenant in progress in this replica.
    admitting: Arc<InFlight<TenantId>>,
    /// Buckets known full in this replica (backlog T-344).
    full_buckets: FullBuckets,
    code_ttl: Duration,
    session_ttl: Duration,
}

/// The answer of [`ReportState::admit_all`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admit {
    /// Counted in every bucket.
    Counted,
    /// A bucket (or a map) had no room: counted nowhere (`429`).
    Limited,
    /// The tenant's other admissions in this replica did not end within [`ADMIT_WAIT`]: not
    /// asked, counted nowhere (`503`).
    Busy,
}

impl ReportState {
    /// No report origin: the handoff and every report path answer `404`.
    pub fn disabled() -> Self {
        ReportState {
            config: None,
            core: Arc::new(NoReportCore),
            store: Arc::new(MemoryReportStore::new()),
            admitting: Arc::new(InFlight::new(ReportLimits::default().admits_at_once)),
            full_buckets: FullBuckets::new(),
            code_ttl: CODE_TTL,
            session_ttl: SESSION_TTL,
        }
    }

    pub fn new(config: ReportConfig, core: Arc<dyn ReportCore>) -> Self {
        ReportState {
            admitting: Arc::new(InFlight::new(config.limits.admits_at_once)),
            config: Some(config),
            core,
            ..Self::disabled()
        }
    }

    /// The store of the codes, sessions and windows (the default keeps them in this process).
    pub fn with_store(mut self, store: Arc<dyn ReportStore>) -> Self {
        self.store = store;
        self
    }

    /// Tests: a shorter life of the handoff codes.
    pub fn with_code_ttl(mut self, ttl: Duration) -> Self {
        self.code_ttl = ttl;
        self
    }

    /// Tests: a shorter life of the report sessions.
    pub fn with_session_ttl(mut self, ttl: Duration) -> Self {
        self.session_ttl = ttl;
        self
    }

    /// The host of the report origin, when reports are configured.
    pub fn platform_host(&self) -> Option<&str> {
        self.config.as_ref().map(|c| c.platform_host.as_str())
    }

    /// Counts one request of `tenant` in `scopes` and `visitors` ([`ReportStore::admit_checked`]),
    /// when the tenant's turn comes within [`ADMIT_WAIT`] ([`ReportLimits::admits_per_tenant_at_once`]).
    /// A bucket already known full in this replica answers `Limited` (`429`) before taking a turn
    /// (backlog T-344).
    async fn admit_all(
        &self,
        tenant: TenantId,
        scopes: &[Bucket],
        visitors: &[Bucket],
    ) -> StoreResult<Admit> {
        if self.full_buckets.any_full(tenant, scopes, visitors) {
            return Ok(Admit::Limited);
        }
        let limits = self.limits();
        let Some(_turn) = self
            .admitting
            .turn(tenant, limits.admits_per_tenant_at_once, ADMIT_WAIT)
            .await
        else {
            return Ok(Admit::Busy);
        };
        // The turn before this one may have found it full.
        if self.full_buckets.any_full(tenant, scopes, visitors) {
            return Ok(Admit::Limited);
        }
        // The store says how long the bucket stays full. That time runs from before the question,
        // so an answer that was slow never keeps out a visitor whose window has ended.
        let asked = Instant::now();
        match self
            .store
            .admit_checked(
                tenant,
                scopes,
                visitors,
                limits.window,
                limits.max_pending,
                limits.windows_per_tenant,
            )
            .await?
        {
            AdmitOutcome::Admitted => Ok(Admit::Counted),
            AdmitOutcome::Refused(full) => {
                if let Some(fb) = full {
                    self.full_buckets.remember(tenant, fb, asked.elapsed());
                }
                Ok(Admit::Limited)
            }
        }
    }

    fn limits(&self) -> ReportLimits {
        self.config.as_ref().map(|c| c.limits).unwrap_or_default()
    }

    /// The sizes of the maps of codes, sessions and windows, when they are in this process
    /// (tests).
    pub fn sizes(&self) -> PendingSizes {
        self.store.sizes().unwrap_or(PendingSizes {
            codes: 0,
            sessions: 0,
            visitor_windows: 0,
            scope_windows: 0,
        })
    }

    /// Deletes expired codes, sessions and windows (the sweeper of [`spawn_report_sweeper`]).
    pub async fn sweep(&self) -> StoreResult<u64> {
        self.store.sweep(self.limits().window).await
    }
}

/// Every `every`, deletes the expired codes, sessions and windows of the store, so a session
/// secret (sealed) does not outlive its session for long when no new report comes.
pub fn spawn_report_sweeper(gw: Arc<Gateway>, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if gw.reports.config.is_none() {
                continue;
            }
            if let Err(e) = gw.reports.sweep().await {
                tracing::warn!(target: "ruum::gateway", error = %e, "the report state sweep failed");
            }
        }
    })
}

fn store_failed(e: StoreError) -> Response {
    tracing::warn!(target: "ruum::gateway", error = %e, "the report store failed");
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "Reports are not available now.",
    )
}

fn app_key(tenant: TenantId, app: NodeId) -> [u8; 32] {
    credential_key(&format!("report-app\0{tenant}\0{app}"))
}

fn tenant_key(tenant: TenantId) -> [u8; 32] {
    credential_key(&format!("report-tenant\0{tenant}"))
}

/// The buckets of a visitor of a public app (signed in or not): the tenant's and the app's.
fn public_buckets(
    v: &Visit,
    tenant_kind: u8,
    tenant_max: u32,
    app_kind: u8,
    app_max: u32,
) -> Vec<Bucket> {
    if !v.public {
        return Vec::new();
    }
    vec![
        (tenant_kind, tenant_key(v.tenant), tenant_max),
        (app_kind, app_key(v.tenant, v.app), app_max),
    ]
}

/// The buckets of an anonymous visitor's client address (card REPORT-LIM, backlog T-233): its
/// IPv4 address or IPv6 `/64`, and its IPv6 `/48`, as keyed hashes ([`address::bucket_key`]).
/// None for a signed-in visitor (counted by the pairwise subject). `None` when the visitor is
/// anonymous and the gateway does not know the client address: the request is refused (fails
/// closed), never let through without the bucket.
fn address_buckets(
    gw: &Gateway,
    v: &Visit,
    addr: Option<IpAddr>,
    (host_kind, host_max): (u8, u32),
    (net_kind, net_max): (u8, u32),
) -> Option<Vec<Bucket>> {
    if v.session.is_some() {
        return Some(Vec::new());
    }
    let addr = addr?;
    let key = gw.tokens.report_address_key();
    let mut out = Vec::with_capacity(2);
    if let Some(b) = address::bucket_key(&key, v.tenant, addr, address::Prefix::Host) {
        out.push((host_kind, b, host_max));
    }
    if let Some(b) = address::bucket_key(&key, v.tenant, addr, address::Prefix::Network) {
        out.push((net_kind, b, net_max));
    }
    Some(out)
}

/// Whether `state` has the form of the contract (`^[A-Za-z0-9_-]{32,64}$`).
fn valid_state(state: &str) -> bool {
    (32..=64).contains(&state.len())
        && state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn no_store(r: &mut Response) {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

// ---------------------------------------------------------------------------- the press

/// How long a [`page_ref`] holds: the report page uses it at once, or after the visitor confirmed
/// the address of an app on a domain of its own. Provisional.
pub const PAGE_REF_SECONDS: i64 = 300;

/// What a page reference is bound to: the app, the deployment, and the app session or, without
/// one, the whole client address (its keyed hash; not the `/64` that a bucket counts). So a link with the reference of another visitor names
/// no page: nobody makes a report show records that are not the reporter's (an anonymous visitor
/// at the same address is the limit of this). `None` without a session and an address.
fn page_ref_bound(
    tokens: &UserTokenSigner,
    at: VisitSite,
    session: Option<&str>,
    addr: Option<IpAddr>,
) -> Option<String> {
    let (kind, who) = match session {
        Some(s) => ("session", credential_key(s)),
        None => {
            let key = tokens.report_address_key();
            ("address", address::exact_key(&key, at.tenant, addr?))
        }
    };
    let who: String = who.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!(
        "ruum-report-page\0{}\0{}\0{}\0{kind}\0{who}",
        at.tenant.0, at.app.0, at.deployment
    ))
}

/// The sealed reference to the page `page` for the report page (card CONSENT-1; Kimi's independent
/// review, findings 2 and 3): each window carries its own, and the browser keeps none. `now` in
/// Unix seconds.
fn page_ref(
    tokens: &UserTokenSigner,
    at: VisitSite,
    session: Option<&str>,
    addr: Option<IpAddr>,
    page: &str,
    now: i64,
) -> Option<String> {
    let bound = page_ref_bound(tokens, at, session, addr)?;
    let text = format!("{}.{page}", now + PAGE_REF_SECONDS);
    let key = tokens.page_ref_key();
    Some(ruum_core::paging::seal_cursor(key, &bound, &text))
}

/// The page of a [`page_ref`] that holds for this site and visitor at `now`.
fn page_of_ref(
    tokens: &UserTokenSigner,
    at: VisitSite,
    session: Option<&str>,
    addr: Option<IpAddr>,
    reference: &str,
    now: i64,
) -> Option<String> {
    let bound = page_ref_bound(tokens, at, session, addr)?;
    let text = ruum_core::paging::open_cursor(tokens.page_ref_key(), &bound, reference)?;
    let (end, page) = text.split_once('.')?;
    let holds = end.parse::<i64>().ok()? >= now && session::is_page_code(page);
    holds.then(|| page.to_owned())
}

/// The values of a request header, in order.
fn header_values<'a>(headers: &'a HeaderMap, name: &str) -> Vec<&'a str> {
    let all = headers.get_all(name).iter();
    all.map(|v| v.to_str().unwrap_or("")).collect()
}

/// `POST /.ruum/v1/reports/open`: the press of "Report a problem" (see the module docs). Only a
/// form of the app's own pages that opens a page of its own passes. That is no proof of a press (a
/// script of the app can send the form), so the answer keeps nothing in the browser.
pub(crate) async fn open(gw: &Gateway, site: &Site, req: Request) -> Response {
    let Some(config) = &gw.reports.config else {
        return pages::not_found(site.look());
    };
    if req.method() != Method::POST || !site.info.report_widget_enabled {
        return pages::not_found(site.look());
    }
    let addr = address::client(peer_of(&req), req.headers()).map(|(a, _)| a);
    let (parts, body) = req.into_parts();
    for (name, want) in [
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-dest", "document"),
    ] {
        if header_values(&parts.headers, name) != [want] {
            return pages::bad_request(site.look());
        }
    }
    let outcome = check::check(gw, site, &parts.headers).await;
    // Not looked up now: the page of the app still has its traces, for another press after the time.
    if let check::Outcome::TooManyUnknown { retry_after } = outcome {
        return pages::too_many_unknown_press(site.look(), retry_after);
    }
    // Whoever may not use the app proves no trace; the handoff says so to the visitor without
    // reading the body.
    let reference = match outcome {
        check::Outcome::Pass { visitor, .. } => {
            let (session, visitor_subject) = match &visitor {
                Visitor::User { info, session } => {
                    (Some(session.as_str()), Some(info.sub.as_str()))
                }
                Visitor::Anonymous { .. } => (None, None),
                Visitor::Agent { .. } | Visitor::Partner { .. } | Visitor::App { .. } => {
                    return pages::forbidden(site.look());
                }
            };
            let Ok(body) = axum::body::to_bytes(body, MAX_OPEN_BODY).await else {
                return pages::too_large(site.look());
            };
            let form: HashMap<String, String> =
                url::form_urlencoded::parse(&body).into_owned().collect();
            let Some(page) = form.get("page").filter(|p| session::is_page_code(p)) else {
                return pages::bad_request(site.look());
            };
            let now = ruum_core::now().unix_timestamp();
            let reference = page_ref(&gw.tokens, VisitSite::of(site), session, addr, page, now);
            // Over the limit the report goes on without these traces.
            if crate::telemetry::admits_press(gw, site, visitor_subject) {
                let proofs = form.get("traces").map_or("", String::as_str);
                let proofs = proofs.split_ascii_whitespace();
                let proofs_empty = proofs.clone().next().is_none();
                crate::telemetry::keep_proven(gw, site, page, session, proofs);
                // The report page may ask another replica at once.
                if crate::telemetry::reports_on(gw, site) && !proofs_empty {
                    gw.shared_visits.written().await;
                }
            }
            reference
        }
        _ => None,
    };
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("app_origin", &format!("https://{}", site.name))
        .finish();
    // In the fragment: no server and no log gets it with this address.
    let fragment = reference.map_or_else(String::new, |r| format!("#page={r}"));
    let to = format!(
        "{}/report?{query}{fragment}",
        config.platform_origin.trim_end_matches('/')
    );
    pages::go_to(site.look(), &to)
}

// ---------------------------------------------------------------------------- the handoff

/// `GET /.ruum/v1/reports/handoff?state=` on the app origin (see the module docs). Every answer
/// that needed the client address says where it came from ([`address::mark`]).
pub async fn handoff(
    gw: &Gateway,
    site: &Site,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> Response {
    let mut client = None;
    let mut r = hand_off(gw, site, method, uri, headers, peer, &mut client).await;
    address::mark(&mut r, client);
    r
}

/// The work of [`handoff`]; `client` gets the client address when the request needs it.
async fn hand_off(
    gw: &Gateway,
    site: &Site,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    client: &mut Option<(IpAddr, address::Source)>,
) -> Response {
    let Some(config) = &gw.reports.config else {
        return pages::not_found(site.look());
    };
    if method != Method::GET {
        return pages::not_found(site.look());
    }
    // The app's own setting (card GATEWAY-3): off means that nobody reports, not only that the
    // button is hidden. The core checks it again. The server's switch
    // ([`crate::telemetry::reports_on`]) is for the button only.
    if !site.info.report_widget_enabled {
        return pages::not_found(site.look());
    }
    // A top-level navigation only: a script of the app cannot collect a code (a fetch is not
    // `navigate`), and a frame cannot either (its destination is `iframe`, not `document`).
    if header_values(headers, "sec-fetch-mode") != ["navigate"]
        || header_values(headers, "sec-fetch-dest") != ["document"]
    {
        return pages::bad_request(site.look());
    }
    let values = |name: &str| {
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
            .collect::<Vec<_>>()
    };
    let (state, reference) = (values("state"), values("page"));
    let [state] = state.as_slice() else {
        return pages::bad_request(site.look());
    };
    if !valid_state(state) {
        return pages::bad_request(site.look());
    }
    let visitor = match check::check(gw, site, headers).await {
        check::Outcome::Pass { visitor, .. } => visitor,
        check::Outcome::SignIn => {
            let target = uri
                .path_and_query()
                .map(|p| p.as_str().to_string())
                .unwrap_or_else(|| HANDOFF_PATH.into());
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::FOUND;
            if let Ok(v) = HeaderValue::from_str(&session::sign_in_location(&target)) {
                r.headers_mut().insert(header::LOCATION, v);
            }
            no_store(&mut r);
            proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
            return r;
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
    let (session, subject) = match visitor {
        Visitor::User { session, info } => (Some(session), Some(info.sub)),
        Visitor::Anonymous { .. } => (None, None),
        // Agents, partners, and calling apps file no reports of the people who use the app.
        Visitor::Agent { .. } | Visitor::Partner { .. } | Visitor::App { .. } => {
            return pages::forbidden(site.look());
        }
    };
    *client = address::client_or_warn(peer, headers);
    let addr = client.map(|(addr, _)| addr);
    let now = ruum_core::now().unix_timestamp();
    let page = match reference.as_slice() {
        [r] => page_of_ref(
            &gw.tokens,
            VisitSite::of(site),
            session.as_deref(),
            addr,
            r,
            now,
        ),
        _ => None,
    };
    let has_page = page.is_some();
    let visit = Visit {
        tenant: site.resolved.tenant_id,
        app: site.resolved.app_id,
        deployment: site.resolved.deployment_id,
        environment: site.info.environment,
        visit: session::page_visit(
            &page.unwrap_or_else(session::random_value),
            session.as_deref(),
        ),
        session,
        public: site.info.environment == AppEnv::Live
            && site.info.access == "public"
            && site.info.public_approved,
        subject,
        host: site.name.clone(),
    };
    let limits = config.limits;
    // The tenant's and the app's buckets first (anonymous visitors of a public app); a refused
    // request counts nowhere. An anonymous visit without a page has counted nothing yet and gets no entry,
    // so a client that names no page cannot make an entry per request.
    let scopes = public_buckets(
        &visit,
        HANDOFF_TENANT,
        limits.handoffs_per_tenant,
        HANDOFF_APP,
        limits.handoffs_per_app,
    );
    let mut visitors: Vec<Bucket> = (visit.session.is_some() || has_page)
        .then(|| {
            (
                HANDOFF_VISITOR,
                visit.visitor_key(),
                limits.handoffs_per_visitor,
            )
        })
        .into_iter()
        .collect();
    // An anonymous visitor also counts by its client address, so a fresh page (or none) on
    // each request gives no fresh allowance (backlog T-233).
    let Some(by_address) = address_buckets(
        gw,
        &visit,
        addr,
        (HANDOFF_ADDRESS, limits.handoffs_per_address),
        (HANDOFF_NETWORK, limits.handoffs_per_network),
    ) else {
        tracing::warn!(target: "ruum::gateway", "a report handoff without a client address");
        return pages::unavailable(site.look());
    };
    visitors.extend(by_address);
    let tenant = visit.tenant;
    match gw.reports.admit_all(tenant, &scopes, &visitors).await {
        Ok(Admit::Counted) => {}
        Ok(Admit::Limited) => return pages::rate_limited(site.look(), limits.window.as_secs()),
        Ok(Admit::Busy) => return pages::unavailable(site.look()),
        Err(e) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the report store failed");
            return pages::unavailable(site.look());
        }
    }
    let code = session::random_value();
    let Some(payload) = (Stored {
        visit,
        check: credential_key(state),
    })
    .text() else {
        return pages::unavailable(site.look());
    };
    let added = gw
        .reports
        .store
        .put(
            Kind::Code,
            credential_key(&code),
            tenant,
            payload,
            gw.reports.code_ttl,
            limits.max_pending,
            limits.pending_per_tenant,
        )
        .await;
    match added {
        Ok(true) => {}
        Ok(false) => return pages::rate_limited(site.look(), gw.reports.code_ttl.as_secs().max(1)),
        Err(e) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the report store failed");
            return pages::unavailable(site.look());
        }
    }
    let q: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("code", &code)
        .append_pair("state", state)
        .finish();
    let location = format!(
        "{}/report/callback?{q}",
        config.platform_origin.trim_end_matches('/')
    );
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::FOUND;
    if let Ok(v) = HeaderValue::from_str(&location) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    no_store(&mut r);
    proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
    r
}

// ---------------------------------------------------------------------------- the report origin

/// A JSON answer of the report origin: never cached, never framed, no CORS headers (so no other
/// origin can read it).
fn json_answer(status: StatusCode, body: &Value) -> Response {
    let mut r = Response::new(Body::from(body.to_string()));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    no_store(&mut r);
    proxy::security_headers(r.headers_mut(), Frame::Live, "");
    r
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    json_answer(
        status,
        &json!({ "error": { "code": code, "message": message } }),
    )
}

fn unauthenticated() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        "unauthenticated",
        "There is no report session.",
    )
}

fn csrf_refused() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "permission_denied",
        "The CSRF token is missing or wrong.",
    )
}

fn core_failed(e: CoreError) -> Response {
    tracing::warn!(target: "ruum::gateway", error = %e, "a report call to the core failed");
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "Reports are not available now.",
    )
}

fn set_cookie(r: &mut Response, name: &str, value: &str, max_age: u64) {
    let c = format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}");
    if let Ok(v) = HeaderValue::from_str(&c) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
}

/// The peer address of a request's connection (set by [`crate::serve`]), `None` without it.
pub fn peer_of<B>(req: &axum::http::Request<B>) -> Option<IpAddr> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip())
}

/// A request to the platform origin: only the paths under `/.ruum-report/v1/` are the gateway's.
pub async fn platform(gw: &Gateway, req: Request) -> Response {
    let Some(config) = &gw.reports.config else {
        return error(StatusCode::NOT_FOUND, "not_found", "Not found.");
    };
    // A browser sends `Origin` with these requests; another origin is refused (no CORS).
    if let Some(origin) = req.headers().get(header::ORIGIN)
        && origin.as_bytes() != config.platform_origin.as_bytes()
    {
        return error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "Another origin cannot use the report origin.",
        );
    }
    let path = req.uri().path().to_string();
    match (req.method().clone(), path.as_str()) {
        (Method::POST, "/.ruum-report/v1/session") => create_session(gw, req).await,
        (Method::GET, "/.ruum-report/v1/preview") => preview(gw, req.headers()).await,
        (Method::POST, "/.ruum-report/v1/reports") => create_report(gw, req).await,
        _ => error(StatusCode::NOT_FOUND, "not_found", "Not found."),
    }
}

async fn create_session(gw: &Gateway, req: Request) -> Response {
    let headers = req.headers().clone();
    let bad = || {
        error(
            StatusCode::BAD_REQUEST,
            "validation_failed",
            "The code is bad, used or expired, or the state does not match.",
        )
    };
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), MAX_SESSION_BODY).await else {
        return bad();
    };
    #[derive(serde::Deserialize)]
    struct Redeem {
        code: String,
        state: String,
    }
    let Ok(body) = serde_json::from_slice::<Redeem>(&bytes) else {
        return bad();
    };
    // The code is spent by any try (one attempt per code), on whichever replica made it; the
    // store gives back only a live code.
    let grant = match gw.reports.store.take_code(credential_key(&body.code)).await {
        Ok(Some((tenant, text))) => Stored::of(tenant, &text),
        Ok(None) => None,
        Err(e) => return store_failed(e),
    };
    let Some(grant) = grant else {
        return bad();
    };
    let cookie_ok = gateway_cookie(&headers, STATE_COOKIE)
        .is_some_and(|c| constant_time_eq(c.as_bytes(), body.state.as_bytes()));
    if !grant.matches(&body.state) || !cookie_ok {
        return bad();
    }
    let app = match gw
        .reports
        .core
        .app(&ReportAppQuery {
            tenant_id: grant.visit.tenant,
            app_id: grant.visit.app,
            deployment_id: grant.visit.deployment,
        })
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return bad(),
        Err(e) => return core_failed(e),
    };
    let id = session::random_value();
    let csrf = session::random_value();
    let limits = gw.reports.limits();
    let tenant = grant.visit.tenant;
    let host = grant.visit.host.clone();
    let Some(payload) = (Stored {
        visit: grant.visit,
        check: credential_key(&csrf),
    })
    .text() else {
        return store_failed(StoreError("a report session does not serialize".into()));
    };
    let session_ttl = gw.reports.session_ttl;
    let added = gw
        .reports
        .store
        .put(
            Kind::Session,
            credential_key(&id),
            tenant,
            payload,
            session_ttl,
            limits.max_pending,
            limits.pending_per_tenant,
        )
        .await;
    match added {
        Ok(true) => {}
        Ok(false) => {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many report sessions.",
            );
        }
        Err(e) => return store_failed(e),
    }
    let expires = time::OffsetDateTime::now_utc()
        + time::Duration::milliseconds(i64::try_from(session_ttl.as_millis()).unwrap_or(0));
    let mut body = json!({
        "csrf_token": csrf,
        "app_name": app.app_name,
        "expires_at": expires
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    });
    // The name is the app maker's choice ("Ruum"); the address is not (backlog T-243).
    if !host.is_empty() {
        body["app_host"] = json!(host);
    }
    let mut r = json_answer(StatusCode::CREATED, &body);
    set_cookie(&mut r, REPORT_COOKIE, &id, session_ttl.as_secs().max(1));
    set_cookie(&mut r, STATE_COOKIE, "", 0);
    r
}

/// The report session of a request with its CSRF header: `Err` is the answer (`401` without a
/// live session, `403` with a missing or wrong token, `503` when the store fails).
async fn session_of(gw: &Gateway, headers: &HeaderMap) -> Result<([u8; 32], Visit), Box<Response>> {
    let Some(id) = gateway_cookie(headers, REPORT_COOKIE) else {
        return Err(Box::new(unauthenticated()));
    };
    let key = credential_key(&id);
    let stored = match gw.reports.store.session(key).await {
        Ok(Some((tenant, text))) => Stored::of(tenant, &text),
        Ok(None) => None,
        Err(e) => return Err(Box::new(store_failed(e))),
    };
    let Some(stored) = stored else {
        return Err(Box::new(unauthenticated()));
    };
    let mut csrf = headers.get_all(CSRF_HEADER).iter();
    let ok = match (csrf.next(), csrf.next()) {
        (Some(v), None) => v.to_str().is_ok_and(|v| stored.matches(v)),
        _ => false,
    };
    if !ok {
        return Err(Box::new(csrf_refused()));
    }
    Ok((key, stored.visit))
}

/// What the core gets about the visit (one page): the gateway's cookies and visit map only. The visit map
/// is this replica's (the traces and raw-copy locators of the requests and batches that reached
/// it) and, with the shared visit map on (card REPORT-5, backlog T-325), the entries that every
/// other replica wrote. When the shared map fails, the report has this replica's entries only
/// (fewer records, never another visit's). With the shared map on, a trace counts only after its
/// claim there ([`session::Visits::claimed_traces`]): one page has it on all replicas.
async fn visit_wire(gw: &Gateway, v: &Visit) -> ReportVisitWire {
    let shared = match gw.shared_visits.fetch(&v.visit, v.tenant).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the shared visit map read failed");
            (Vec::new(), Vec::new())
        }
    };
    visit_wire_of(&gw.visits, v, shared)
}

/// The last `n` of `items`.
fn newest<T>(mut items: Vec<T>, n: usize) -> Vec<T> {
    let extra = items.len().saturating_sub(n);
    items.drain(..extra);
    items
}

fn visit_wire_of(
    visits: &session::Visits,
    v: &Visit,
    shared: (Vec<session::VisitTrace>, Vec<session::VisitRecord>),
) -> ReportVisitWire {
    let site = VisitSite {
        tenant: v.tenant,
        app: v.app,
        deployment: v.deployment,
    };
    let session_hash = v.session.as_deref().map(credential_key);
    let (shared_traces, shared_records) = shared;
    // The shared entries first (every replica's, in the order they were written), then this
    // replica's own that are not there yet; each once.
    let mut seen = std::collections::HashSet::new();
    let traces = shared_traces
        .into_iter()
        .chain(visits.claimed_traces(&v.visit))
        // The traces of this session only: an anonymous report never takes the traces that
        // a signed-in session of the same browser started, and the other way round.
        .filter(|t| t.site == site && t.session == session_hash)
        .map(|t| t.trace_id)
        .filter(|id| seen.insert(id.clone()))
        .collect();
    let traces = newest(traces, session::TRACES_PER_VISIT);
    // Raw copies exist only for a signed-in visitor, and only of this session and site.
    let records = match session_hash {
        Some(h) => {
            let mut seen = std::collections::HashSet::new();
            let records = shared_records
                .into_iter()
                .chain(visits.records(&v.visit))
                .filter(|r| r.site == site && r.session == Some(h))
                .map(|r| r.record)
                .filter(|r| seen.insert(r.id))
                .collect();
            newest(records, session::RECORDS_PER_VISIT)
        }
        None => Vec::new(),
    };
    ReportVisitWire {
        tenant_id: v.tenant,
        app_id: v.app,
        deployment_id: v.deployment,
        environment: v.environment,
        session: v.session.clone(),
        anonymous: v
            .session
            .is_none()
            .then(|| session::anonymous_subject(&v.visit)),
        visit: session::visit_id(&v.visit),
        visit_id: session::visit_uuid(&v.visit),
        traces,
        records,
    }
}

async fn preview(gw: &Gateway, headers: &HeaderMap) -> Response {
    let (key, visit) = match session_of(gw, headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let max = gw.reports.limits().previews_per_session;
    match gw.reports.store.count_preview(key, max).await {
        Ok(Preview::Counted) => {}
        Ok(Preview::Limited) => {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many requests.",
            );
        }
        Ok(Preview::Missing) => return unauthenticated(),
        Err(e) => return store_failed(e),
    }
    match gw.reports.core.preview(&visit_wire(gw, &visit).await).await {
        Ok(Ok(p)) => json_answer(
            StatusCode::OK,
            &serde_json::to_value(&p).unwrap_or(Value::Null),
        ),
        Ok(Err(503)) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "Reports are not available now.",
        ),
        Ok(Err(_)) => unauthenticated(),
        Err(e) => core_failed(e),
    }
}

/// One part of a `multipart/form-data` body.
struct Part {
    name: String,
    data: Vec<u8>,
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

/// The boundary of a `multipart/form-data` content type.
fn boundary(headers: &HeaderMap) -> Option<String> {
    let ct = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let (kind, params) = ct.split_once(';')?;
    if !kind.trim().eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    params.split(';').find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        let v = v.trim().trim_matches('"');
        (!v.is_empty() && v.len() <= 70).then(|| v.to_string())
    })
}

/// The parts of a `multipart/form-data` body (RFC 7578): at most [`MAX_PARTS`], each named once.
/// `None` for a body that is not well formed.
fn parts(body: &[u8], boundary: &str) -> Option<Vec<Part>> {
    let delim = format!("--{boundary}");
    let mut at = find(body, delim.as_bytes(), 0)?;
    let mut out: Vec<Part> = Vec::new();
    loop {
        at += delim.len();
        if body.get(at..at + 2) == Some(b"--") {
            return Some(out);
        }
        if body.get(at..at + 2) != Some(b"\r\n") {
            return None;
        }
        at += 2;
        let head_end = find(body, b"\r\n\r\n", at)?;
        let head = std::str::from_utf8(&body[at..head_end]).ok()?;
        let name = head.split("\r\n").find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if !k.trim().eq_ignore_ascii_case("content-disposition") {
                return None;
            }
            v.split(';').find_map(|p| {
                let (k, v) = p.trim().split_once('=')?;
                (k.trim() == "name").then(|| v.trim().trim_matches('"').to_string())
            })
        })?;
        let data_start = head_end + 4;
        let next = find(body, format!("\r\n{delim}").as_bytes(), data_start)?;
        if out.len() >= MAX_PARTS || out.iter().any(|p| p.name == name) {
            return None;
        }
        out.push(Part {
            name,
            data: body[data_start..next].to_vec(),
        });
        at = next + 2;
    }
}

fn text_part(parts: &[Part], name: &str) -> Result<Option<String>, ()> {
    match parts.iter().find(|p| p.name == name) {
        Some(p) => String::from_utf8(p.data.clone()).map(Some).map_err(|_| ()),
        None => Ok(None),
    }
}

fn invalid(message: &str) -> Response {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
        message,
    )
}

/// `createAppReport`. Every answer, also a refusal, says where the client address came from
/// ([`address::mark`]).
async fn create_report(gw: &Gateway, req: Request) -> Response {
    let client = address::client_or_warn(peer_of(&req), req.headers());
    let mut r = file_report(gw, req, client.map(|(addr, _)| addr)).await;
    address::mark(&mut r, client);
    r
}

/// The work of [`create_report`] for the client address `client`.
async fn file_report(gw: &Gateway, req: Request, client: Option<IpAddr>) -> Response {
    let headers = req.headers().clone();
    let (key, visit) = match session_of(gw, &headers).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(len) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
        && len > MAX_REPORT_BODY
    {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "The screenshot is larger than 5 MiB.",
        );
    }
    let Some(b) = boundary(&headers) else {
        return invalid("The report is multipart/form-data.");
    };
    let Ok(bytes) = axum::body::to_bytes(req.into_body(), MAX_REPORT_BODY).await else {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "The screenshot is larger than 5 MiB.",
        );
    };
    let Some(parts) = parts(&bytes, &b) else {
        return invalid("The report is not well formed.");
    };
    if parts
        .iter()
        .find(|p| p.name == "screenshot")
        .is_some_and(|p| p.data.len() > MAX_SCREENSHOT)
    {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "The screenshot is larger than 5 MiB.",
        );
    }
    // The screenshot and the drawing are not stored yet (U-4b stores them): refused, never
    // accepted and dropped (review of G-4, finding 3).
    if parts
        .iter()
        .any(|p| (p.name == "screenshot" || p.name == "drawing") && !p.data.is_empty())
    {
        return invalid(
            "Screenshots and drawings are not stored yet. Send the report without them.",
        );
    }
    let text = |name: &str| text_part(&parts, name);
    let (Ok(description), Ok(context), Ok(choices), Ok(attach), Ok(email), Ok(reference)) = (
        text("description"),
        text("context"),
        text("choices"),
        text("attach_logs"),
        text("email"),
        text("error_reference"),
    ) else {
        return invalid("A text part is not UTF-8.");
    };
    let Some(description) = description else {
        return invalid("The description is required.");
    };
    if description.chars().count() > MAX_DESCRIPTION {
        return invalid("The description has at most 5000 characters.");
    }
    let context = match context.as_deref().map(serde_json::from_str::<Value>) {
        None => Value::Null,
        Some(Ok(v)) => v,
        Some(Err(_)) => return invalid("The context is JSON."),
    };
    let choices = match choices
        .as_deref()
        .map(serde_json::from_str::<BTreeMap<String, String>>)
    {
        None => BTreeMap::new(),
        Some(Ok(v)) => v,
        Some(Err(_)) => return invalid("The choices are a JSON object of strings."),
    };
    let attach_logs = match attach.as_deref() {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => return invalid("attach_logs is true or false."),
    };
    // The records of the preview that the reporter saw (review T-5, PV-4).
    let records = match text("records").map(|r| r.map(|r| serde_json::from_str(&r))) {
        Ok(None) => None,
        Ok(Some(Ok(ids))) => Some(ids),
        _ => return invalid("The records are a JSON list of strings."),
    };
    // The session is claimed for this filing first (Kimi review of GW-SHARED, finding 1): no
    // second filing and no preview meanwhile, on any replica, even when the session's end after
    // the filing fails.
    match gw.reports.store.claim_session(key).await {
        Ok(true) => {}
        Ok(false) => return unauthenticated(),
        Err(e) => return store_failed(e),
    }
    let release = || async move {
        if let Err(e) = gw.reports.store.release_session(key).await {
            tracing::warn!(target: "ruum::gateway", error = %e, "a report session was not released");
        }
    };
    // Limits: per tenant and per app for anonymous visitors of a public app (counted first),
    // and per visitor; a report that these limits refuse counts nowhere. One that the core refuses
    // later stays counted: each try costs the core a read, so the limits bound the tries too.
    let limits = gw.reports.limits();
    let scopes = public_buckets(
        &visit,
        REPORT_TENANT,
        limits.reports_per_tenant,
        REPORT_APP,
        limits.reports_per_app,
    );
    // An anonymous visitor also counts by its client address (backlog T-233): the address of
    // this request, which files the report.
    let Some(by_address) = address_buckets(
        gw,
        &visit,
        client,
        (REPORT_ADDRESS, limits.reports_per_address),
        (REPORT_NETWORK, limits.reports_per_network),
    ) else {
        release().await;
        tracing::warn!(target: "ruum::gateway", "a report without a client address");
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "Reports are not available now.",
        );
    };
    let mut visitors = vec![(
        REPORT_VISITOR,
        visit.visitor_key(),
        limits.reports_per_visitor,
    )];
    visitors.extend(by_address);
    let admitted = gw.reports.admit_all(visit.tenant, &scopes, &visitors).await;
    match admitted {
        Ok(Admit::Counted) => {}
        Ok(Admit::Busy) => {
            release().await;
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "Reports are not available now.",
            );
        }
        Ok(Admit::Limited) => {
            release().await;
            let mut r = error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many reports.",
            );
            if let Ok(v) = HeaderValue::from_str(&limits.window.as_secs().to_string()) {
                r.headers_mut().insert(header::RETRY_AFTER, v);
            }
            return r;
        }
        Err(e) => {
            release().await;
            return store_failed(e);
        }
    }
    let mut wire = visit_wire(gw, &visit).await;
    if records.is_none() {
        // A page that does not say which values the reporter saw gives none of them away, also
        // to a core of the previous release, which does not ask.
        wire.records.clear();
    }
    let report = AppReportWire {
        visit: wire,
        description,
        context,
        choices,
        attach_logs,
        records,
        email: email.filter(|e| !e.trim().is_empty()),
        error_reference: reference.filter(|r| !r.trim().is_empty()),
    };
    match gw.reports.core.file(&report).await {
        Ok(Ok(filed)) => {
            // The report session ends with the report. A failure to end it leaves it claimed
            // (unusable) until it expires.
            if let Err(e) = gw.reports.store.end_session(key).await {
                tracing::warn!(target: "ruum::gateway", error = %e, "a filed report's session did not end");
            }
            let mut body = json!({ "receipt_token": filed.receipt_token });
            if let Some(id) = filed.issue_id {
                body["issue_id"] = json!(id);
            }
            let mut r = json_answer(StatusCode::CREATED, &body);
            set_cookie(&mut r, REPORT_COOKIE, "", 0);
            r
        }
        // The core refused the report: nothing was filed, so the reporter may try again.
        Ok(Err((422, body))) => {
            release().await;
            let message = body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("The report is not valid.");
            invalid(message)
        }
        // The core was busy before it stored anything: the reporter may send the report again.
        Ok(Err((503, _))) => {
            release().await;
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "Reports are not available now.",
            )
        }
        Ok(Err(_)) => {
            release().await;
            unauthenticated()
        }
        // No answer: the report may be filed. The session stays claimed (unusable) until it
        // expires, so it is never filed twice; the reporter starts a new report.
        Err(e) => core_failed(e),
    }
}

/// The paths under `/.ruum-report/` on an app origin: the gateway's `404`, never the app.
pub fn app_origin_refusal(site: &Site) -> Response {
    pages::not_found(site.look())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a `503` with the core's own word says that nothing was stored. After any other one
    /// the report may be stored, so its session stays claimed.
    #[tokio::test]
    async fn a_503_without_the_cores_word_is_no_answer() {
        for (body, not_stored) in [
            (r#"{"error":{"code":"report_not_stored"}}"#, true),
            (r#"{"error":{"code":"unavailable"}}"#, false),
            ("upstream connect error", false),
            ("", false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let router = axum::Router::new()
                .fallback(move || async move { (StatusCode::SERVICE_UNAVAILABLE, body) });
            let server = tokio::spawn(async move { axum::serve(listener, router).await });
            let core = HttpReportCore::new(&base, Some(SecretValue::new("t"))).unwrap();
            let report: AppReportWire = serde_json::from_value(json!({
                "description": "x",
                "visit": {
                    "tenant_id": TenantId::new(), "app_id": NodeId::new(),
                    "deployment_id": Uuid::now_v7(), "environment": "live",
                    "visit": "v_1", "visit_id": Uuid::now_v7(),
                },
            }))
            .unwrap();
            match core.file(&report).await {
                Ok(Err((503, _))) => assert!(not_stored, "{body}"),
                Err(_) => assert!(!not_stored, "{body}"),
                _ => panic!("not a 503: {body}"),
            }
            server.abort();
        }
    }

    #[test]
    fn a_page_reference_holds_for_its_app_visitor_and_time_only() {
        let tokens = UserTokenSigner::from_seed("https://ruum.localhost", [3u8; 32]).unwrap();
        let other_key = UserTokenSigner::from_seed("https://ruum.localhost", [4u8; 32]).unwrap();
        let site = VisitSite {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: Uuid::now_v7(),
        };
        let (page, now) = (session::random_value(), 1_800_000_000);
        let (here, there) = ("203.0.113.7".parse().ok(), "198.51.100.4".parse().ok());
        let make = |s: Option<&str>, a| page_ref(&tokens, site, s, a, &page, now);
        let anonymous = make(None, here).unwrap();
        assert!(!anonymous.contains(&page));
        let open = |t, at, s, a, r: &str, now| page_of_ref(t, at, s, a, r, now);
        let end = now + PAGE_REF_SECONDS;
        let good = open(&tokens, site, None, here, &anonymous, end);
        assert_eq!(good, Some(page.clone()));
        for refused in [
            open(&tokens, site, None, here, &anonymous, end + 1),
            open(&tokens, site, None, there, &anonymous, now),
            open(&tokens, site, None, None, &anonymous, now),
            open(&tokens, site, Some("s1"), here, &anonymous, now),
            open(&other_key, site, None, here, &anonymous, now),
            open(&tokens, site, None, here, &page, now),
        ] {
            assert_eq!(refused, None);
        }
        for other in [
            VisitSite {
                tenant: TenantId::new(),
                ..site
            },
            VisitSite {
                app: NodeId::new(),
                ..site
            },
            VisitSite {
                deployment: Uuid::now_v7(),
                ..site
            },
        ] {
            assert_eq!(open(&tokens, other, None, here, &anonymous, now), None);
        }
        // Two devices of one IPv6 network (Kimi's re-check of the fixes, finding 2).
        let (one, two) = (
            "2001:db8:1:1::1".parse().ok(),
            "2001:db8:1:1::2".parse().ok(),
        );
        let v6 = make(None, one).unwrap();
        assert!(open(&tokens, site, None, one, &v6, now).is_some());
        assert!(open(&tokens, site, None, two, &v6, now).is_none());
        // A signed-in visitor's holds for the app session, wherever the person is.
        let mine = make(Some("s1"), here).unwrap();
        assert!(open(&tokens, site, Some("s1"), there, &mine, now).is_some());
        assert!(open(&tokens, site, Some("s2"), here, &mine, now).is_none());
        assert!(open(&tokens, site, None, here, &mine, now).is_none());
        assert_eq!(make(None, None), None, "no session and no address");
    }

    /// The relations behind the defaults chosen from the measurements of card REPORT-LIM
    /// (`panel/impl-reportlim.md`): change a default only with new numbers.
    #[test]
    fn the_default_limits_keep_their_measured_margins() {
        let l = ReportLimits::default();
        // One address or IPv6 /48 never takes the whole budget of an app.
        assert!(l.handoffs_per_address * 10 <= l.handoffs_per_app);
        assert!(l.reports_per_address * 5 <= l.reports_per_app);
        assert!(l.handoffs_per_network * 5 <= l.handoffs_per_app);
        assert!(l.reports_per_network * 5 <= l.reports_per_app * 2);
        // An address (shared by the people behind one NAT) allows more than one visitor.
        assert!(l.handoffs_per_address >= 2 * l.handoffs_per_visitor);
        assert!(l.reports_per_address >= 2 * l.reports_per_visitor);
        // T-234: 20 tenants must hold their whole share to fill a map of codes or sessions,
        // and a tenant's share holds the sessions of twice its reports in a window.
        assert!(l.max_pending / l.pending_per_tenant >= 20);
        assert!(l.pending_per_tenant >= 2 * l.reports_per_tenant as usize);
        // The store's cost grows with its rows (each write counts its map): the measured
        // capacity holds up to 20,000 rows a map, not more.
        assert!(l.max_pending <= 20_000);
        assert!(l.windows_per_tenant <= l.max_pending);
        // An anonymous visitor has up to three windows, a code or a session one entry (review
        // of REPORT-LIM, change 2).
        assert!(l.windows_per_tenant >= l.pending_per_tenant);
        // A flood of one tenant holds at most half the report pool of a replica (Kimi review
        // of REPORT-LIM).
        assert!(l.admits_per_tenant_at_once >= 1);
        assert!(l.admits_per_tenant_at_once * 2 <= store::REPORT_POOL_SIZE as usize);
        // Admissions of all tenants leave a connection of the pool for the codes and sessions.
        assert!(l.admits_at_once >= l.admits_per_tenant_at_once);
        assert!(l.admits_at_once < store::REPORT_POOL_SIZE as usize);
    }

    /// A store whose admissions take `delay` and that records how many of each tenant run at
    /// once.
    #[derive(Default)]
    struct SlowStore {
        delay: Duration,
        running: std::sync::Mutex<HashMap<TenantId, usize>>,
        most: std::sync::Mutex<HashMap<TenantId, usize>>,
        /// The most admissions of all tenants at once.
        most_in_all: std::sync::Mutex<(usize, usize)>,
    }

    #[async_trait]
    impl ReportStore for SlowStore {
        async fn put(
            &self,
            _: Kind,
            _: [u8; 32],
            _: TenantId,
            _: String,
            _: Duration,
            _: usize,
            _: usize,
        ) -> StoreResult<bool> {
            unreachable!()
        }
        async fn take_code(&self, _: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
            unreachable!()
        }
        async fn session(&self, _: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
            unreachable!()
        }
        async fn count_preview(&self, _: [u8; 32], _: u32) -> StoreResult<Preview> {
            unreachable!()
        }
        async fn claim_session(&self, _: [u8; 32]) -> StoreResult<bool> {
            unreachable!()
        }
        async fn release_session(&self, _: [u8; 32]) -> StoreResult<()> {
            unreachable!()
        }
        async fn end_session(&self, _: [u8; 32]) -> StoreResult<()> {
            unreachable!()
        }
        async fn admit_all(
            &self,
            tenant: TenantId,
            _: &[Bucket],
            _: &[Bucket],
            _: Duration,
            _: usize,
            _: usize,
        ) -> StoreResult<bool> {
            {
                let mut running = self.running.lock().unwrap();
                let n = running.entry(tenant).or_default();
                *n += 1;
                let mut most = self.most.lock().unwrap();
                let m = most.entry(tenant).or_default();
                *m = (*m).max(*n);
                let mut all = self.most_in_all.lock().unwrap();
                all.0 += 1;
                all.1 = all.1.max(all.0);
            }
            tokio::time::sleep(self.delay).await;
            *self.running.lock().unwrap().get_mut(&tenant).unwrap() -= 1;
            self.most_in_all.lock().unwrap().0 -= 1;
            // A flooded tenant is over its limit: refused, as a flood of refused requests.
            Ok(false)
        }
        async fn sweep(&self, _: Duration) -> StoreResult<u64> {
            Ok(0)
        }
    }

    /// Kimi review of REPORT-LIM: a flood of one tenant's requests (refused by the limits, but
    /// each one a call of the store) runs one at a time in a replica; the rest wait at most
    /// [`ADMIT_WAIT`] and are answered `Busy` without a call of the store, and another tenant's
    /// admission does not wait for the flood.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_tenants_flood_takes_one_turn_at_a_time() {
        let store = Arc::new(SlowStore {
            delay: ADMIT_WAIT * 3,
            ..SlowStore::default()
        });
        let config = ReportConfig::of_platform_url("https://ruum.localhost").unwrap();
        let state =
            Arc::new(ReportState::new(config, Arc::new(NoReportCore)).with_store(store.clone()));
        let (flooded, other) = (TenantId::new(), TenantId::new());
        let flood: Vec<_> = (0..16)
            .map(|_| {
                let state = state.clone();
                tokio::spawn(async move { state.admit_all(flooded, &[], &[]).await.unwrap() })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        assert_eq!(
            state.admit_all(other, &[], &[]).await.unwrap(),
            Admit::Limited,
            "the other tenant's store call"
        );
        assert!(
            started.elapsed() < ADMIT_WAIT * 3 + ADMIT_WAIT / 2,
            "the other tenant waited for the flood: {:?}",
            started.elapsed()
        );
        let mut answers = Vec::new();
        for f in flood {
            answers.push(f.await.unwrap());
        }
        let asked = answers.iter().filter(|a| **a == Admit::Limited).count();
        let busy = answers.iter().filter(|a| **a == Admit::Busy).count();
        assert_eq!((asked, busy), (1, 15), "{answers:?}");
        assert_eq!(store.most.lock().unwrap().get(&flooded), Some(&1));
        // No entry is left when no admission is in progress.
        assert_eq!(state.admitting.keys(), 0);
        // The tenant's turn comes again.
        assert_eq!(
            state.admit_all(flooded, &[], &[]).await.unwrap(),
            Admit::Limited
        );
        assert_eq!(state.admitting.keys(), 0);
    }

    /// Kimi re-check of REPORT-LIM, finding 1: many flooded tenants at once hold at most
    /// `admits_at_once` connections of the report pool (one stays for the codes and sessions),
    /// and each waits in one first-come queue with one request, so every tenant gets its turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn many_tenants_share_the_admissions_of_a_replica() {
        let store = Arc::new(SlowStore {
            delay: ADMIT_WAIT / 5,
            ..SlowStore::default()
        });
        let config = ReportConfig::of_platform_url("https://ruum.localhost").unwrap();
        let at_once = config.limits.admits_at_once;
        let state =
            Arc::new(ReportState::new(config, Arc::new(NoReportCore)).with_store(store.clone()));
        // Six tenants, each with a flood of four requests at once.
        let tenants: Vec<TenantId> = (0..6).map(|_| TenantId::new()).collect();
        let mut calls = Vec::new();
        for t in &tenants {
            for _ in 0..4 {
                let (state, t) = (state.clone(), *t);
                calls.push(tokio::spawn(async move {
                    (t, state.admit_all(t, &[], &[]).await.unwrap())
                }));
            }
        }
        let mut asked: HashMap<TenantId, usize> = HashMap::new();
        for c in calls {
            let (t, a) = c.await.unwrap();
            if a == Admit::Limited {
                *asked.entry(t).or_default() += 1;
            }
        }
        let most_in_all = store.most_in_all.lock().unwrap().1;
        assert_eq!(most_in_all, at_once, "admissions of all tenants at once");
        assert!(at_once < store::REPORT_POOL_SIZE as usize);
        // Every tenant had its turn (six tenants, three at once, 200 ms each, 1 s of wait).
        for t in &tenants {
            assert!(asked.get(t).is_some_and(|n| *n >= 1), "{asked:?}");
            assert_eq!(store.most.lock().unwrap().get(t), Some(&1));
        }
        assert_eq!(state.admitting.keys(), 0);
    }

    /// Kimi re-check of REPORT-LIM, finding 2: turns that end at once, time out or are
    /// cancelled leave no entry of their tenant behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ended_and_cancelled_turns_leave_no_entry() {
        let inflight = Arc::new(InFlight::new(2));
        let tenants: Vec<TenantId> = (0..8).map(|_| TenantId::new()).collect();
        for round in 0..20u64 {
            let mut tasks = Vec::new();
            for (i, t) in tenants.iter().enumerate() {
                for j in 0..4u64 {
                    let (inflight, t) = (inflight.clone(), *t);
                    tasks.push(tokio::spawn(async move {
                        let wait = Duration::from_millis((round + j) % 3);
                        if let Some(_turn) = inflight.turn(t, 1, wait).await {
                            tokio::time::sleep(Duration::from_millis((i as u64 + j) % 2)).await;
                        }
                    }));
                }
            }
            // Some requests are cancelled while they wait or hold a turn.
            for (k, task) in tasks.iter().enumerate() {
                if k % 5 == 0 {
                    task.abort();
                }
            }
            for task in tasks {
                let _ = task.await;
            }
            assert_eq!(inflight.keys(), 0, "round {round}");
        }
        // The permits came back: a turn of each tenant comes at once.
        for t in &tenants {
            assert!(inflight.turn(*t, 1, Duration::ZERO).await.is_some());
        }
        assert_eq!(inflight.keys(), 0);
    }

    #[test]
    fn states_follow_the_contract() {
        assert!(valid_state(&"a".repeat(32)));
        assert!(valid_state(&"A-_9".repeat(16)));
        assert!(!valid_state(&"a".repeat(31)));
        assert!(!valid_state(&"a".repeat(65)));
        assert!(!valid_state(&format!("{}=", "a".repeat(32))));
    }

    #[test]
    fn multipart_bodies_parse_strictly() {
        let body = b"--b\r\nContent-Disposition: form-data; name=\"description\"\r\n\r\nIt broke\r\n--b\r\nContent-Disposition: form-data; name=\"choices\"\r\n\r\n{\"*\":\"remove\"}\r\n--b--\r\n";
        let p = parts(body, "b").expect("parts");
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].name, "description");
        assert_eq!(p[0].data, b"It broke");
        assert_eq!(
            text_part(&p, "choices").unwrap().unwrap(),
            "{\"*\":\"remove\"}"
        );
        // A part named twice, a body without the end, or another boundary: refused.
        let twice = b"--b\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--b\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n2\r\n--b--";
        assert!(parts(twice, "b").is_none());
        assert!(
            parts(
                b"--b\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1",
                "b"
            )
            .is_none()
        );
        assert!(parts(body, "c").is_none());
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=\"xyz\""),
        );
        assert_eq!(boundary(&h).as_deref(), Some("xyz"));
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert!(boundary(&h).is_none());
    }

    /// Review of G-4, finding 5: a report takes the traces and raw-copy records of its own
    /// session and site only (one browser visit, anonymous first, then two sessions).
    #[test]
    fn a_report_takes_only_its_own_sessions_traces_and_records() {
        use ruum_core::telemetry::raw_copy::RecordId;
        let visits = session::Visits::default();
        let tenant = TenantId::new();
        let app = NodeId::new();
        let deployment = Uuid::now_v7();
        let site = VisitSite {
            tenant,
            app,
            deployment,
        };
        let other_site = VisitSite {
            app: NodeId::new(),
            ..site
        };
        let cookie = session::random_value();
        let (s1, s2) = (session::random_value(), session::random_value());
        let trace = |n: u8| format!("{n:032x}");
        let record = |n: u8| RecordId {
            id: Uuid::now_v7(),
            time: time::OffsetDateTime::now_utc(),
            trace_id: None,
            available_fields: vec![format!("field{n}")],
        };
        visits.record(&cookie, None, site, trace(1), true);
        visits.record(&cookie, Some(&s1), site, trace(2), true);
        visits.record(&cookie, Some(&s2), site, trace(3), true);
        visits.record(&cookie, Some(&s1), other_site, trace(4), true);
        visits.record_raw(&cookie, Some(&s1), site, vec![record(1)], true);
        visits.record_raw(&cookie, Some(&s2), site, vec![record(2)], true);
        visits.record_raw(&cookie, Some(&s1), other_site, vec![record(3)], true);
        let visit = |session: Option<&String>| Visit {
            tenant,
            app,
            deployment,
            environment: AppEnv::Live,
            session: session.cloned(),
            visit: cookie.clone(),
            public: false,
            subject: None,
            host: String::new(),
        };
        let fields = |w: &ReportVisitWire| {
            w.records
                .iter()
                .flat_map(|r| r.available_fields.clone())
                .collect::<Vec<_>>()
        };
        let anonymous = visit_wire_of(&visits, &visit(None), (Vec::new(), Vec::new()));
        assert_eq!(anonymous.traces, vec![trace(1)]);
        assert!(anonymous.records.is_empty());
        assert!(anonymous.anonymous.is_some());
        let first = visit_wire_of(&visits, &visit(Some(&s1)), (Vec::new(), Vec::new()));
        assert_eq!(first.traces, vec![trace(2)]);
        assert_eq!(fields(&first), vec!["field1".to_string()]);
        let second = visit_wire_of(&visits, &visit(Some(&s2)), (Vec::new(), Vec::new()));
        assert_eq!(second.traces, vec![trace(3)]);
        assert_eq!(fields(&second), vec!["field2".to_string()]);
    }

    /// Card REPORT-5 (backlog T-325): the entries of the shared visit map join this replica's
    /// own, with the same filters (site and session), each once, and at most 64 traces and 256
    /// records, the newest.
    #[test]
    fn a_report_merges_the_shared_visit_map_with_its_own() {
        use ruum_core::telemetry::raw_copy::RecordId;
        let visits = session::Visits::default();
        let (tenant, app, deployment) = (TenantId::new(), NodeId::new(), Uuid::now_v7());
        let site = VisitSite {
            tenant,
            app,
            deployment,
        };
        let other_site = VisitSite {
            deployment: Uuid::now_v7(),
            ..site
        };
        let cookie = session::random_value();
        let s1 = session::random_value();
        let h1 = Some(credential_key(&s1));
        let trace = |n: u32| format!("{n:032x}");
        let record = |n: u32| RecordId {
            id: Uuid::now_v7(),
            time: time::OffsetDateTime::now_utc(),
            trace_id: None,
            available_fields: vec![format!("field{n}")],
        };
        let st = |n: u32, session: Option<[u8; 32]>, site: VisitSite| session::VisitTrace {
            trace_id: trace(n),
            session,
            site,
        };
        // This replica: trace 2 (also shared) and trace 9 (not flushed yet), record 9.
        visits.record(&cookie, Some(&s1), site, trace(2), true);
        visits.record(&cookie, Some(&s1), site, trace(9), true);
        let own = record(9);
        visits.record_raw(&cookie, Some(&s1), site, vec![own.clone()], true);
        let shared_record = record(1);
        let shared = (
            vec![
                st(1, h1, site),
                st(2, h1, site),
                // Another session and another deployment of the same visit: never taken.
                st(3, None, site),
                st(4, h1, other_site),
            ],
            vec![
                session::VisitRecord {
                    record: shared_record.clone(),
                    session: h1,
                    site,
                },
                session::VisitRecord {
                    record: record(5),
                    session: None,
                    site,
                },
                session::VisitRecord {
                    record: own.clone(),
                    session: h1,
                    site,
                },
            ],
        );
        let v = Visit {
            tenant,
            app,
            deployment,
            environment: AppEnv::Live,
            session: Some(s1.clone()),
            visit: cookie.clone(),
            public: false,
            subject: None,
            host: String::new(),
        };
        let w = visit_wire_of(&visits, &v, shared);
        assert_eq!(w.traces, vec![trace(1), trace(2), trace(9)]);
        let ids: Vec<Uuid> = w.records.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![shared_record.id, own.id]);
        // Bounded: the newest 64 traces and 256 records of both.
        let many = (
            (0..100).map(|n| st(100 + n, h1, site)).collect(),
            (0..300)
                .map(|n| session::VisitRecord {
                    record: record(n),
                    session: h1,
                    site,
                })
                .collect(),
        );
        let w = visit_wire_of(&visits, &v, many);
        assert_eq!(w.traces.len(), session::TRACES_PER_VISIT);
        assert_eq!(w.traces.last(), Some(&trace(9)));
        assert_eq!(w.records.len(), session::RECORDS_PER_VISIT);
        assert_eq!(w.records.last().map(|r| r.id), Some(own.id));
    }

    #[test]
    fn the_report_origin_comes_from_the_platform_url() {
        let c = ReportConfig::of_platform_url("https://Ruum.Space/").unwrap();
        assert_eq!(c.platform_host, "ruum.space");
        assert_eq!(c.platform_origin, "https://ruum.space");
        assert!(ReportConfig::of_platform_url("not a url").is_none());
    }

    /// The replica's "full" ends with the window, counted from before the store was asked.
    #[tokio::test]
    async fn a_remembered_full_bucket_ends_with_its_window() {
        let full = FullBuckets::new();
        let (t, a, b) = (TenantId::new(), [1u8; 32], [2u8; 32]);
        let of = |bucket| FullBucket {
            kind: HANDOFF_ADDRESS,
            bucket,
            until: Duration::from_millis(200),
        };
        full.remember(t, of(a), Duration::ZERO);
        full.remember(t, of(b), Duration::from_millis(200));
        assert!(full.any_full(t, &[], &[(HANDOFF_ADDRESS, a, 1)]));
        assert!(!full.any_full(TenantId::new(), &[], &[(HANDOFF_ADDRESS, a, 1)]));
        assert!(!full.any_full(t, &[], &[(HANDOFF_ADDRESS, b, 1)]));
        tokio::time::sleep(Duration::from_millis(210)).await;
        assert!(!full.any_full(t, &[], &[(HANDOFF_ADDRESS, a, 1)]));
    }

    /// Backlog T-344: once one address's bucket is full, subsequent requests from that address
    /// (even with fresh page codes) are answered `Limited` (`429`) from the replica's full-bucket
    /// cache before taking a tenant turn or calling the store, so another visitor of the same
    /// tenant still gets its turn immediately.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_full_bucket_answers_limited_before_taking_a_turn_or_hitting_the_store() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingMemoryStore {
            inner: MemoryReportStore,
            delay: Duration,
            admit_calls: AtomicUsize,
        }

        #[async_trait]
        impl ReportStore for CountingMemoryStore {
            async fn put(
                &self,
                k: Kind,
                key: [u8; 32],
                t: TenantId,
                p: String,
                ttl: Duration,
                max: usize,
                tmax: usize,
            ) -> StoreResult<bool> {
                self.inner.put(k, key, t, p, ttl, max, tmax).await
            }
            async fn take_code(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
                self.inner.take_code(key).await
            }
            async fn session(&self, key: [u8; 32]) -> StoreResult<Option<(TenantId, String)>> {
                self.inner.session(key).await
            }
            async fn count_preview(&self, key: [u8; 32], max: u32) -> StoreResult<Preview> {
                self.inner.count_preview(key, max).await
            }
            async fn claim_session(&self, key: [u8; 32]) -> StoreResult<bool> {
                self.inner.claim_session(key).await
            }
            async fn release_session(&self, key: [u8; 32]) -> StoreResult<()> {
                self.inner.release_session(key).await
            }
            async fn end_session(&self, key: [u8; 32]) -> StoreResult<()> {
                self.inner.end_session(key).await
            }
            async fn admit_all(
                &self,
                t: TenantId,
                scopes: &[Bucket],
                visitors: &[Bucket],
                window: Duration,
                cap: usize,
                tcap: usize,
            ) -> StoreResult<bool> {
                Ok(self
                    .admit_checked(t, scopes, visitors, window, cap, tcap)
                    .await?
                    == AdmitOutcome::Admitted)
            }
            async fn admit_checked(
                &self,
                t: TenantId,
                scopes: &[Bucket],
                visitors: &[Bucket],
                window: Duration,
                cap: usize,
                tcap: usize,
            ) -> StoreResult<AdmitOutcome> {
                self.admit_calls.fetch_add(1, Ordering::SeqCst);
                if !self.delay.is_zero() {
                    tokio::time::sleep(self.delay).await;
                }
                self.inner
                    .admit_checked(t, scopes, visitors, window, cap, tcap)
                    .await
            }
            async fn sweep(&self, window: Duration) -> StoreResult<u64> {
                self.inner.sweep(window).await
            }
        }

        let store = Arc::new(CountingMemoryStore {
            inner: MemoryReportStore::new(),
            delay: Duration::from_millis(50),
            admit_calls: AtomicUsize::new(0),
        });
        let mut config = ReportConfig::of_platform_url("https://ruum.localhost").unwrap();
        config.limits.window = Duration::from_secs(60);
        config.limits.admits_per_tenant_at_once = 1;
        let state =
            Arc::new(ReportState::new(config, Arc::new(NoReportCore)).with_store(store.clone()));

        let tenant = TenantId::new();
        let app = (HANDOFF_APP, credential_key("app-1"), 100);
        let addr_a = (HANDOFF_ADDRESS, credential_key("addr-a"), 2);
        let addr_b = (HANDOFF_ADDRESS, credential_key("addr-b"), 2);

        // First two requests from address A fill its bucket; the third discovers it is full and
        // caches `addr_a` in `full_buckets`.
        for i in 0..2 {
            let page = (HANDOFF_VISITOR, credential_key(&format!("p-{i}")), 30);
            assert_eq!(
                state
                    .admit_all(tenant, &[app], &[page, addr_a])
                    .await
                    .unwrap(),
                Admit::Counted
            );
        }
        let page = (HANDOFF_VISITOR, credential_key("p-2"), 30);
        assert_eq!(
            state
                .admit_all(tenant, &[app], &[page, addr_a])
                .await
                .unwrap(),
            Admit::Limited
        );
        let calls_after_fill = store.admit_calls.load(Ordering::SeqCst);
        assert_eq!(calls_after_fill, 3);

        // Now flood 60 concurrent requests from address A (each with a fresh page code) alongside
        // a legitimate visitor from address B on the SAME tenant.
        let started = std::time::Instant::now();
        let flood: Vec<_> = (0..60)
            .map(|i| {
                let state = state.clone();
                tokio::spawn(async move {
                    let page = (HANDOFF_VISITOR, credential_key(&format!("flood-{i}")), 30);
                    state
                        .admit_all(tenant, &[app], &[page, addr_a])
                        .await
                        .unwrap()
                })
            })
            .collect();
        let page_b = (HANDOFF_VISITOR, credential_key("page-b"), 30);
        let victim = state
            .admit_all(tenant, &[app], &[page_b, addr_b])
            .await
            .unwrap();
        for f in flood {
            assert_eq!(f.await.unwrap(), Admit::Limited);
        }
        assert_eq!(
            victim,
            Admit::Counted,
            "victim on same tenant must not be starved into Busy"
        );
        assert!(
            started.elapsed() < ADMIT_WAIT,
            "victim waited too long: {:?}",
            started.elapsed()
        );
        // Only the 1 legitimate request from address B reached the store (0 of the 60 flood ones).
        assert_eq!(
            store.admit_calls.load(Ordering::SeqCst),
            calls_after_fill + 1
        );
    }

    #[tokio::test]
    async fn open_checks_access_before_reading_the_body() {
        use crate::core_api::{CoreApi, CoreResult};
        use crate::host::{AppHost, MemoryHostLookup, Resolved};
        use crate::static_files::NoSiteFiles;
        use ruum_core::identity::app_sign_in::AppBinding;
        use ruum_core::identity::app_sign_in::wire::{
            AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest,
            PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo,
            SessionRequest,
        };

        struct PrivateCore;

        #[async_trait]
        impl CoreApi for PrivateCore {
            async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
                Ok(None)
            }
            async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
                Ok(None)
            }
            async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
                Ok(None)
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

        let mut gw = Gateway::new(
            crate::Config {
                apps_domain: "ruumapps.localhost".into(),
                platform_url: "https://ruum.test".into(),
                ui_origin: "https://ruum.test".into(),
            },
            Arc::new(MemoryHostLookup::default()),
            Arc::new(PrivateCore),
            UserTokenSigner::generate("https://ruum.test"),
            Arc::new(NoSiteFiles),
        );
        gw.reports = ReportState::new(
            ReportConfig::of_platform_url("https://ruum.test").unwrap(),
            Arc::new(NoReportCore),
        );
        let tenant_id = TenantId::new();
        let app_id = NodeId::new();
        let deployment_id = Uuid::now_v7();
        let site = Site {
            host: AppHost {
                tenant_slug: "acme".into(),
                app_slug: "priv".into(),
                short_id: None,
            },
            name: "priv.acme.ruumapps.localhost".into(),
            resolved: Resolved {
                tenant_id,
                app_id,
                deployment_id,
            },
            info: DeploymentInfo {
                environment: AppEnv::Live,
                access: "platform".into(),
                public_approved: false,
                public_role: None,
                serving: true,
                sandbox: true,
                telemetry_mode: "privacy".into(),
                report_widget_enabled: true,
                report_widget_position: "bottom_right".into(),
            },
            binding: AppBinding::live(tenant_id, app_id),
            ui_origin: "https://ruum.test".into(),
            custom_domain: false,
        };

        let stalled = Body::from_stream(futures::stream::pending::<
            Result<bytes::Bytes, std::io::Error>,
        >());
        let req = Request::builder()
            .method(Method::POST)
            .uri(OPEN_PATH)
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "document")
            .body(stalled)
            .expect("request");
        let resp = tokio::time::timeout(Duration::from_millis(500), open(&gw, &site, req))
            .await
            .expect("unauthenticated open must not wait for a stalled body");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 8192)
            .await
            .expect("html");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("https://ruum.test/report?app_origin="));
        assert!(!text.contains("#page="));
    }
}
