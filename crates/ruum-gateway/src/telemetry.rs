//! Frontend telemetry and the browser script (`/.ruum/v1/script.js`, `/.ruum/v1/telemetry`,
//! card G-2; `contracts/apps/gateway.openapi.yaml`; `docs/DESIGN.md` 9.6 and 9.7; decision
//! 0006-1, 0006-13, 0006-15, 0006-17, 0006-19).
//!
//! - `GET /.ruum/v1/script.js`: serves the built browser script (`browser/dist/script.js`)
//!   wrapped in a closure with the app's effective mode (`privacy` or `full`; previews always
//!   `full`) and the report widget configuration (shown only when both the server switch
//!   `reports.widget_enabled` and the app's `report_widget.enabled` allow it). Sets no cookies.
//!   In a live app the full mode only makes the script **ask** the visitor; it records in full
//!   after a yes (card CONSENT-1; the person's decision of 2026-12-22).
//! - `POST /.ruum/v1/telemetry`: accepts `application/json` and `text/plain` batches (for
//!   `navigator.sendBeacon`) up to 64 KiB and 50 events. An `access: platform` app refuses a
//!   batch without an app session (`401`). Rate limited per visitor and per app (`429`; dropped
//!   events are counted). Strips query strings, fragments, IP addresses, cookies, bodies, form
//!   values and any body identity fields (`visit`, `app`, `tenant`, `resource`, `ruum.*`),
//!   enforces privacy mode server-side, takes a `trace_id` only when the page proved
//!   that trace ([`session::trace_proof`]), adds the gateway-verified identity (`tenant`, `app`, `deployment`,
//!   `environment`, pairwise `user` and the hash of the page's code as `visit`), and forwards the cleaned batch to the
//!   core over the internal API with the gateway's credential. The gateway holds no tenant keys
//!   and never classifies fields. Reads and sets no cookie but the app session's.

use crate::check::{self, Visitor};
use crate::core_api::{CoreError, CoreResult, credential_key};
use crate::proxy;
use crate::session;
use crate::{Gateway, Site, pages};
use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::{
    BrowserEventKind, BrowserEventWire, BrowserFieldValue, BrowserTelemetryRequest,
    BrowserTelemetryResponse, PREFIX, WebVitalName, WebVitalWire,
};
use ruum_core::runtime::SecretValue;
use ruum_core::{NodeId, TenantId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ops::Range;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::OffsetDateTime;

/// The gateway path of the browser script.
pub const SCRIPT_PATH: &str = "/.ruum/v1/script.js";
/// The gateway path of browser telemetry ingestion.
pub const TELEMETRY_PATH: &str = "/.ruum/v1/telemetry";
/// The largest accepted telemetry batch body (`413` above this: 64 KiB).
pub const MAX_BATCH_BYTES: usize = 64 * 1024;
/// The most events in one batch (`TelemetryBatch.events.maxItems`).
pub const MAX_EVENTS: usize = 50;
/// Field length caps (`BrowserEvent` of `gateway.openapi.yaml`).
pub const MAX_ROUTE_CHARS: usize = 500;
pub const MAX_MESSAGE_CHARS: usize = 2000;
pub const MAX_TEMPLATE_CHARS: usize = 500;
pub const MAX_STACK_CHARS: usize = 8000;
pub const MAX_FIELDS: usize = 30;
/// Maximum allowed clock skew for event timestamps.
/// The largest Web Vital value kept (an hour in milliseconds; CLS is far below it). A larger
/// one is not a measurement (review of G-2, note 12).
pub const MAX_WEB_VITAL: f64 = 3_600_000.0;
/// The largest body the gateway forwards to the core: the core's cap
/// (`MAX_INTERNAL_TELEMETRY_BYTES` of the internal route). Cleaning can make text longer
/// (`::1` becomes `[redacted-ip]`); a batch that grows past it answers `413` here instead of a
/// `503` from the core (review of G-2, note 7).
pub const MAX_FORWARD_BYTES: usize = 128 * 1024;
const MAX_FUTURE_SKEW: time::Duration = time::Duration::minutes(5);
const MAX_PAST_SKEW: time::Duration = time::Duration::hours(24);

/// The built browser script (`crates/ruum-gateway/browser/dist/script.js`).
pub const BUILT_SCRIPT: &str = include_str!("../browser/dist/script.js");

// ---------------------------------------------------------------------------- sink

/// Sends a cleaned browser telemetry batch from the gateway to the core's internal API.
#[async_trait]
pub trait TelemetrySink: Send + Sync {
    async fn send(&self, batch: &BrowserTelemetryRequest) -> CoreResult<BrowserTelemetryResponse>;
}

/// [`TelemetrySink`] over HTTP to `POST /internal/gateway/v1/telemetry` with the gateway's
/// bearer credential (`RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`).
pub struct HttpTelemetrySink {
    base: String,
    token: Option<SecretValue>,
    client: reqwest::Client,
}

impl HttpTelemetrySink {
    /// Creates an HTTP sink targeting the core's internal listener at `base`. Never uses an
    /// environment proxy and never follows redirects.
    pub fn new(base: &str, token: Option<SecretValue>) -> CoreResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| CoreError(e.to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            token,
            client,
        })
    }

    /// Reads the gateway's bearer token from `path` (trimmed; never logged).
    pub fn from_token_file(base: &str, path: &std::path::Path) -> CoreResult<Self> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            CoreError(format!(
                "cannot read the browser telemetry token file {}: {}",
                path.display(),
                e.kind()
            ))
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError(
                "the browser telemetry token file is empty".into(),
            ));
        }
        Self::new(base, Some(SecretValue::new(trimmed.to_owned())))
    }
}

#[async_trait]
impl TelemetrySink for HttpTelemetrySink {
    async fn send(&self, batch: &BrowserTelemetryRequest) -> CoreResult<BrowserTelemetryResponse> {
        let Some(token) = &self.token else {
            return Err(CoreError(
                "browser telemetry credential is not configured".into(),
            ));
        };
        let r = self
            .client
            .post(format!("{}{PREFIX}/telemetry", self.base))
            .header(header::AUTHORIZATION, format!("Bearer {}", token.expose()))
            .json(batch)
            .send()
            .await
            .map_err(|e| CoreError(format!("/telemetry: {}", e.without_url())))?;
        let status = r.status();
        if !status.is_success() {
            return Err(CoreError(format!("/telemetry: status {status}")));
        }
        r.json::<BrowserTelemetryResponse>()
            .await
            .map_err(|e| CoreError(format!("/telemetry: {}", e.without_url())))
    }
}

/// A sink that fails closed when telemetry ingestion is not wired.
pub struct NoTelemetrySink;

#[async_trait]
impl TelemetrySink for NoTelemetrySink {
    async fn send(&self, _: &BrowserTelemetryRequest) -> CoreResult<BrowserTelemetryResponse> {
        Err(CoreError("browser telemetry sink is not configured".into()))
    }
}

// ---------------------------------------------------------------------------- config & rate limits

/// Rate limits of `POST /.ruum/v1/telemetry` (per visitor and per app).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TelemetryRateLimits {
    pub visitor_batches_per_window: usize,
    pub visitor_events_per_window: usize,
    pub app_batches_per_window: usize,
    pub app_events_per_window: usize,
    /// Batches and events per app and window of all anonymous visitors together. An anonymous
    /// visitor has no credential the gateway can trust: a client can make a new well-formed page
    /// code for every batch.
    /// So anonymous batches get no bucket of their own; they share this part of the app's
    /// bucket, and signed-in visitors and agents keep the rest (Kimi review of G-2, finding 4;
    /// re-check finding 2; independent review finding 5).
    pub anonymous_batches_per_window: usize,
    pub anonymous_events_per_window: usize,
    pub max_visitors: usize,
    pub max_apps: usize,
    pub window: Duration,
}

