//! The report origin and the report handoff (card G-4; `contracts/apps/gateway.openapi.yaml`
//! "The report origin", `handOffAppReport`, `createReportSession`, `previewAppReport`,
//! `createAppReport`; design 9.7; decision 0006-15 and 0006-19).
//!
//! The consent step of a report runs where app code cannot script it: the report page of the
//! platform origin (`https://ruum.space/report`; the web UI, card U-4b) with the paths under
//! `/.ruum-report/v1/` that Caddy routes to this gateway.
//!
//! - `GET /.ruum/v1/reports/handoff?state=` on the **app origin**: only a top-level navigation
//!   (`Sec-Fetch-Mode: navigate`, so a script of the app cannot collect a code). The gateway
//!   checks the visitor as for any request of the app (an app session, or a visitor of a public
//!   app), makes a one-time code bound to the app, the deployment, the session or visit and
//!   `state`, and redirects to `<platform origin>/report/callback?code=...&state=...`.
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
//! request that a bucket refuses counts nowhere. A new anonymous visit (no visit cookie yet)
//! gets no entry of its own, so a client without cookies cannot make an entry per request. A
//! full window map lets its oldest entry go (review of G-4, finding 2). The codes and sessions
//! of one tenant may take only [`ReportLimits::pending_per_tenant`] of their map, and a request
//! never ends a live code or session of another tenant (Kimi review of G-4, round 4, finding
//! 1): a full map lets go the requesting tenant's own oldest entry, or refuses only that
//! tenant when it holds none. So the visitors of one tenant can never cancel the reports of
//! another tenant; to fill a map, at least `max_pending / pending_per_tenant` tenants must
//! each hold their whole share at once. The codes, the sessions and the windows live in this
//! gateway process (one gateway on staging; several replicas need the session in a shared
//! store: backlog row of this card).
//!
//! The screenshot and the drawing are not stored yet (U-4b stores them): a report with a
//! non-empty `screenshot` or `drawing` part is refused with `422`, never accepted and dropped.

use crate::check::{self, Visitor};
use crate::core_api::{CoreError, CoreResult, credential_key};
use crate::proxy::{self, Frame, gateway_cookie};
use crate::session::{self, VisitSite};
use crate::{Gateway, Site, pages};
use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::{
    AppReportFiled, AppReportWire, PREFIX, ReportAppInfo, ReportAppQuery, ReportPreviewWire,
    ReportVisitWire,
};
use ruum_core::identity::secret::constant_time_eq;
use ruum_core::runtime::SecretValue;
use ruum_core::{NodeId, TenantId};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The handoff path on the app origin.
pub const HANDOFF_PATH: &str = "/.ruum/v1/reports/handoff";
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
    /// `previewAppReport`; `Err(status)` when the core refuses the visit (`403`, `404`).
    async fn preview(&self, v: &ReportVisitWire) -> CoreResult<Result<ReportPreviewWire, u16>>;
    /// `createAppReport`; `Err((status, error JSON))` when the core refuses it.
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
            s @ (reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND) => {
                Ok(Err(s.as_u16()))
            }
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

/// Limits of reports, per fixed window. Not measured yet: first guesses (backlog row of this
/// card, to choose with the person from load tests).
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
    /// Previews per report session.
    pub previews_per_session: u32,
    /// The most codes, sessions and window entries the gateway keeps (each map). A full
    /// window map lets its oldest entry go; a full code or session map lets go the requesting
    /// tenant's own oldest entry, or refuses only that tenant when it holds none.
    pub max_pending: usize,
    /// The most codes (and the most sessions) of one tenant at once: above it only that
    /// tenant's handoffs and sessions are refused.
    pub pending_per_tenant: usize,
}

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
            previews_per_session: 60,
            max_pending: MAX_PENDING,
            pending_per_tenant: MAX_PENDING / 8,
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