impl Default for TelemetryRateLimits {
    fn default() -> Self {
        Self {
            visitor_batches_per_window: 60,
            visitor_events_per_window: 300,
            app_batches_per_window: 600,
            app_events_per_window: 6_000,
            anonymous_batches_per_window: 300,
            anonymous_events_per_window: 3_000,
            max_visitors: 100_000,
            max_apps: 10_000,
            window: Duration::from_secs(60),
        }
    }
}

/// Settings of the gateway's browser script and telemetry module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TelemetryConfig {
    /// Server switch `reports.widget_enabled` (default **off** until card G-4).
    pub report_widget_enabled: bool,
    pub limits: TelemetryRateLimits,
}

/// Counters of browser telemetry batches and dropped events.
#[derive(Default)]
pub struct TelemetryStats {
    pub accepted_batches: AtomicU64,
    pub accepted_events: AtomicU64,
    pub dropped_rate_limit_batches: AtomicU64,
    pub dropped_rate_limit_events: AtomicU64,
    pub dropped_privacy_events: AtomicU64,
    pub dropped_invalid_events: AtomicU64,
}

/// Point-in-time snapshot of [`TelemetryStats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TelemetryStatsSnapshot {
    pub accepted_batches: u64,
    pub accepted_events: u64,
    pub dropped_rate_limit_batches: u64,
    pub dropped_rate_limit_events: u64,
    pub dropped_privacy_events: u64,
    pub dropped_invalid_events: u64,
}

impl TelemetryStats {
    pub fn snapshot(&self) -> TelemetryStatsSnapshot {
        TelemetryStatsSnapshot {
            accepted_batches: self.accepted_batches.load(Ordering::Relaxed),
            accepted_events: self.accepted_events.load(Ordering::Relaxed),
            dropped_rate_limit_batches: self.dropped_rate_limit_batches.load(Ordering::Relaxed),
            dropped_rate_limit_events: self.dropped_rate_limit_events.load(Ordering::Relaxed),
            dropped_privacy_events: self.dropped_privacy_events.load(Ordering::Relaxed),
            dropped_invalid_events: self.dropped_invalid_events.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy)]
struct WindowCount {
    started: Instant,
    batches: usize,
    events: usize,
}

impl WindowCount {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            batches: 0,
            events: 0,
        }
    }

    fn roll(&mut self, now: Instant, window: Duration) {
        if now.duration_since(self.started) >= window {
            self.started = now;
            self.batches = 0;
            self.events = 0;
        }
    }

    fn expired(&self, now: Instant, window: Duration) -> bool {
        now.duration_since(self.started) >= window
    }
}

#[derive(Default)]
struct LimiterState {
    visitors: HashMap<(TenantId, NodeId, [u8; 32]), WindowCount>,
    apps: HashMap<(TenantId, NodeId), WindowCount>,
    anonymous: HashMap<(TenantId, NodeId), WindowCount>,
}

/// Bounded fixed-window rate limiter per visitor and per app.
struct TelemetryLimiter {
    limits: TelemetryRateLimits,
    state: Mutex<LimiterState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RateRefusal {
    Visitor,
    App,
    Anonymous,
    Capacity,
}

impl RateRefusal {
    fn as_str(self) -> &'static str {
        match self {
            RateRefusal::Visitor => "visitor",
            RateRefusal::App => "app",
            RateRefusal::Anonymous => "anonymous",
            RateRefusal::Capacity => "capacity",
        }
    }
}

/// Whether `c` (if any) can take one more batch of `events` within `batches` and `max_events`.
fn fits(
    c: Option<&mut WindowCount>,
    now: Instant,
    l: &TelemetryRateLimits,
    batches: usize,
    max_events: usize,
    events: usize,
) -> bool {
    match c {
        Some(c) => {
            c.roll(now, l.window);
            c.batches < batches && c.events + events <= max_events
        }
        None => batches >= 1 && events <= max_events,
    }
}

impl TelemetryLimiter {
    fn new(limits: TelemetryRateLimits) -> Self {
        Self {
            limits,
            state: Mutex::default(),
        }
    }

    /// Admits a batch of `events`. `visitor_key` is the key of a signed-in visitor or an agent
    /// (a credential the gateway verified); `None` is an anonymous visitor, who is charged to
    /// the app's shared anonymous bucket and gets no entry of its own (so minted codes never
    /// fill the visitor map: review of G-2, note 4).
    fn admit(
        &self,
        tenant: TenantId,
        app: NodeId,
        visitor_key: Option<[u8; 32]>,
        events: usize,
    ) -> Result<(), (RateRefusal, u64)> {
        let now = Instant::now();
        let l = self.limits;
        let retry = l.window.as_secs().max(1);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let app_key = (tenant, app);

        if !st.apps.contains_key(&app_key) && st.apps.len() >= l.max_apps {
            st.apps.retain(|_, c| !c.expired(now, l.window));
            if st.apps.len() >= l.max_apps {
                return Err((RateRefusal::Capacity, retry));
            }
        }
        match visitor_key {
            Some(v) => {
                let v_key = (tenant, app, v);
                if !st.visitors.contains_key(&v_key) && st.visitors.len() >= l.max_visitors {
                    st.visitors.retain(|_, c| !c.expired(now, l.window));
                    if st.visitors.len() >= l.max_visitors {
                        return Err((RateRefusal::Capacity, retry));
                    }
                }
            }
            None => {
                if !st.anonymous.contains_key(&app_key) && st.anonymous.len() >= l.max_apps {
                    st.anonymous.retain(|_, c| !c.expired(now, l.window));
                    if st.anonymous.len() >= l.max_apps {
                        return Err((RateRefusal::Capacity, retry));
                    }
                }
            }
        }

        // Check every limit before mutating any counter so a refusal never charges another
        // bucket.
        match visitor_key {
            None => {
                if !fits(
                    st.anonymous.get_mut(&app_key),
                    now,
                    &l,
                    l.anonymous_batches_per_window,
                    l.anonymous_events_per_window,
                    events,
                ) {
                    return Err((RateRefusal::Anonymous, retry));
                }
            }
            Some(v) => {
                if !fits(
                    st.visitors.get_mut(&(tenant, app, v)),
                    now,
                    &l,
                    l.visitor_batches_per_window,
                    l.visitor_events_per_window,
                    events,
                ) {
                    return Err((RateRefusal::Visitor, retry));
                }
            }
        }
        if !fits(
            st.apps.get_mut(&app_key),
            now,
            &l,
            l.app_batches_per_window,
            l.app_events_per_window,
            events,
        ) {
            return Err((RateRefusal::App, retry));
        }

        let add = |c: &mut WindowCount| {
            c.batches += 1;
            c.events += events;
        };
        add(st
            .apps
            .entry(app_key)
            .or_insert_with(|| WindowCount::new(now)));
        match visitor_key {
            Some(v) => add(st
                .visitors
                .entry((tenant, app, v))
                .or_insert_with(|| WindowCount::new(now))),
            None => add(st
                .anonymous
                .entry(app_key)
                .or_insert_with(|| WindowCount::new(now))),
        }
        Ok(())
    }
}

/// The gateway's browser script & telemetry state.
pub struct TelemetryState {
    pub sink: Arc<dyn TelemetrySink>,
    pub config: TelemetryConfig,
    limiter: TelemetryLimiter,
    pub stats: Arc<TelemetryStats>,
}

impl TelemetryState {
    pub fn new(sink: Arc<dyn TelemetrySink>, config: TelemetryConfig) -> Self {
        Self {
            sink,
            limiter: TelemetryLimiter::new(config.limits),
            config,
            stats: Arc::default(),
        }
    }

    pub fn disabled() -> Self {
        Self::new(Arc::new(NoTelemetrySink), TelemetryConfig::default())
    }
}

// ---------------------------------------------------------------------------- script serving

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScriptConfig<'a> {
    mode: &'a str,
    widget: bool,
    widget_position: &'a str,
    /// The full mode starts after a yes only.
    ask: bool,
}

/// Wraps [`BUILT_SCRIPT`] with a closure-scoped configuration object (never exposed on
/// `window`, JSON safely escaped for script embedding).
pub fn render_script(mode: &str, widget: bool, widget_position: &str, ask: bool) -> String {
    let cfg = ScriptConfig {
        mode,
        widget,
        widget_position,
        ask,
    };
    let json = serde_json::to_string(&cfg).unwrap_or_else(|_| "{}".to_owned());
    // Escape characters that can break out of script contexts or JS string literals.
    let safe_json = json
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("(function(){{var __RUUM_CFG__={safe_json};\n{BUILT_SCRIPT}}})();\n")
}

/// Whether `site` records in `full` mode (previews always full; live apps only when a person
/// set `telemetry_mode: full`).
pub fn effective_mode(site: &Site) -> &'static str {
    if site.info.environment == AppEnv::Preview || site.info.telemetry_mode == "full" {
        "full"
    } else {
        "privacy"
    }
}

/// Whether the full mode of `site` needs the visitor's yes: always in a live app. A preview is
/// open to signed-in people who may see drafts of the app, and always records in full (design 9.6).
pub fn asks(site: &Site) -> bool {
    site.info.environment != AppEnv::Preview
}

/// Whether reports are on for `site`: the server switch (`reports.widgetEnabled`) and the app's
/// `report_widget.enabled` setting. The browser script shows the widget only then, and only then
/// do the visit's traces and raw-copy locators go to the shared visit map (review of REPORT-5).
pub fn reports_on(gw: &Gateway, site: &Site) -> bool {
    gw.telemetry.config.report_widget_enabled && site.info.report_widget_enabled
}

/// `GET /.ruum/v1/script.js`: serves the browser script with the app's effective mode and
/// widget setting. Sets no cookies.
pub fn serve_script(gw: &Gateway, site: &Site, method: &Method) -> Response {
    if method != Method::GET && method != Method::HEAD {
        let mut r = pages::page(
            StatusCode::METHOD_NOT_ALLOWED,
            "This address takes no such request.",
            site.frame(),
            &gw.config.ui_origin,
        );
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return r;
    }
    let mode = effective_mode(site);
    let widget = reports_on(gw, site);
    let body = render_script(mode, widget, &site.info.report_widget_position, asks(site));
    let len = body.len();
    let mut r = if method == Method::HEAD {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from(body))
    };
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    proxy::security_headers(h, site.frame(), &gw.config.ui_origin);
    r
}

// ---------------------------------------------------------------------------- sanitization

/// What a value longer than its limit becomes: the whole value goes. A cut value could keep the
/// first part of a secret, which the core's exact matcher no longer finds (independent review of
/// G-2, finding 1).
pub const DROPPED_TOO_LONG: &str = "[dropped: too long]";

/// `s` when it has at most `max_chars` characters, else [`DROPPED_TOO_LONG`] (never a prefix).
fn fit_chars(s: String, max_chars: usize) -> String {
    if s.chars().nth(max_chars).is_some() {
        DROPPED_TOO_LONG.to_owned()
    } else {
        s
    }
}

/// Replaces every occurrence of a `needle` (the visitor's own page code and app session,
/// which the gateway knows and the core does not) with `[redacted-cookie]`. Needles shorter than
/// 16 bytes are ignored (no gateway credential is that short).
pub fn redact_exact(raw: &str, needles: &[&str]) -> String {
    let mut out = raw.to_owned();
    for n in needles.iter().filter(|n| n.len() >= 16) {
        if out.contains(n) {
            out = out.replace(n, "[redacted-cookie]");
        }
    }
    out
}

/// The part of `s` before its first `?` or `#`, and that character (`""` when there is none).
/// The scrubbers keep the character, so the core still finds an app secret with a `?` or `#`
/// inside (it holds the cut form as a needle; Kimi re-check of the G-2 review fixes, finding 1).
fn cut_query(s: &str) -> (&str, &str) {
    match s.find(['?', '#']) {
        Some(i) => (&s[..i], &s[i..=i]),
        None => (s, ""),
    }
}

/// Strips any `?query` or `#fragment` from a route path (keeping the `?` or `#`, which the
/// core removes after its secret check) and IP addresses anywhere in it
/// (`/clients/203.0.113.42` becomes `/clients/[redacted-ip]`).
pub fn strip_route(raw: &str) -> String {
    let (path, cut) = cut_query(raw.trim());
    let path = path.trim();
    if path.is_empty() {
        return "/".to_owned();
    }
    fit_chars(redact_ips(&format!("{path}{cut}")), MAX_ROUTE_CHARS)
}

/// Replaces every IPv4 and IPv6 address inside `raw` with `[redacted-ip]`, also inside a longer
/// token (`client=203.0.113.42`, `ip:10.0.0.1:8080`, `/peer/2001:db8::1`, `peer=[::1]:443`).
/// Code paths such as `Self::default` and `Vec::decode` stay readable (backlog T-176). Linear in the
/// input.
///
/// It takes out nothing else than before that rule: the core looks for the app's secrets only
/// after this step, so an address that only the core's wider scanner finds
/// (`ruum_core::telemetry::scrub`: a full address next to one more group) stays for the core, which
/// replaces it after its secret check.
pub fn redact_ips(raw: &str) -> String {
    let addresses = ruum_core::telemetry::scrub::ipv6_addresses(raw);
    // The addresses are in order, at most one in a run.
    let holds_address = |run: &Range<usize>| {
        let i = addresses.partition_point(|a| a.end <= run.start);
        addresses.get(i).is_some_and(|a| a.start < run.end)
    };
    let v6 = redact_runs(raw, in_ipv6_run, |cand, prev, next, run| {
        looks_like_ipv6(cand, prev, next) && holds_address(run)
    });
    redact_ipv4(&v6)
}

fn redact_ipv4(raw: &str) -> String {
    redact_runs(
        raw,
        |c| c.is_ascii_digit() || c == '.',
        |cand, _, _, _| Ipv4Addr::from_str(cand).is_ok(),
    )
}

fn in_ipv6_run(c: char) -> bool {
    c.is_ascii_hexdigit() || c == ':' || c == '.'
}

/// Whether `cand` is written like an IPv6 address; some code paths are too (`f::defa`).
fn looks_like_ipv6(cand: &str, prev: Option<char>, next: Option<char>) -> bool {
    // A name like `std::fmt` holds the run `d::f`, and `Vec::new` the run `ec::`: a run
    // with hex letters that another letter or digit touches counts only when it looks
    // like an address, not a path of short names: two groups or more, one of them at
    // least three hex digits (`x2001:db8::1` is redacted, `std::fmt` is kept;
    // independent review of G-2, finding 4).
    let lettered = cand.bytes().any(|b| b.is_ascii_alphabetic());
    let touched = prev.is_some_and(|c| c.is_ascii_alphanumeric())
        || next.is_some_and(|c| c.is_ascii_alphanumeric());
    let groups = || cand.split([':', '.']).filter(|g| !g.is_empty());
    let address_like = groups().count() >= 2 && groups().any(|g| g.len() >= 3);
    cand.matches(':').count() >= 2
        && cand.bytes().any(|b| b.is_ascii_hexdigit())
        && (!(lettered && touched) || address_like)
        && Ipv6Addr::from_str(cand).is_ok()
}