/// The visit that a handoff names: only values the gateway itself knows.
#[derive(Clone)]
struct Visit {
    tenant: TenantId,
    app: NodeId,
    deployment: Uuid,
    environment: AppEnv,
    /// The app session secret of a signed-in visitor.
    session: Option<String>,
    /// The visit cookie's value.
    visit: String,
    /// The app is open to everyone (the gateway's `public_open`): its reports count in the
    /// tenant's and the app's buckets, signed in or not.
    public: bool,
    /// The pairwise subject of a signed-in visitor (stable over the person's app sessions).
    subject: Option<String>,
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

struct Grant {
    visit: Visit,
    state: String,
}

struct ReportSession {
    visit: Visit,
    csrf: String,
    previews: u32,
}

/// One entry of [`Pending`].
struct Entry<V> {
    tenant: TenantId,
    at: Instant,
    value: V,
}

/// Codes or sessions, bounded in all and per tenant. Entries have one life (`ttl`) and come in
/// time order, so the oldest entry is at the front of `order`. A tenant that holds its share
/// gets no new entry, and only that tenant is refused (review of G-4, finding 2). A request
/// never ends a live entry of another tenant (Kimi review of G-4, round 4, finding 1): a full
/// map lets go the requesting tenant's own oldest entry, or refuses that tenant when it holds
/// none.
struct Pending<V> {
    entries: HashMap<[u8; 32], Entry<V>>,
    /// Keys in the order they came; a key that is gone from `entries` is skipped.
    order: VecDeque<[u8; 32]>,
    per_tenant: HashMap<TenantId, Holder>,
}

/// The entries of one tenant in [`Pending`]: how many, and their keys in the order they came
/// (a key that is gone is skipped).
#[derive(Default)]
struct Holder {
    count: usize,
    order: VecDeque<[u8; 32]>,
}

impl<V> Default for Pending<V> {
    fn default() -> Self {
        Pending {
            entries: HashMap::new(),
            order: VecDeque::new(),
            per_tenant: HashMap::new(),
        }
    }
}

impl<V> Pending<V> {
    /// Adds `value` under `key`; `false` (and nothing added) when `tenant` holds
    /// `tenant_max` entries already, or when the map is full and `tenant` holds no entry.
    fn insert(
        &mut self,
        key: [u8; 32],
        tenant: TenantId,
        value: V,
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> bool {
        let now = Instant::now();
        // The expired entries, and the keys that are gone, at the front go first.
        while let Some(front) = self.order.front() {
            match self.entries.get(front) {
                Some(e) if now.duration_since(e.at) < ttl => break,
                Some(_) => {
                    let k = *front;
                    self.remove(&k);
                    self.order.pop_front();
                }
                None => {
                    self.order.pop_front();
                }
            }
        }
        if self.per_tenant.get(&tenant).map_or(0, |h| h.count) >= tenant_max.max(1) {
            return false;
        }
        // A full map lets go the requesting tenant's own oldest entry, never another
        // tenant's live entry.
        while self.entries.len() >= max.max(1) {
            if !self.evict_oldest_of(tenant) {
                return false;
            }
        }
        self.entries.insert(
            key,
            Entry {
                tenant,
                at: now,
                value,
            },
        );
        self.order.push_back(key);
        let holder = self.per_tenant.entry(tenant).or_default();
        holder.count += 1;
        holder.order.push_back(key);
        // Keys of removed entries wait in the queues until they reach the front; keep them
        // bounded.
        let entries = &self.entries;
        if holder.order.len() > 2 * holder.count + 64 {
            holder.order.retain(|k| entries.contains_key(k));
        }
        if self.order.len() > 2 * max.max(1) + 64 {
            self.order.retain(|k| entries.contains_key(k));
        }
        true
    }

    /// Removes the oldest entry of `tenant`; `false` when it holds none.
    fn evict_oldest_of(&mut self, tenant: TenantId) -> bool {
        loop {
            let Some(k) = self
                .per_tenant
                .get_mut(&tenant)
                .and_then(|h| h.order.pop_front())
            else {
                // No entry, or only gone keys were left (cannot happen while the count is
                // above 0).
                self.per_tenant.remove(&tenant);
                return false;
            };
            if self.remove(&k).is_some() {
                return true;
            }
        }
    }

    fn remove(&mut self, key: &[u8; 32]) -> Option<Entry<V>> {
        let e = self.entries.remove(key)?;
        if let Some(h) = self.per_tenant.get_mut(&e.tenant) {
            h.count -= 1;
            if h.count == 0 {
                self.per_tenant.remove(&e.tenant);
            }
        }
        Some(e)
    }

    fn get_mut(&mut self, key: &[u8; 32]) -> Option<&mut Entry<V>> {
        self.entries.get_mut(key)
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Fixed-window counters, bounded: a full map lets its oldest entry go.
#[derive(Default)]
struct Counts {
    counts: HashMap<(u8, [u8; 32]), (Instant, u32)>,
    /// Keys in the order they came (every key of `counts` once).
    order: VecDeque<(u8, [u8; 32])>,
}

impl Counts {
    /// Whether one more under `key` is within `max` in `window`.
    fn room(&self, key: &(u8, [u8; 32]), max: u32, now: Instant, window: Duration) -> bool {
        match self.counts.get(key) {
            Some((start, n)) if now.duration_since(*start) < window => *n < max,
            _ => max > 0,
        }
    }

    /// Counts one under `key`.
    fn count(&mut self, key: (u8, [u8; 32]), now: Instant, window: Duration, cap: usize) {
        if let Some(e) = self.counts.get_mut(&key) {
            if now.duration_since(e.0) >= window {
                *e = (now, 1);
            } else {
                e.1 += 1;
            }
            return;
        }
        while let Some(front) = self.order.front() {
            let expired = self
                .counts
                .get(front)
                .is_none_or(|(start, _)| now.duration_since(*start) >= window);
            if !expired && self.counts.len() < cap.max(1) {
                break;
            }
            let k = *front;
            self.order.pop_front();
            self.counts.remove(&k);
        }
        self.counts.insert(key, (now, 1));
        self.order.push_back(key);
    }
}

/// The limits' windows: the buckets of apps and tenants, and the buckets of visitors, in two
/// maps (so visitors never push out the bucket of an app).
#[derive(Default)]
struct Windows {
    scopes: Counts,
    visitors: Counts,
}

/// A bucket to count in: its kind, its key and its most per window.
type Bucket = (u8, [u8; 32], u32);

impl Windows {
    /// Counts one in each of `scopes` (apps, tenants) and in `visitor`, only when every one of
    /// them has room: a request that one bucket refuses counts in none.
    fn admit(
        &mut self,
        scopes: &[Bucket],
        visitor: Option<Bucket>,
        window: Duration,
        cap: usize,
    ) -> bool {
        let now = Instant::now();
        let all_room = scopes
            .iter()
            .all(|(k, key, max)| self.scopes.room(&(*k, *key), *max, now, window))
            && visitor.is_none_or(|(k, key, max)| self.visitors.room(&(k, key), max, now, window));
        if !all_room {
            return false;
        }
        for (k, key, _) in scopes {
            self.scopes.count((*k, *key), now, window, cap);
        }
        if let Some((k, key, _)) = visitor {
            self.visitors.count((k, key), now, window, cap);
        }
        true
    }
}

const HANDOFF_VISITOR: u8 = 1;
const HANDOFF_APP: u8 = 2;
const REPORT_VISITOR: u8 = 3;
const REPORT_APP: u8 = 4;
const HANDOFF_TENANT: u8 = 5;
const REPORT_TENANT: u8 = 6;

/// The sizes of the report state's maps (tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingSizes {
    pub codes: usize,
    pub sessions: usize,
    pub visitor_windows: usize,
    pub scope_windows: usize,
}

/// The reports part of a gateway.
pub struct ReportState {
    config: Option<ReportConfig>,
    core: Arc<dyn ReportCore>,
    codes: Mutex<Pending<Grant>>,
    sessions: Mutex<Pending<ReportSession>>,
    windows: Mutex<Windows>,
    code_ttl: Duration,
}

impl ReportState {
    /// No report origin: the handoff and every report path answer `404`.
    pub fn disabled() -> Self {
        ReportState {
            config: None,
            core: Arc::new(NoReportCore),
            codes: Mutex::default(),
            sessions: Mutex::default(),
            windows: Mutex::default(),
            code_ttl: CODE_TTL,
        }
    }

    pub fn new(config: ReportConfig, core: Arc<dyn ReportCore>) -> Self {
        ReportState {
            config: Some(config),
            core,
            ..Self::disabled()
        }
    }

    /// Tests: a shorter life of the handoff codes.
    pub fn with_code_ttl(mut self, ttl: Duration) -> Self {
        self.code_ttl = ttl;
        self
    }

    /// The host of the report origin, when reports are configured.
    pub fn platform_host(&self) -> Option<&str> {
        self.config.as_ref().map(|c| c.platform_host.as_str())
    }

    fn admit(&self, scopes: &[Bucket], visitor: Option<Bucket>) -> bool {
        let limits = self.limits();
        self.windows.lock().expect("report windows").admit(
            scopes,
            visitor,
            limits.window,
            limits.max_pending,
        )
    }

    fn limits(&self) -> ReportLimits {
        self.config.as_ref().map(|c| c.limits).unwrap_or_default()
    }

    /// The sizes of the maps of codes, sessions and windows (tests).
    pub fn sizes(&self) -> PendingSizes {
        let windows = self.windows.lock().expect("report windows");
        PendingSizes {
            codes: self.codes.lock().expect("report codes").len(),
            sessions: self.sessions.lock().expect("report sessions").len(),
            visitor_windows: windows.visitors.counts.len(),
            scope_windows: windows.scopes.counts.len(),
        }
    }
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

// ---------------------------------------------------------------------------- the handoff

/// `GET /.ruum/v1/reports/handoff?state=` on the app origin (see the module docs).
pub async fn handoff(
    gw: &Gateway,
    site: &Site,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
) -> Response {
    let Some(config) = &gw.reports.config else {
        return pages::not_found(site.look());
    };
    if method != Method::GET {
        return pages::not_found(site.look());
    }
    // A top-level navigation only: a script of the app cannot collect a code.
    let navigate = headers
        .get_all("sec-fetch-mode")
        .iter()
        .map(|v| v.to_str().unwrap_or(""))
        .collect::<Vec<_>>();
    if navigate != ["navigate"] {
        return pages::bad_request(site.look());
    }
    let state = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .filter(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .collect::<Vec<_>>();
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
        check::Outcome::Unavailable => return pages::unavailable(site.look()),
        check::Outcome::BadRequest => return pages::bad_request(site.look()),
    };
    let (visit_cookie, new_visit) = session::visit_of(headers);
    let (session, subject) = match visitor {
        Visitor::User { session, info } => (Some(session), Some(info.sub)),
        Visitor::Anonymous { .. } => (None, None),
        // Agents, partners, and calling apps file no reports of the people who use the app.
        Visitor::Agent { .. } | Visitor::Partner { .. } | Visitor::App { .. } => {
            return pages::forbidden(site.look());
        }
    };
    let visit = Visit {
        tenant: site.resolved.tenant_id,
        app: site.resolved.app_id,
        deployment: site.resolved.deployment_id,
        environment: site.info.environment,
        session,
        visit: visit_cookie.clone(),
        public: site.info.environment == AppEnv::Live
            && site.info.access == "public"
            && site.info.public_approved,
        subject,
    };
    let limits = config.limits;
    // The tenant's and the app's buckets first (anonymous visitors of a public app); a refused
    // request counts nowhere. A new anonymous visit has counted nothing yet and gets no entry,
    // so a client that sends no cookie cannot make an entry per request.
    let scopes = public_buckets(
        &visit,
        HANDOFF_TENANT,
        limits.handoffs_per_tenant,
        HANDOFF_APP,
        limits.handoffs_per_app,
    );
    let visitor = (visit.session.is_some() || !new_visit).then(|| {
        (
            HANDOFF_VISITOR,
            visit.visitor_key(),
            limits.handoffs_per_visitor,
        )
    });
    if !gw.reports.admit(&scopes, visitor) {
        return pages::rate_limited(site.look(), limits.window.as_secs());
    }
    let code = session::random_value();
    let tenant = visit.tenant;
    let added = gw.reports.codes.lock().expect("report codes").insert(
        credential_key(&code),
        tenant,
        Grant {
            visit,
            state: state.clone(),
        },
        gw.reports.code_ttl,
        limits.max_pending,
        limits.pending_per_tenant,
    );
    if !added {
        return pages::rate_limited(site.look(), gw.reports.code_ttl.as_secs());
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
    if new_visit && let Ok(v) = HeaderValue::from_str(&session::visit_cookie(&visit_cookie)) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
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
    // The code is spent by any try (one attempt per code).
    let grant = gw
        .reports
        .codes
        .lock()
        .expect("report codes")
        .remove(&credential_key(&body.code));
    let Some(Entry {
        at, value: grant, ..
    }) = grant
    else {
        return bad();
    };
    let cookie_ok = gateway_cookie(&headers, STATE_COOKIE)
        .is_some_and(|c| constant_time_eq(c.as_bytes(), body.state.as_bytes()));
    if at.elapsed() >= gw.reports.code_ttl
        || !constant_time_eq(grant.state.as_bytes(), body.state.as_bytes())
        || !cookie_ok
    {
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
    let added = gw.reports.sessions.lock().expect("report sessions").insert(
        credential_key(&id),
        tenant,
        ReportSession {
            visit: grant.visit,
            csrf: csrf.clone(),
            previews: 0,
        },
        SESSION_TTL,
        limits.max_pending,
        limits.pending_per_tenant,
    );
    if !added {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many report sessions.",
        );
    }
    let expires =
        time::OffsetDateTime::now_utc() + time::Duration::seconds(SESSION_TTL.as_secs() as i64);
    let mut r = json_answer(
        StatusCode::CREATED,
        &json!({
            "csrf_token": csrf,
            "app_name": app.app_name,
            "expires_at": expires
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
        }),
    );
    set_cookie(&mut r, REPORT_COOKIE, &id, SESSION_TTL.as_secs());
    set_cookie(&mut r, STATE_COOKIE, "", 0);
    r
}

/// The report session of a request with its CSRF header: `Err` is the answer (`401` without a
/// live session, `403` with a missing or wrong token).
fn session_of(gw: &Gateway, headers: &HeaderMap) -> Result<([u8; 32], Visit), Box<Response>> {
    let Some(id) = gateway_cookie(headers, REPORT_COOKIE) else {
        return Err(Box::new(unauthenticated()));
    };
    let key = credential_key(&id);
    let mut sessions = gw.reports.sessions.lock().expect("report sessions");
    let Some(s) = sessions.get_mut(&key) else {
        return Err(Box::new(unauthenticated()));
    };
    if s.at.elapsed() >= SESSION_TTL {
        sessions.remove(&key);
        return Err(Box::new(unauthenticated()));
    }
    let s = &s.value;
    let mut csrf = headers.get_all(CSRF_HEADER).iter();
    let ok = match (csrf.next(), csrf.next()) {
        (Some(v), None) => constant_time_eq(v.as_bytes(), s.csrf.as_bytes()),
        _ => false,
    };
    if !ok {
        return Err(Box::new(csrf_refused()));
    }
    Ok((key, s.visit.clone()))
}

/// What the core gets about the visit: the gateway's cookies and visit map only.
fn visit_wire(gw: &Gateway, v: &Visit) -> ReportVisitWire {
    visit_wire_of(&gw.visits, v)
}

fn visit_wire_of(visits: &session::Visits, v: &Visit) -> ReportVisitWire {
    let site = VisitSite {
        tenant: v.tenant,
        app: v.app,
        deployment: v.deployment,
    };
    let session_hash = v.session.as_deref().map(credential_key);
    let traces = visits
        .traces(&v.visit)
        .into_iter()
        // The traces of this session only: an anonymous report never takes the traces that
        // a signed-in session of the same browser started, and the other way round.
        .filter(|t| t.site == site && t.session == session_hash)
        .map(|t| t.trace_id)
        .collect();
    // Raw copies exist only for a signed-in visitor, and only of this session and site.
    let records = match session_hash {
        Some(h) => visits
            .records(&v.visit)
            .into_iter()
            .filter(|r| r.site == site && r.session == Some(h))
            .map(|r| r.record)
            .collect(),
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
    let (key, visit) = match session_of(gw, headers) {
        Ok(s) => s,
        Err(r) => return *r,
    };
    {
        let mut sessions = gw.reports.sessions.lock().expect("report sessions");
        let Some(s) = sessions.get_mut(&key).map(|e| &mut e.value) else {
            return unauthenticated();
        };
        if s.previews >= gw.reports.limits().previews_per_session {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many requests.",
            );
        }
        s.previews += 1;
    }
    match gw.reports.core.preview(&visit_wire(gw, &visit)).await {
        Ok(Ok(p)) => json_answer(
            StatusCode::OK,
            &serde_json::to_value(&p).unwrap_or(Value::Null),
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

async fn create_report(gw: &Gateway, req: Request) -> Response {
    let headers = req.headers().clone();
    let (key, visit) = match session_of(gw, &headers) {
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
    // Limits: per tenant and per app for anonymous visitors of a public app (counted first),
    // and per visitor; a refused report counts nowhere.
    let limits = gw.reports.limits();
    let scopes = public_buckets(
        &visit,
        REPORT_TENANT,
        limits.reports_per_tenant,
        REPORT_APP,
        limits.reports_per_app,
    );
    if !gw.reports.admit(
        &scopes,
        Some((
            REPORT_VISITOR,
            visit.visitor_key(),
            limits.reports_per_visitor,
        )),
    ) {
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
    let report = AppReportWire {
        visit: visit_wire(gw, &visit),
        description,
        context,
        choices,
        attach_logs,
        email: email.filter(|e| !e.trim().is_empty()),
        error_reference: reference.filter(|r| !r.trim().is_empty()),
    };
    match gw.reports.core.file(&report).await {
        Ok(Ok(filed)) => {
            // The report session ends with the report.
            gw.reports
                .sessions
                .lock()
                .expect("report sessions")
                .remove(&key);
            let mut body = json!({ "receipt_token": filed.receipt_token });
            if let Some(id) = filed.issue_id {
                body["issue_id"] = json!(id);
            }
            let mut r = json_answer(StatusCode::CREATED, &body);
            set_cookie(&mut r, REPORT_COOKIE, "", 0);
            r
        }
        Ok(Err((422, body))) => {
            let message = body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("The report is not valid.");
            invalid(message)
        }
        Ok(Err(_)) => unauthenticated(),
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

    #[test]
    fn windows_count_per_key_and_reset() {
        let mut w = Windows::default();
        let k = [1u8; 32];
        let window = Duration::from_millis(50);
        let v = |kind, key| Some((kind, key, 2));
        assert!(w.admit(&[], v(1, k), window, 100));
        assert!(w.admit(&[], v(1, k), window, 100));
        assert!(!w.admit(&[], v(1, k), window, 100));
        // Another kind or key has its own count.
        assert!(w.admit(&[], v(2, k), window, 100));
        assert!(w.admit(&[], v(1, [2u8; 32]), window, 100));
        std::thread::sleep(Duration::from_millis(60));
        assert!(w.admit(&[], v(1, k), window, 100));
    }

    /// Review of G-4, finding 2: the app's bucket is checked first, and a request that a
    /// bucket refuses counts in no other bucket.
    #[test]
    fn a_refused_request_counts_nowhere() {
        let mut w = Windows::default();
        let window = Duration::from_secs(60);
        let app = (HANDOFF_APP, [7u8; 32], 1);
        assert!(w.admit(&[app], Some((HANDOFF_VISITOR, [1u8; 32], 5)), window, 100));
        assert_eq!(w.visitors.counts.len(), 1);
        // The app is full: other visitors are refused and get no entry.
        for i in 2..50u8 {
            assert!(!w.admit(&[app], Some((HANDOFF_VISITOR, [i; 32], 5)), window, 100));
        }
        assert_eq!(w.visitors.counts.len(), 1, "a refused request made entries");
        // The visitor's own bucket refuses: the app's bucket did not count it.
        let mut w = Windows::default();
        let visitor = Some((HANDOFF_VISITOR, [1u8; 32], 1));
        let app = (HANDOFF_APP, [7u8; 32], 2);
        assert!(w.admit(&[app], visitor, window, 100));
        assert!(!w.admit(&[app], visitor, window, 100));
        assert!(w.admit(&[app], Some((HANDOFF_VISITOR, [2u8; 32], 1)), window, 100));
    }

    /// Review of G-4, finding 2: a full window map lets its oldest entry go; it never refuses
    /// a new visitor.
    #[test]
    fn a_full_window_map_never_refuses_everybody() {
        let mut w = Windows::default();
        let window = Duration::from_secs(60);
        for i in 0..=255u8 {
            assert!(
                w.admit(&[], Some((HANDOFF_VISITOR, [i; 32], 1)), window, 16),
                "visitor {i} was refused"
            );
        }
        assert!(w.visitors.counts.len() <= 16);
        assert_eq!(w.visitors.counts.len(), w.visitors.order.len());
    }

    /// Review of G-4, finding 2: codes and sessions are bounded per tenant. Kimi review of
    /// G-4, round 4, finding 1: a full map never ends another tenant's live entry, whether
    /// that tenant holds fewer, as many or more entries than the requester.
    #[test]
    fn pending_entries_are_bounded_per_tenant_and_in_all() {
        let ttl = Duration::from_secs(60);
        let mut p: Pending<u32> = Pending::default();
        let (a, b) = (TenantId::new(), TenantId::new());
        let key = |i: u32| credential_key(&format!("k{i}"));
        // Tenant a holds its share (2 of 4): only tenant a is refused.
        assert!(p.insert(key(1), a, 1, ttl, 4, 2));
        assert!(p.insert(key(2), a, 2, ttl, 4, 2));
        assert!(!p.insert(key(3), a, 3, ttl, 4, 2));
        assert!(p.insert(key(4), b, 4, ttl, 4, 2));
        assert!(p.insert(key(5), b, 5, ttl, 4, 2));
        // Full: a new tenant that holds nothing is refused; nobody's entry goes.
        let c = TenantId::new();
        assert!(!p.insert(key(6), c, 6, ttl, 4, 2));
        assert_eq!(p.len(), 4);
        for i in [1, 2, 4, 5] {
            assert!(p.get_mut(&key(i)).is_some(), "entry {i} went");
        }
        assert!(p.get_mut(&key(6)).is_none());
        // The victims hold codes or sessions first (an equal, a larger and a smaller holder);
        // the attacker fills the rest of the map and keeps asking.
        let mut q: Pending<u32> = Pending::default();
        let (equal, big, small, attacker) = (
            TenantId::new(),
            TenantId::new(),
            TenantId::new(),
            TenantId::new(),
        );
        for i in 100..103 {
            assert!(q.insert(key(i), equal, i, ttl, 10, 4));
        }
        for i in 200..204 {
            assert!(q.insert(key(i), big, i, ttl, 10, 4));
        }
        assert!(q.insert(key(300), small, 300, ttl, 10, 4));
        for i in 400..402 {
            assert!(q.insert(key(i), attacker, i, ttl, 10, 4));
        }
        assert_eq!(q.len(), 10);
        for i in 402..500 {
            // Full: the attacker's new entry takes the place of its own oldest entry.
            assert!(q.insert(key(i), attacker, i, ttl, 10, 4));
            assert_eq!(q.len(), 10);
        }
        let victims = (100..103).chain(200..204).chain([300]);
        for i in victims {
            assert!(q.get_mut(&key(i)).is_some(), "the victim's entry {i} went");
        }
        assert!(q.get_mut(&key(400)).is_none(), "the attacker's oldest goes");
        assert!(q.get_mut(&key(499)).is_some());
        // A tenant without an entry in the full map is refused, and only it.
        assert!(!q.insert(key(600), TenantId::new(), 600, ttl, 10, 4));
        assert_eq!(q.remove(&key(300)).map(|e| e.value), Some(300));
        assert!(q.insert(key(601), TenantId::new(), 601, ttl, 10, 4));
        // A removed entry frees its tenant's share (and a place in the full map).
        assert_eq!(p.remove(&key(5)).map(|e| e.value), Some(5));
        let e = TenantId::new();
        assert!(p.insert(key(7), e, 7, ttl, 4, 1));
        assert!(!p.insert(key(8), e, 8, ttl, 4, 1));
        assert_eq!(p.remove(&key(7)).map(|e| e.value), Some(7));
        assert!(p.insert(key(8), e, 8, ttl, 4, 1));
        // Expired entries go first.
        let mut p: Pending<u32> = Pending::default();
        assert!(p.insert(key(1), a, 1, Duration::ZERO, 4, 1));
        assert!(p.insert(key(2), a, 2, Duration::ZERO, 4, 1));
        assert_eq!(p.len(), 1);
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
        visits.record(&cookie, None, site, trace(1));
        visits.record(&cookie, Some(&s1), site, trace(2));
        visits.record(&cookie, Some(&s2), site, trace(3));
        visits.record(&cookie, Some(&s1), other_site, trace(4));
        visits.record_raw(&cookie, Some(&s1), site, vec![record(1)]);
        visits.record_raw(&cookie, Some(&s2), site, vec![record(2)]);
        visits.record_raw(&cookie, Some(&s1), other_site, vec![record(3)]);
        let visit = |session: Option<&String>| Visit {
            tenant,
            app,
            deployment,
            environment: AppEnv::Live,
            session: session.cloned(),
            visit: cookie.clone(),
            public: false,
            subject: None,
        };
        let fields = |w: &ReportVisitWire| {
            w.records
                .iter()
                .flat_map(|r| r.available_fields.clone())
                .collect::<Vec<_>>()
        };
        let anonymous = visit_wire_of(&visits, &visit(None));
        assert_eq!(anonymous.traces, vec![trace(1)]);
        assert!(anonymous.records.is_empty());
        assert!(anonymous.anonymous.is_some());
        let first = visit_wire_of(&visits, &visit(Some(&s1)));
        assert_eq!(first.traces, vec![trace(2)]);
        assert_eq!(fields(&first), vec!["field1".to_string()]);
        let second = visit_wire_of(&visits, &visit(Some(&s2)));
        assert_eq!(second.traces, vec![trace(3)]);
        assert_eq!(fields(&second), vec!["field2".to_string()]);
    }

    #[test]
    fn the_report_origin_comes_from_the_platform_url() {
        let c = ReportConfig::of_platform_url("https://Ruum.Space/").unwrap();
        assert_eq!(c.platform_host, "ruum.space");
        assert_eq!(c.platform_origin, "https://ruum.space");
        assert!(ReportConfig::of_platform_url("not a url").is_none());
    }
}