/// Replaces the IP address in each maximal run of `in_run` characters (ASCII only). The whole
/// run is tried first (`::1` and `2001:db8::` keep their colons), then the run without leading
/// and trailing dots, then without leading and trailing colons and dots (`:10.0.0.1:`). Last,
/// when the first or last group of that run is too long to be part of an address, up to four
/// of its outer characters are kept as they are (`a2001:db8::1`, `1203.0.113.7`; independent
/// review of G-2, finding 4). `is_ip` gets the candidate and the characters just before and
/// after it, and the run's place in `raw`. Each run gets a fixed number of tries, so the scan stays linear.
fn redact_runs(
    raw: &str,
    in_run: impl Fn(char) -> bool,
    is_ip: impl Fn(&str, Option<char>, Option<char>, &Range<usize>) -> bool,
) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !in_run(c) {
            out.push(c);
            continue;
        }
        let mut end = i + c.len_utf8();
        while let Some(&(j, d)) = chars.peek() {
            if !in_run(d) {
                break;
            }
            end = j + d.len_utf8();
            chars.next();
        }
        let run = &raw[i..end];
        // Candidates as (start, end) byte offsets inside `run`.
        let mut cands: Vec<(usize, usize)> = Vec::with_capacity(28);
        let trims: [&[char]; 3] = [&[], &['.'], &[':', '.']];
        for t in trims {
            let lead = run.len() - run.trim_start_matches(t).len();
            let len = run.trim_matches(t).len();
            cands.push((lead, lead + len));
        }
        let (core_start, core_end) = cands[2];
        let core = &run[core_start..core_end];
        let first = core.find([':', '.']).unwrap_or(core.len());
        let last = core.len() - core.rfind([':', '.']).map_or(0, |k| k + 1);
        if first < core.len() {
            for a in (first.saturating_sub(4)..first).filter(|&a| first - a <= 4) {
                for b in (last.saturating_sub(4)..last).filter(|&b| last - b <= 4) {
                    for (sa, sb) in [(a, 0), (0, b), (a, b)] {
                        if sa > 0 || sb > 0 {
                            cands.push((core_start + sa, core_end - sb));
                        }
                    }
                }
            }
        }
        let mut done = false;
        for (start, stop) in cands {
            if start >= stop {
                continue;
            }
            let cand = &run[start..stop];
            let prev = raw[..i + start].chars().next_back();
            let next = raw[i + stop..].chars().next();
            if is_ip(cand, prev, next, &(i..end)) {
                out.push_str(&run[..start]);
                out.push_str("[redacted-ip]");
                out.push_str(&run[stop..]);
                done = true;
                break;
            }
        }
        if !done {
            out.push_str(run);
        }
    }
    out
}

/// Peels a trailing `:line` or `:line:col` suffix from a URL token (for stack frames).
fn split_line_col(token: &str) -> (&str, &str) {
    let bytes = token.as_bytes();
    let mut end = bytes.len();
    let mut parts = 0usize;
    while parts < 2 {
        let mut i = end;
        while i > 0 && bytes[i - 1].is_ascii_digit() {
            i -= 1;
        }
        if i == end || i == 0 || bytes[i - 1] != b':' {
            break;
        }
        end = i - 1;
        parts += 1;
    }
    (&token[..end], &token[end..])
}

/// Strips `?query` and `#fragment` from a URL or path token (keeping the `?` or `#`, see
/// [`cut_query`]), preserving trailing `:line:col`.
fn strip_url_token(token: &str) -> String {
    let (base, suffix) = split_line_col(token);
    let (clean, cut) = cut_query(base);
    format!("{clean}{cut}{suffix}")
}

/// Drops the user info of a URL in `token` and replaces an IP address host with
/// `[redacted-ip]` (`https://user:pw@10.0.0.1:8080/x` becomes `https://[redacted-ip]/x`).
fn redact_url_host(token: &str) -> String {
    let Some(i) = token.find("://") else {
        return token.to_owned();
    };
    let start = i + 3;
    let end = token[start..].find('/').map_or(token.len(), |j| start + j);
    let authority = &token[start..end];
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if is_ipv4_token(host) || is_ipv6_token(host) {
        "[redacted-ip]"
    } else {
        host
    };
    format!("{}{host}{}", &token[..start], &token[end..])
}

/// Whether `token` looks like an IPv4 address (optionally with `:port`).
fn is_ipv4_token(token: &str) -> bool {
    let host = token
        .split_once(':')
        .filter(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .map_or(token, |(h, _)| h);
    Ipv4Addr::from_str(host).is_ok()
}

/// Whether `token` looks like an IPv6 address (optionally `[addr]` or `[addr]:port`).
fn is_ipv6_token(token: &str) -> bool {
    if !token.contains(':') {
        return false;
    }
    let inner = if let Some(rest) = token.strip_prefix('[') {
        rest.split_once(']').map_or(rest, |(addr, _)| addr)
    } else {
        token
    };
    Ipv6Addr::from_str(inner).is_ok()
}

/// Whether an IPv6-like `token` is a code path such as `Abc::face` (backlog T-176).
fn is_code_path(token: &str) -> bool {
    ruum_core::telemetry::scrub::ipv6_addresses(token).is_empty()
}

/// Whether `token` holds a gateway cookie anywhere (`Cookie:__Host-ruum_app=...` too).
fn is_gateway_cookie_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.contains('=')
        && (lower.contains("__host-ruum")
            || lower.contains("__secure-ruum")
            || lower.contains("ruum_app=")
            || lower.contains("ruum_visit=")
            || lower.contains("ruum_session=")
            || lower.contains("ruum_report="))
}

/// Whether `token` has a `?` or `#` with more after it: a query string or a fragment, also of
/// a relative or bare reference (`?token=..`, `foo?token=..`, `#private`; independent review of
/// G-2, finding 2). A trailing `?` (`Why?`) is kept.
fn has_query_or_fragment(token: &str) -> bool {
    token.find(['?', '#']).is_some_and(|i| i + 1 < token.len())
}

/// Replaces the value of every `Cookie:` or `Set-Cookie:` header (and `cookie=` assignment) in
/// `raw` with `[redacted-cookie]`, to the end of its line: whatever the cookie names are
/// (independent review of G-2, finding 3). Linear in the input.
fn redact_cookie_headers(raw: &str) -> String {
    // ASCII lower case keeps every byte position.
    let lower = raw.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0;
    let mut search = 0;
    while let Some(off) = lower[search..].find("cookie") {
        let at = search + off;
        let mut k = at + "cookie".len();
        if k < b.len() && b[k] == b's' {
            k += 1;
        }
        while k < b.len() && matches!(b[k], b'"' | b'\'' | b' ' | b'\t') {
            k += 1;
        }
        if k < b.len() && matches!(b[k], b':' | b'=') {
            let end = lower[k..].find(['\n', '\r']).map_or(b.len(), |e| k + e);
            out.push_str(&raw[pos..=k]);
            out.push_str(" [redacted-cookie]");
            pos = end;
            search = end;
        } else {
            search = at + "cookie".len();
        }
    }
    out.push_str(&raw[pos..]);
    out
}

fn is_token_sep(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ',' | ';')
}

/// Strips query strings, fragments, IP addresses, cookie headers and gateway cookie fragments
/// from free text (messages, templates, stacks, and string fields). A result longer than
/// `max_chars` is dropped as a whole ([`DROPPED_TOO_LONG`]). Linear in the input length.
pub fn strip_text(raw: &str, max_chars: usize) -> String {
    let raw = &redact_cookie_headers(raw);
    let mut out = String::with_capacity(raw.len());
    let mut start: Option<usize> = None;
    let push_token = |tok: &str, out: &mut String| {
        if is_gateway_cookie_token(tok) {
            out.push_str("[redacted-cookie]");
        } else if tok.contains("://") || has_query_or_fragment(tok) {
            // A URL, a path or any reference with a query or fragment anywhere in the token
            // (`https://..`, `/api?..`, `url=https://..`, `api/orders?..`, `?token=..`,
            // `#private`): cut its query string and fragment, its user info and an IP host.
            out.push_str(&redact_url_host(&strip_url_token(tok)));
        } else if is_ipv4_token(tok) || (is_ipv6_token(tok) && !is_code_path(tok)) {
            out.push_str("[redacted-ip]");
        } else {
            out.push_str(tok);
        }
    };
    for (idx, ch) in raw.char_indices() {
        if is_token_sep(ch) {
            if let Some(s) = start.take() {
                push_token(&raw[s..idx], &mut out);
            }
            out.push(ch);
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        push_token(&raw[s..], &mut out);
    }
    fit_chars(redact_ips(&out), max_chars)
}

/// Normalized field key (lowercase ASCII alphanumeric only) for privacy/identity filtering.
fn norm_key(key: &str) -> String {
    key.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Whether an inbound browser event field key is allowed to pass from the gateway to the core.
/// Drops `ruum.*`, identity overrides, IP fields, cookie fields, request/response bodies and
/// form values.
pub fn allowed_field_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.len() > 200
        || lower.starts_with("ruum.")
        || lower.starts_with("ruum_")
    {
        return false;
    }
    let n = norm_key(&lower);
    !matches!(
        n.as_str(),
        "visit"
            | "visitid"
            | "app"
            | "appid"
            | "tenant"
            | "tenantid"
            | "deployment"
            | "deploymentid"
            | "environment"
            | "env"
            | "user"
            | "userid"
            | "sub"
            | "subject"
            | "session"
            | "sessionid"
            | "resource"
            | "resourceattributes"
            | "traceid"
            | "spanid"
            | "traceparent"
            | "tracestate"
            | "ip"
            | "ipaddress"
            | "clientip"
            | "remoteaddr"
            | "remoteip"
            | "sourceip"
            | "xforwardedfor"
            | "xrealip"
            | "forwarded"
            | "cookie"
            | "cookies"
            | "setcookie"
            | "body"
            | "requestbody"
            | "responsebody"
            | "payload"
            | "form"
            | "formdata"
            | "formvalue"
            | "formvalues"
            | "input"
            | "inputvalue"
            | "inputvalues"
    )
}

// ---------------------------------------------------------------------------- inbound parsing

/// Inbound `TelemetryBatch` JSON. Unknown top-level fields (`visit`, `visit_id`, `app`,
/// `tenant`, `resource`, `resourceAttributes`, `user`, `ip`) are intentionally ignored.
#[derive(Deserialize)]
struct InboundBatch {
    events: Vec<InboundEvent>,
    /// The code of the page (see `crate::session`); a batch without one stands alone.
    #[serde(default)]
    page: Option<String>,
    /// The proofs of the page's traces.
    #[serde(default)]
    traces: Vec<String>,
    /// The page says that the visitor agreed to the full recording. The app's own code can say so
    /// too, by design (its own dialog passes the answer): this guards against a script that did not
    /// ask, not against the app.
    #[serde(default)]
    agreed: bool,
}

#[derive(Deserialize)]
struct InboundEvent {
    kind: BrowserEventKind,
    at: String,
    #[serde(default)]
    route: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    fields: BTreeMap<String, BrowserFieldValue>,
    #[serde(default)]
    stack: Option<String>,
    #[serde(default)]
    web_vital: Option<InboundWebVital>,
    #[serde(default)]
    trace_id: Option<String>,
}

#[derive(Deserialize)]
struct InboundWebVital {
    name: WebVitalName,
    value: f64,
}

fn content_type_allowed(headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let media = raw.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case("application/json") || media.eq_ignore_ascii_case("text/plain")
}

/// If `Origin` is present, there is exactly one and it is the app's own origin
/// `https://<host>`: scheme, host and (default) port, the rule of WebSocket upgrades. Another
/// port or `http` on the same host is another origin (independent review of G-2, finding 7).
fn origin_allowed(headers: &HeaderMap, site: &Site) -> bool {
    let mut all = headers.get_all(header::ORIGIN).iter();
    match (all.next(), all.next()) {
        (None, _) => true,
        (Some(v), None) => v
            .to_str()
            .map(|o| o.eq_ignore_ascii_case(&format!("https://{}", site.name)))
            .unwrap_or(false),
        (Some(_), Some(_)) => false,
    }
}

fn normalize_time(raw: &str) -> OffsetDateTime {
    let now = ruum_core::now();
    let Ok(t) = OffsetDateTime::parse(raw.trim(), &time::format_description::well_known::Rfc3339)
    else {
        return now;
    };
    if t > now + MAX_FUTURE_SKEW || t < now - MAX_PAST_SKEW {
        now
    } else {
        t
    }
}

/// Whether the press of the report button may keep traces: it counts as a batch of one event in
/// the limits of telemetry, so presses cannot fill the visit map faster than batches.
pub(crate) fn admits_press(gw: &Gateway, site: &Site, session_secret: Option<&str>) -> bool {
    let (tenant, app) = (site.resolved.tenant_id, site.resolved.app_id);
    let key = session_secret.map(credential_key);
    gw.telemetry.limiter.admit(tenant, app, key, 1).is_ok()
}

/// Keeps for the page `page` the traces of `proofs` that hold for this site and session (at most
/// [`session::TRACES_PER_VISIT`] are looked at).
pub(crate) fn keep_proven<'a>(
    gw: &Gateway,
    site: &Site,
    page: &str,
    session_secret: Option<&str>,
    proofs: impl Iterator<Item = &'a str>,
) {
    let here = session::VisitSite::of(site);
    let now = ruum_core::now().unix_timestamp();
    let key = gw.tokens.trace_proof_key();
    for proof in proofs.take(session::TRACES_PER_VISIT) {
        if let Some((trace, until)) = session::proven_trace(key, here, session_secret, proof, now) {
            let share = reports_on(gw, site);
            let visit = session::page_visit(page, session_secret);
            gw.visits
                .record_until(&visit, session_secret, here, trace, until, share);
        }
    }
}

/// Returns `candidate` only if the page `page` proved it for this site and app session. It does not
/// wait for the claim of the trace in the shared visit map: the trace only labels the page's own
/// record, and a report takes no browser record by a trace (`ruum_core::issues::app_reports`).
fn verified_trace_id(
    gw: &Gateway,
    site: &Site,
    page: &str,
    session_secret: Option<&str>,
    candidate: Option<&str>,
) -> Option<String> {
    let raw = candidate?.trim();
    if !ruum_core::telemetry::is_trace_id(raw) {
        return None;
    }
    let session_hash = session_secret.map(credential_key);
    // Only a trace started on this tenant, app and deployment (Kimi re-check 2 of G-2).
    let here = session::VisitSite::of(site);
    let found = gw
        .visits
        .traces(&session::page_visit(page, session_secret))
        .into_iter()
        .any(|t| t.trace_id == raw && t.site == here && t.session == session_hash);
    found.then(|| raw.to_owned())
}

fn clean_fields(
    raw: BTreeMap<String, BrowserFieldValue>,
    needles: &[&str],
) -> BTreeMap<String, BrowserFieldValue> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        if out.len() >= MAX_FIELDS {
            break;
        }
        if !allowed_field_key(&k) {
            continue;
        }
        let cleaned = match v {
            BrowserFieldValue::Str(s) => {
                // Always strip query strings, fragments, IPs and gateway cookies from strings.
                BrowserFieldValue::Str(strip_text(&redact_exact(&s, needles), MAX_MESSAGE_CHARS))
            }
            BrowserFieldValue::Float(f) if !f.is_finite() => continue,
            other => other,
        };
        out.insert(k, cleaned);
    }
    out
}

/// Keep only a coarse family. The original user agent and its version stay at the gateway.
fn browser_family(headers: &HeaderMap) -> Option<&'static str> {
    let ua = headers.get(header::USER_AGENT)?.to_str().ok()?;
    [
        ("Edg/", "Edge"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("CriOS/", "Chrome"),
        ("Safari/", "Safari"),
    ]
    .into_iter()
    .find(|(marker, _)| ua.contains(*marker))
    .map(|(_, family)| family)
}

/// `POST /.ruum/v1/telemetry`: authenticates the visitor, enforces size and rate limits,
/// cleans every event, adds the gateway-verified identity, and sends the batch to the core.
pub async fn ingest(gw: &Gateway, site: &Site, req: Request) -> Response {
    if req.method() != Method::POST {
        let mut r = pages::page(
            StatusCode::METHOD_NOT_ALLOWED,
            "This address takes no such request.",
            site.frame(),
            &gw.config.ui_origin,
        );
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return r;
    }
    if !origin_allowed(req.headers(), site) {
        return pages::forbidden(site.look());
    }
    // 1. Access check before reading the body (`access: platform` refuses without a session: 401).
    let visitor = match check::check(gw, site, req.headers()).await {
        // Partner API keys and app-to-app binding tokens call external APIs, never browser
        // telemetry (cards B-3a, B-3b).
        check::Outcome::Pass {
            visitor: Visitor::Partner { .. } | Visitor::App { .. },
            ..
        } => return pages::forbidden(site.look()),
        check::Outcome::Pass { visitor, .. } => visitor,
        check::Outcome::RateLimited { retry_after } => {
            return pages::rate_limited(site.look(), retry_after);
        }
        check::Outcome::TooManyUnknown { retry_after } => {
            return pages::too_many_unknown(site.look(), retry_after);
        }
        check::Outcome::SignIn | check::Outcome::Unauthorized => {
            return pages::unauthorized(site.look());
        }
        check::Outcome::Forbidden => return pages::forbidden(site.look()),
        check::Outcome::Unavailable => return pages::unavailable(site.look()),
        check::Outcome::BadRequest => return pages::bad_request(site.look()),
    };
    if !content_type_allowed(req.headers()) {
        return pages::page(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Unsupported content type.",
            site.frame(),
            &gw.config.ui_origin,
        );
    }
    // 2. Hard 64 KiB body cap (check declared length before reading, then bound the stream).
    if let Some(len) = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        && len > MAX_BATCH_BYTES
    {
        return pages::too_large(site.look());
    }

    // 3. The pairwise user comes strictly from the app session, never the body.
    let family = browser_family(req.headers());
    // An anonymous visitor has no key of its own: a page code proves nothing (see
    // `TelemetryRateLimits::anonymous_batches_per_window`).
    let (user, session_secret, visitor_key) = match &visitor {
        Visitor::User { info, session } => (
            Some(info.sub.clone()),
            Some(session.as_str()),
            Some(credential_key(session)),
        ),
        Visitor::Anonymous { .. } => (None, None, None),
        Visitor::Agent { sub, .. } => (Some(sub.clone()), None, Some(credential_key(sub))),
        Visitor::Partner { .. } | Visitor::App { .. } => return pages::forbidden(site.look()),
    };

    let (_, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BATCH_BYTES).await else {
        return pages::too_large(site.look());
    };
    let Ok(inbound) = serde_json::from_slice::<InboundBatch>(&bytes) else {
        return pages::bad_request(site.look());
    };
    if inbound.events.len() > MAX_EVENTS {
        return pages::bad_request(site.look());
    }

    // The page's own code: it links the records of one page and says nothing of the visitor.
    let page = inbound
        .page
        .filter(|p| session::is_page_code(p))
        .unwrap_or_else(session::random_value);
    let page_visit = session::page_visit(&page, session_secret);
    let visit = session::visit_id(&page_visit);
    let user = user.unwrap_or_else(|| session::anonymous_subject(&page_visit));

    // 4. Rate limit per visitor and per app (`429`; dropped events are counted).
    let event_count = inbound.events.len();
    if let Err((who, retry_after)) = gw.telemetry.limiter.admit(
        site.resolved.tenant_id,
        site.resolved.app_id,
        visitor_key,
        event_count.max(1),
    ) {
        gw.telemetry
            .stats
            .dropped_rate_limit_batches
            .fetch_add(1, Ordering::Relaxed);
        gw.telemetry
            .stats
            .dropped_rate_limit_events
            .fetch_add(event_count as u64, Ordering::Relaxed);
        tracing::warn!(
            target: "ruum::gateway",
            tenant = %site.resolved.tenant_id,
            app = %site.resolved.app_id,
            reason = who.as_str(),
            dropped_events = event_count,
            "browser telemetry batch rate limited"
        );
        let mut r = pages::page(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many telemetry batches.",
            site.frame(),
            &gw.config.ui_origin,
        );
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
        return r;
    }

    let proofs = inbound.traces.iter().map(String::as_str);
    keep_proven(gw, site, &page, session_secret, proofs);

    // 5. Clean every event according to effective mode (previews always full). A live app records
    // in full only what a visitor agreed to, whatever script the page runs.
    let privacy_mode = effective_mode(site) == "privacy" || (asks(site) && !inbound.agreed);
    // The page's code and the visitor's app session never reach the core, under any name
    // (independent review of G-2, finding 3).
    let needles: Vec<&str> = std::iter::once(page.as_str())
        .chain(session_secret)
        .collect();
    let mut cleaned = Vec::with_capacity(event_count);
    for ev in inbound.events {
        if privacy_mode
            && matches!(
                ev.kind,
                BrowserEventKind::Breadcrumb | BrowserEventKind::FailedRequest
            )
        {
            gw.telemetry
                .stats
                .dropped_privacy_events
                .fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let web_vital = if ev.kind == BrowserEventKind::WebVital {
            match ev.web_vital {
                Some(wv) if wv.value.is_finite() && (0.0..=MAX_WEB_VITAL).contains(&wv.value) => {
                    Some(WebVitalWire {
                        name: wv.name,
                        value: wv.value,
                    })
                }
                _ => {
                    gw.telemetry
                        .stats
                        .dropped_invalid_events
                        .fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }
        } else {
            None
        };
        let text = |raw: &str, max: usize| strip_text(&redact_exact(raw, &needles), max);
        let route = ev
            .route
            .as_deref()
            .map(|r| strip_route(&redact_exact(r, &needles)));
        let message = ev.message.as_deref().map(|m| text(m, MAX_MESSAGE_CHARS));
        let template = ev.template.as_deref().map(|t| text(t, MAX_TEMPLATE_CHARS));
        let stack = ev.stack.as_deref().map(|s| text(s, MAX_STACK_CHARS));
        let mut fields = clean_fields(ev.fields, &needles);
        // The family travels in the request envelope; a page's own value never does.
        fields.remove("browser.name");
        let trace_id = verified_trace_id(gw, site, &page, session_secret, ev.trace_id.as_deref());
        cleaned.push(BrowserEventWire {
            kind: ev.kind,
            at: normalize_time(&ev.at),
            route,
            message,
            template,
            fields,
            stack,
            web_vital,
            trace_id,
        });
    }

    // A signed-in visitor's batch names the visit, so the core keeps the raw copy of its
    // `personal` values (card G-4, backlog T-168); the locators come back for the visit map.
    let raw_visit =
        matches!(visitor, Visitor::User { .. }).then(|| session::visit_uuid(&page_visit));
    if !cleaned.is_empty() {
        let count = cleaned.len() as u64;
        let out = BrowserTelemetryRequest {
            visit_id: raw_visit,
            app_host: Some(site.name.clone()),
            browser: family.map(str::to_owned),
            tenant_id: site.resolved.tenant_id,
            app_id: site.resolved.app_id,
            deployment_id: site.resolved.deployment_id,
            environment: site.info.environment,
            visit,
            user,
            events: cleaned,
        };
        if serde_json::to_vec(&out).map_or(true, |b| b.len() > MAX_FORWARD_BYTES) {
            return pages::too_large(site.look());
        }
        match gw.telemetry.sink.send(&out).await {
            Ok(answer) => gw.visits.record_raw(
                &page_visit,
                session_secret,
                session::VisitSite::of(site),
                answer.records,
                reports_on(gw, site),
            ),
            Err(e) => {
                tracing::warn!(
                    target: "ruum::gateway",
                    tenant = %site.resolved.tenant_id,
                    app = %site.resolved.app_id,
                    error = %e,
                    "browser telemetry forward failed"
                );
                return pages::unavailable(site.look());
            }
        }
        gw.telemetry
            .stats
            .accepted_batches
            .fetch_add(1, Ordering::Relaxed);
        gw.telemetry
            .stats
            .accepted_events
            .fetch_add(count, Ordering::Relaxed);
    }

    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::ACCEPTED;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_script_matches_the_source_build() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("browser");
        let src = std::fs::read_to_string(dir.join("src/script.js"))
            .expect("read browser/src/script.js")
            .replace("\r\n", "\n");
        let expected = format!(
            "// Built from crates/ruum-gateway/browser/src/script.js by build.mjs. Do not edit by hand.\n{src}"
        );
        assert_eq!(
            BUILT_SCRIPT, expected,
            "browser/dist/script.js is out of date; run node crates/ruum-gateway/browser/build.mjs"
        );
        let rendered = render_script("privacy", false, "bottom_right", true);
        assert!(
            rendered.contains(BUILT_SCRIPT),
            "served script must embed the exact built script"
        );
        assert!(rendered.contains("\"mode\":\"privacy\""));
        assert!(rendered.contains("\"widget\":false"));
        assert!(!rendered.contains("window.__RUUM_CFG__"));
    }

    #[test]
    fn routes_and_text_strip_queries_fragments_ips_and_cookies() {
        assert_eq!(
            strip_route("/plants/7?token=secret&email=a@b.test#section"),
            "/plants/7?"
        );
        assert_eq!(strip_route("?only=query"), "/");
        assert_eq!(
            strip_text(
                "at boom (https://garden.acme.ruumapps.localhost/app.js?token=abc#frag:14:9)",
                MAX_STACK_CHARS
            ),
            "at boom (https://garden.acme.ruumapps.localhost/app.js?:14:9)"
        );
        assert_eq!(
            strip_text(
                "GET /api/orders?secret=123#top from 203.0.113.7",
                MAX_MESSAGE_CHARS
            ),
            "GET /api/orders? from [redacted-ip]"
        );
        assert_eq!(
            strip_text("peer [2001:db8::1]:443 or 2001:db8::2", MAX_MESSAGE_CHARS),
            "peer [redacted-ip] or [redacted-ip]"
        );
        assert_eq!(
            strip_text(
                "fetch https://u:pw@10.1.2.3:8080/api?k=1 and url=https://a.test/b?c=d and \
                 api/orders?id=7 issue #12",
                MAX_MESSAGE_CHARS
            ),
            // A bare `#12` is cut like any fragment (independent review of G-2, finding 2).
            "fetch https://[redacted-ip]/api? and url=https://a.test/b? and api/orders? issue #"
        );
        assert_eq!(
            strip_text(
                "client=203.0.113.42 ip:10.0.0.1:8080 v6=2001:db8::7 at 12:30:45 v1.2",
                MAX_MESSAGE_CHARS
            ),
            "client=[redacted-ip] ip:[redacted-ip]:8080 v6=[redacted-ip] at 12:30:45 v1.2"
        );
        assert_eq!(
            strip_text("Cookie:__Host-ruum_app=aaaa; other=1", MAX_MESSAGE_CHARS),
            "Cookie: [redacted-cookie]"
        );
        assert_eq!(
            strip_text(
                "client=::1 peer=[::1]:443 net 2001:db8:: at std::fmt and Foo::bar ip::1",
                MAX_MESSAGE_CHARS
            ),
            "client=[redacted-ip] peer=[[redacted-ip]]:443 net [redacted-ip] at std::fmt and \
             Foo::bar ip[redacted-ip]"
        );
        assert_eq!(
            strip_route("/clients/203.0.113.42/peer/2001:db8::1?x=1"),
            "/clients/[redacted-ip]/peer/[redacted-ip]?"
        );
        assert_eq!(
            strip_text("saw __Host-ruum_app=secretvalue here", MAX_MESSAGE_CHARS),
            "saw [redacted-cookie] here"
        );
    }

    /// The rule for IP addresses before backlog T-176, as the reference of the next two tests.
    fn redact_ips_before(raw: &str) -> String {
        let v6 = redact_runs(raw, in_ipv6_run, |cand, prev, next, _| {
            looks_like_ipv6(cand, prev, next)
        });
        redact_ipv4(&v6)
    }

    /// Card TELE-KEEP: the core looks for secrets after the gateway's cleaning. So the gateway
    /// leaves an address that only the core's wider scanner finds; a secret around it is still
    /// whole when the core looks, and the core takes the address out after that.
    #[test]
    fn an_address_that_only_the_core_finds_never_splits_a_secret() {
        use ruum_core::telemetry::{scrub, secrets::SecretMatcher};
        for address in [
            // A full address with a port, after a word, and both.
            "2001:7d0:8a2b:1500:a1b2:c3d4:e5f6:1234:51234",
            "remote:2001:7d0:8a2b:1500:a1b2:c3d4:e5f6:1234",
            "node:2001:7d0:8a2b:1500:a1b2:c3d4:e5f6:1234:443",
            "2001:db8::1:2:3:4:5:51234",
            // One colon too many.
            "remote:::1",
            "2001:db8:::443",
            // Short groups that letters touch.
            "xa:2::3y",
        ] {
            assert_eq!(redact_ips_before(address), address);
            for secret in [
                format!("hook/{address}/Kq7Zp4Wd"),
                format!("https://hooks.example/{address}/Kq7Zp4Wd"),
            ] {
                let sent = strip_text(&format!("GET {secret} failed"), MAX_MESSAGE_CHARS);
                let matcher = SecretMatcher::new([secret.as_str()]);
                let stored = matcher.redact(&sent).expect(&sent);
                assert!(!stored.contains("Kq7Zp4Wd"), "{stored}");
                let route = strip_route(&format!("/{secret}"));
                assert!(matcher.contains(&route), "{route}");
            }
            let sent = strip_text(&format!("peer {address} closed"), MAX_MESSAGE_CHARS);
            assert!(
                scrub::find(&sent)
                    .iter()
                    .any(|m| m.pattern == scrub::Pattern::Ip),
                "{sent}"
            );
        }
        // Every private, link-local, site-local and multicast address without a digit goes as
        // before, in any mix of cases. Only `Feed::` is a name.
        let letters = ["a", "b", "c", "d", "e", "f"];
        for second in ["c", "d", "e", "f"] {
            for (third, fourth) in letters.iter().flat_map(|a| letters.map(|b| (*a, b))) {
                let first = format!("f{second}{third}{fourth}");
                for address in [
                    format!("{first}::caFe"),
                    format!("{}::cafe", first.to_uppercase()),
                    format!("F{}::cafe", &first[1..]),
                    format!("f{}::", first[1..].to_uppercase()),
                ] {
                    let kept = redact_ips(&address) == address;
                    assert_eq!(kept, first == "feed", "{address}");
                    assert_eq!(redact_ips_before(&address), "[redacted-ip]");
                }
            }
        }
        for address in ["fdab::caFe", "feab::caFe", "xFebf::cafey", "FE80::abcd"] {
            assert_eq!(redact_ips(address), redact_ips_before(address));
            let sent = strip_text(&format!("peer {address} up"), MAX_MESSAGE_CHARS);
            assert!(sent.contains("[redacted-ip]"), "{sent}");
        }
        // A code path that the gateway cut before is whole now, so a secret around it is found.
        let secret = "Self::default-Kq7Zp4Wd";
        let sent = strip_text(&format!("bad key {secret}"), MAX_MESSAGE_CHARS);
        assert!(SecretMatcher::new([secret]).contains(&sent), "{sent}");
    }

    /// Whatever the text, a run of address characters is cleaned as before T-176 or, when it is a
    /// code path, not at all: never in a new way.
    #[test]
    fn the_gateway_cuts_no_address_in_a_new_way() {
        let parts = [
            ":", ":", "::", ".", "x", "y", "Self", "f", "fd", "fdAb", "2001", "db8", "1", "10",
            "255", "abcd", "caFe", "51234",
        ];
        // A fixed pseudo-random walk (xorshift).
        let mut n = 0x2545_f491_4f6c_dd1du64;
        let mut kept = 0;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..(n % 12 + 2) {
                n ^= n << 13;
                n ^= n >> 7;
                n ^= n << 17;
                text.push_str(parts[(n >> 20) as usize % parts.len()]);
            }
            // One run at a time: the characters around it stay.
            let mut from = 0;
            while let Some(a) = text[from..].find(in_ipv6_run).map(|k| from + k) {
                let b = text[a..]
                    .find(|c| !in_ipv6_run(c))
                    .map_or(text.len(), |k| a + k);
                let around = |s: usize, e: usize| {
                    let s = s.saturating_sub(1);
                    &text[s..(e + 1).min(text.len())]
                };
                let run = around(a, b);
                let now = redact_ips(run);
                if now != redact_ips_before(run) {
                    assert_eq!(now, redact_ipv4(run), "{run}");
                    kept += 1;
                }
                from = b;
            }
        }
        assert!(kept > 0, "no code path was made");
    }

    /// Independent review of G-2, findings 1 to 4.
    #[test]
    fn text_drops_long_values_bare_queries_any_cookie_header_and_touched_ipv6() {
        // 1. Too long: the whole value goes, never a prefix.
        let long = "s".repeat(MAX_MESSAGE_CHARS + 1);
        assert_eq!(strip_text(&long, MAX_MESSAGE_CHARS), DROPPED_TOO_LONG);
        let fits = "s".repeat(MAX_MESSAGE_CHARS);
        assert_eq!(strip_text(&fits, MAX_MESSAGE_CHARS), fits);
        assert_eq!(
            strip_route(&format!("/{}", "p".repeat(MAX_ROUTE_CHARS))),
            DROPPED_TOO_LONG
        );
        // Cleaning that grows a value past its limit drops it too.
        let grows = "::1 ".repeat(MAX_MESSAGE_CHARS / 4);
        assert_eq!(strip_text(&grows, MAX_MESSAGE_CHARS), DROPPED_TOO_LONG);
        // 2. Relative, query-only and fragment-only references.
        assert_eq!(
            strip_text(
                "bad ?token=abc123 and foo?token=abc123 at #private-fragment. Why?",
                MAX_MESSAGE_CHARS
            ),
            "bad ? and foo? at # Why?"
        );
        // 3. Any cookie header, whatever the cookie name; to the end of its line only.
        assert_eq!(
            strip_text(
                "Cookie: session=supersecret\nSet-Cookie: sid=abc; Path=/\n\"cookie\": \"a=b\"\nok",
                MAX_MESSAGE_CHARS
            ),
            "Cookie: [redacted-cookie]\nSet-Cookie: [redacted-cookie]\n\"cookie\": [redacted-cookie]\nok"
        );
        assert_eq!(
            strip_text("document.cookie = token=1", MAX_MESSAGE_CHARS),
            "document.cookie = [redacted-cookie]"
        );
        assert_eq!(
            strip_text("cookies are off", MAX_MESSAGE_CHARS),
            "cookies are off"
        );
        // The visitor's own raw cookie values, under any name or none.
        let visit = "Zm9vYmFyYmF6cXV4cXV1eGNvcmdlZ3JhdWx0Z2FycGx5";
        assert_eq!(
            redact_exact(&format!("v={visit}/{visit}"), &[visit, "short"]),
            "v=[redacted-cookie]/[redacted-cookie]"
        );
        assert_eq!(redact_exact("short text", &["short"]), "short text");
        // 4. An IPv6 address that a letter or digit touches; code paths stay (backlog T-176).
        assert_eq!(
            strip_text(
                "x2001:db8::1 and id7fe80::1:2 near std::fmt, Vec::new, Self::deref, \
                 Self::default, Vec::decode, Abc::face",
                MAX_MESSAGE_CHARS
            ),
            "x[redacted-ip] and id7[redacted-ip] near std::fmt, Vec::new, Self::deref, \
             Self::default, Vec::decode, Abc::face"
        );
        assert_eq!(
            strip_route("/clients/x2001:db8::1"),
            "/clients/x[redacted-ip]"
        );
    }

    #[test]
    fn disallowed_field_keys_are_dropped() {
        for bad in [
            "ruum.tenant",
            "RUUM.visit",
            "ruum_user",
            "visit",
            "visit_id",
            "app_id",
            "tenant_id",
            "ip",
            "client_ip",
            "x_forwarded_for",
            "cookie",
            "request_body",
            "response_body",
            "form_data",
            "input_value",
            "resource",
            "resourceAttributes",
            "trace_id",
            "traceId",
            "span_id",
            "traceparent",
        ] {
            assert!(!allowed_field_key(bad), "{bad} must be dropped");
        }
        for ok in ["method", "status", "duration_ms", "component", "order_id"] {
            assert!(allowed_field_key(ok), "{ok} should be allowed");
        }
    }

    #[test]
    fn rate_limiter_enforces_visitor_and_app_limits() {
        let limiter = TelemetryLimiter::new(TelemetryRateLimits {
            visitor_batches_per_window: 2,
            visitor_events_per_window: 5,
            app_batches_per_window: 3,
            app_events_per_window: 10,
            anonymous_batches_per_window: 100,
            anonymous_events_per_window: 1_000,
            max_visitors: 100,
            max_apps: 100,
            window: Duration::from_secs(60),
        });
        let t = TenantId::new();
        let a = NodeId::new();
        let v1 = credential_key("visitor-1");
        let v2 = credential_key("visitor-2");
        assert!(limiter.admit(t, a, Some(v1), 2).is_ok());
        assert!(limiter.admit(t, a, Some(v1), 2).is_ok());
        // Third batch for v1 exceeds visitor_batches_per_window (2).
        assert_eq!(
            limiter.admit(t, a, Some(v1), 1).unwrap_err().0,
            RateRefusal::Visitor
        );
        // v2 still passes (app has 2 batches so far, cap 3).
        assert!(limiter.admit(t, a, Some(v2), 1).is_ok());
        // Fourth batch for app exceeds app_batches_per_window (3).
        assert_eq!(
            limiter.admit(t, a, Some(v2), 1).unwrap_err().0,
            RateRefusal::App
        );
    }

    #[test]
    fn anonymous_visitors_share_one_app_bucket_and_hold_no_visitor_entries() {
        let limiter = TelemetryLimiter::new(TelemetryRateLimits {
            anonymous_batches_per_window: 2,
            ..TelemetryRateLimits::default()
        });
        let t = TenantId::new();
        let a = NodeId::new();
        // Whatever cookie an anonymous visitor sends, it is charged to one shared bucket.
        for _ in 0..2 {
            assert!(limiter.admit(t, a, None, 50).is_ok());
        }
        assert_eq!(
            limiter.admit(t, a, None, 50).unwrap_err().0,
            RateRefusal::Anonymous
        );
        // No visitor entry was made for them (minted cookies cannot fill the visitor map).
        assert!(limiter.state.lock().unwrap().visitors.is_empty());
        // Signed-in visitors still pass.
        assert!(limiter.admit(t, a, Some(credential_key("kept")), 1).is_ok());
    }
}
