//! Frontend telemetry and the browser script (`/.ruum/v1/script.js`, `/.ruum/v1/telemetry`,
//! card G-2; `contracts/apps/gateway.openapi.yaml`; `docs/DESIGN.md` 9.6 and 9.7; decision
//! 0006-1, 0006-13, 0006-15, 0006-17, 0006-19).
//!
//! - `GET /.ruum/v1/script.js`: serves the built browser script (`browser/dist/script.js`)
//!   wrapped in a closure with the app's effective mode (`privacy` or `full`; previews always
//!   `full`) and the report widget configuration (shown only when both the server switch
//!   `reports.widget_enabled` and the app's `report_widget.enabled` allow it). Sets no cookies.
//! - `POST /.ruum/v1/telemetry`: accepts `application/json` and `text/plain` batches (for
//!   `navigator.sendBeacon`) up to 64 KiB and 50 events. An `access: platform` app refuses a
//!   batch without an app session (`401`). Rate limited per visitor and per app (`429`; dropped
//!   events are counted). Strips query strings, fragments, IP addresses, cookies, bodies, form
//!   values and any body identity fields (`visit`, `app`, `tenant`, `resource`, `ruum.*`),
//!   enforces privacy mode server-side, verifies any `trace_id` against the gateway's
//!   visit-to-trace map, adds the gateway-verified identity (`tenant`, `app`, `deployment`,
//!   `environment`, pairwise `user` and hashed `visit`), and forwards the cleaned batch to the
//!   core over the internal API with the gateway's credential. The gateway holds no tenant keys
//!   and never classifies fields.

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
    /// Batches and events per app and window of anonymous visitors whose visit the gateway
    /// cannot prove it issued (no cookie, or a cookie its visit map does not know). A client
    /// can mint a new well-formed visit cookie for every batch and so a new visitor bucket;
    /// this shared bucket keeps such clients to a part of the app's bucket, so signed-in
    /// visitors and known visits still get through (Kimi review of G-2, finding 4 and re-check
    /// finding 2).
    pub unverified_batches_per_window: usize,
    pub unverified_events_per_window: usize,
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
            unverified_batches_per_window: 300,
            unverified_events_per_window: 3_000,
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
    unverified: HashMap<(TenantId, NodeId), WindowCount>,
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
    Unverified,
    Capacity,
}

impl RateRefusal {
    fn as_str(self) -> &'static str {
        match self {
            RateRefusal::Visitor => "visitor",
            RateRefusal::App => "app",
            RateRefusal::Unverified => "unverified_visit",
            RateRefusal::Capacity => "capacity",
        }
    }
}

impl TelemetryLimiter {
    fn new(limits: TelemetryRateLimits) -> Self {
        Self {
            limits,
            state: Mutex::default(),
        }
    }

    fn admit(
        &self,
        tenant: TenantId,
        app: NodeId,
        visitor_key: [u8; 32],
        events: usize,
        unverified: bool,
    ) -> Result<(), (RateRefusal, u64)> {
        let now = Instant::now();
        let l = self.limits;
        let retry = l.window.as_secs().max(1);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let app_key = (tenant, app);
        let v_key = (tenant, app, visitor_key);

        if !st.apps.contains_key(&app_key) && st.apps.len() >= l.max_apps {
            st.apps.retain(|_, c| !c.expired(now, l.window));
            if st.apps.len() >= l.max_apps {
                return Err((RateRefusal::Capacity, retry));
            }
        }
        if !st.visitors.contains_key(&v_key) && st.visitors.len() >= l.max_visitors {
            st.visitors.retain(|_, c| !c.expired(now, l.window));
            if st.visitors.len() >= l.max_visitors {
                return Err((RateRefusal::Capacity, retry));
            }
        }

        if unverified && !st.unverified.contains_key(&app_key) && st.unverified.len() >= l.max_apps
        {
            st.unverified.retain(|_, c| !c.expired(now, l.window));
            if st.unverified.len() >= l.max_apps {
                return Err((RateRefusal::Capacity, retry));
            }
        }

        // Check every limit before mutating any counter so a refusal never charges another
        // bucket.
        if unverified {
            if let Some(c) = st.unverified.get_mut(&app_key) {
                c.roll(now, l.window);
                if c.batches + 1 > l.unverified_batches_per_window
                    || c.events + events > l.unverified_events_per_window
                {
                    return Err((RateRefusal::Unverified, retry));
                }
            } else if 1 > l.unverified_batches_per_window || events > l.unverified_events_per_window
            {
                return Err((RateRefusal::Unverified, retry));
            }
        }
        if let Some(a) = st.apps.get_mut(&app_key) {
            a.roll(now, l.window);
            if a.batches + 1 > l.app_batches_per_window
                || a.events + events > l.app_events_per_window
            {
                return Err((RateRefusal::App, retry));
            }
        } else if 1 > l.app_batches_per_window || events > l.app_events_per_window {
            return Err((RateRefusal::App, retry));
        }

        if let Some(v) = st.visitors.get_mut(&v_key) {
            v.roll(now, l.window);
            if v.batches + 1 > l.visitor_batches_per_window
                || v.events + events > l.visitor_events_per_window
            {
                return Err((RateRefusal::Visitor, retry));
            }
        } else if 1 > l.visitor_batches_per_window || events > l.visitor_events_per_window {
            return Err((RateRefusal::Visitor, retry));
        }

        let a = st
            .apps
            .entry(app_key)
            .or_insert_with(|| WindowCount::new(now));
        a.batches += 1;
        a.events += events;
        let v = st
            .visitors
            .entry(v_key)
            .or_insert_with(|| WindowCount::new(now));
        v.batches += 1;
        v.events += events;
        if unverified {
            let c = st
                .unverified
                .entry(app_key)
                .or_insert_with(|| WindowCount::new(now));
            c.batches += 1;
            c.events += events;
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
    report_url: String,
}

/// Wraps [`BUILT_SCRIPT`] with a closure-scoped configuration object (never exposed on
/// `window`, JSON safely escaped for script embedding).
pub fn render_script(
    mode: &str,
    widget: bool,
    widget_position: &str,
    platform_url: &str,
) -> String {
    let report_url = format!("{}/report", platform_url.trim_end_matches('/'));
    let cfg = ScriptConfig {
        mode,
        widget,
        widget_position,
        report_url,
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
    let widget = gw.telemetry.config.report_widget_enabled && site.info.report_widget_enabled;
    let body = render_script(
        mode,
        widget,
        &site.info.report_widget_position,
        &gw.config.platform_url,
    );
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

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_owned(),
        None => s.to_owned(),
    }
}

/// Strips any `?query` or `#fragment` from a route path and IP addresses anywhere in it
/// (`/clients/203.0.113.42` becomes `/clients/[redacted-ip]`).
pub fn strip_route(raw: &str) -> String {
    let clean = raw.split(['?', '#']).next().unwrap_or_default().trim();
    let clean = if clean.is_empty() { "/" } else { clean };
    truncate_chars(&redact_ips(clean), MAX_ROUTE_CHARS)
}

/// Replaces every IPv4 and IPv6 address inside `raw` with `[redacted-ip]`, also inside a longer
/// token (`client=203.0.113.42`, `ip:10.0.0.1:8080`, `/peer/2001:db8::1`, `peer=[::1]:443`).
/// Linear in the input.
pub fn redact_ips(raw: &str) -> String {
    let v6 = redact_runs(
        raw,
        |c| c.is_ascii_hexdigit() || c == ':' || c == '.',
        |cand, prev, next| {
            // A name like `std::fmt` holds the run `d::f`: a run with hex letters counts only
            // when no other letter or digit touches it.
            let lettered = cand.bytes().any(|b| b.is_ascii_alphabetic());
            let touched = prev.is_some_and(|c| c.is_ascii_alphanumeric())
                || next.is_some_and(|c| c.is_ascii_alphanumeric());
            cand.matches(':').count() >= 2
                && cand.bytes().any(|b| b.is_ascii_hexdigit())
                && !(lettered && touched)
                && Ipv6Addr::from_str(cand).is_ok()
        },
    );
    redact_runs(
        &v6,
        |c| c.is_ascii_digit() || c == '.',
        |cand, _, _| Ipv4Addr::from_str(cand).is_ok(),
    )
}

/// Replaces the IP address in each maximal run of `in_run` characters. The whole run is tried
/// first (`::1` and `2001:db8::` keep their colons), then the run without leading and trailing
/// dots, then without leading and trailing colons and dots (`:10.0.0.1:`). `is_ip` gets the
/// candidate and the characters just before and after it.
fn redact_runs(
    raw: &str,
    in_run: impl Fn(char) -> bool,
    is_ip: impl Fn(&str, Option<char>, Option<char>) -> bool,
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
        let trims: [&[char]; 3] = [&[], &['.'], &[':', '.']];
        let mut done = false;
        for t in trims {
            let lead = run.len() - run.trim_start_matches(t).len();
            let cand = run.trim_matches(t);
            if cand.is_empty() {
                continue;
            }
            let prev = raw[..i + lead].chars().next_back();
            let next = raw[i + lead + cand.len()..].chars().next();
            if is_ip(cand, prev, next) {
                out.push_str(&run[..lead]);
                out.push_str("[redacted-ip]");
                out.push_str(&run[lead + cand.len()..]);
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

/// Strips `?query` and `#fragment` from a URL or path token, preserving trailing `:line:col`.
fn strip_url_token(token: &str) -> String {
    let (base, suffix) = split_line_col(token);
    let clean = base.split(['?', '#']).next().unwrap_or_default();
    format!("{clean}{suffix}")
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

fn is_token_sep(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ',' | ';')
}

/// Strips query strings, fragments, IP addresses and gateway cookie fragments from free text
/// (messages, templates, stacks, and string fields). Linear in the input length.
pub fn strip_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut start: Option<usize> = None;
    let push_token = |tok: &str, out: &mut String| {
        if is_gateway_cookie_token(tok) {
            out.push_str("[redacted-cookie]");
        } else if tok.contains("://")
            || (tok.contains('/') && (tok.contains('?') || tok.contains('#')))
        {
            // A URL or a path anywhere in the token (`https://..`, `/api?..`, `url=https://..`,
            // `api/orders?..`): cut its query string and fragment, its user info and an IP host.
            out.push_str(&redact_url_host(&strip_url_token(tok)));
        } else if is_ipv4_token(tok) || is_ipv6_token(tok) {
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
    truncate_chars(&redact_ips(&out), max_chars)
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

/// If `Origin` is present, it must be an `http(s)` origin whose host matches `site.name`.
fn origin_allowed(headers: &HeaderMap, site: &Site) -> bool {
    let Some(raw) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(s) = raw.to_str() else {
        return false;
    };
    let Ok(u) = url::Url::parse(s.trim()) else {
        return false;
    };
    if !matches!(u.scheme(), "https" | "http") {
        return false;
    }
    u.host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case(&site.name))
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

/// Returns `candidate` only if it is a valid 32-hex trace ID recorded in `gw.visits` for this
/// `visit_cookie` (and `session_secret`, if signed in).
fn verified_trace_id(
    gw: &Gateway,
    site: &Site,
    visit_cookie: &str,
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
    let found = gw.visits.traces(visit_cookie).into_iter().any(|t| {
        t.trace_id == raw && t.site == here && (session_hash.is_none() || t.session == session_hash)
    });
    found.then(|| raw.to_owned())
}

fn clean_fields(raw: BTreeMap<String, BrowserFieldValue>) -> BTreeMap<String, BrowserFieldValue> {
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
                BrowserFieldValue::Str(strip_text(&s, MAX_MESSAGE_CHARS))
            }
            BrowserFieldValue::Float(f) if !f.is_finite() => continue,
            other => other,
        };
        out.insert(k, cleaned);
    }
    out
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
        check::Outcome::Pass { visitor, .. } => visitor,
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

    // 3. Visit and pairwise user come strictly from gateway cookies/session, never the body.
    let (visit_cookie, new_visit) = session::visit_of(req.headers());
    let visit = session::visit_id(&visit_cookie);
    let (user, session_secret, visitor_key) = match &visitor {
        Visitor::User { info, session } => (
            info.sub.clone(),
            Some(session.as_str()),
            credential_key(session),
        ),
        Visitor::Anonymous => (
            session::anonymous_subject(&visit_cookie),
            None,
            credential_key(&visit_cookie),
        ),
        Visitor::Agent { sub, .. } => (sub.clone(), None, credential_key(sub)),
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

    // 4. Rate limit per visitor and per app (`429`; dropped events are counted).
    let event_count = inbound.events.len();
    if let Err((who, retry_after)) = gw.telemetry.limiter.admit(
        site.resolved.tenant_id,
        site.resolved.app_id,
        visitor_key,
        event_count.max(1),
        matches!(visitor, Visitor::Anonymous)
            && (new_visit || {
                // Known only when the gateway traced this visit on this app.
                let here = session::VisitSite::of(site);
                !gw.visits
                    .traces(&visit_cookie)
                    .iter()
                    .any(|t| t.site.same_app(&here))
            }),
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

    // 5. Clean every event according to effective mode (previews always full).
    let privacy_mode = effective_mode(site) == "privacy";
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
                Some(wv) if wv.value.is_finite() && wv.value >= 0.0 => Some(WebVitalWire {
                    name: wv.name,
                    value: wv.value,
                }),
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
        let route = ev.route.as_deref().map(strip_route);
        let message = ev
            .message
            .as_deref()
            .map(|m| strip_text(m, MAX_MESSAGE_CHARS));
        let template = ev
            .template
            .as_deref()
            .map(|t| strip_text(t, MAX_TEMPLATE_CHARS));
        let stack = ev.stack.as_deref().map(|s| strip_text(s, MAX_STACK_CHARS));
        let fields = clean_fields(ev.fields);
        let trace_id = verified_trace_id(
            gw,
            site,
            &visit_cookie,
            session_secret,
            ev.trace_id.as_deref(),
        );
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

    if !cleaned.is_empty() {
        let count = cleaned.len() as u64;
        let out = BrowserTelemetryRequest {
            tenant_id: site.resolved.tenant_id,
            app_id: site.resolved.app_id,
            deployment_id: site.resolved.deployment_id,
            environment: site.info.environment,
            visit,
            user,
            events: cleaned,
        };
        if let Err(e) = gw.telemetry.sink.send(&out).await {
            tracing::warn!(
                target: "ruum::gateway",
                tenant = %site.resolved.tenant_id,
                app = %site.resolved.app_id,
                error = %e,
                "browser telemetry forward failed"
            );
            return pages::unavailable(site.look());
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
    if new_visit && let Ok(v) = HeaderValue::from_str(&session::visit_cookie(&visit_cookie)) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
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
        let rendered = render_script("privacy", false, "bottom_right", "https://ruum.localhost");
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
            "/plants/7"
        );
        assert_eq!(strip_route("?only=query"), "/");
        assert_eq!(
            strip_text(
                "at boom (https://garden.acme.ruumapps.localhost/app.js?token=abc#frag:14:9)",
                MAX_STACK_CHARS
            ),
            "at boom (https://garden.acme.ruumapps.localhost/app.js:14:9)"
        );
        assert_eq!(
            strip_text(
                "GET /api/orders?secret=123#top from 203.0.113.7",
                MAX_MESSAGE_CHARS
            ),
            "GET /api/orders from [redacted-ip]"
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
            "fetch https://[redacted-ip]/api and url=https://a.test/b and api/orders issue #12"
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
            "[redacted-cookie]; other=1"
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
            "/clients/[redacted-ip]/peer/[redacted-ip]"
        );
        assert_eq!(
            strip_text("saw __Host-ruum_app=secretvalue here", MAX_MESSAGE_CHARS),
            "saw [redacted-cookie] here"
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
            unverified_batches_per_window: 100,
            unverified_events_per_window: 1_000,
            max_visitors: 100,
            max_apps: 100,
            window: Duration::from_secs(60),
        });
        let t = TenantId::new();
        let a = NodeId::new();
        let v1 = credential_key("visitor-1");
        let v2 = credential_key("visitor-2");
        assert!(limiter.admit(t, a, v1, 2, false).is_ok());
        assert!(limiter.admit(t, a, v1, 2, false).is_ok());
        // Third batch for v1 exceeds visitor_batches_per_window (2).
        assert_eq!(
            limiter.admit(t, a, v1, 1, false).unwrap_err().0,
            RateRefusal::Visitor
        );
        // v2 still passes (app has 2 batches so far, cap 3).
        assert!(limiter.admit(t, a, v2, 1, false).is_ok());
        // Fourth batch for app exceeds app_batches_per_window (3).
        assert_eq!(
            limiter.admit(t, a, v2, 1, false).unwrap_err().0,
            RateRefusal::App
        );
    }

    #[test]
    fn unverified_visits_share_one_app_bucket() {
        let limiter = TelemetryLimiter::new(TelemetryRateLimits {
            unverified_batches_per_window: 2,
            ..TelemetryRateLimits::default()
        });
        let t = TenantId::new();
        let a = NodeId::new();
        // Each batch with a minted cookie is a new visitor bucket, but one shared app bucket.
        for i in 0..2 {
            let v = credential_key(&format!("fresh-{i}"));
            assert!(limiter.admit(t, a, v, 50, true).is_ok());
        }
        let v = credential_key("fresh-3");
        assert_eq!(
            limiter.admit(t, a, v, 50, true).unwrap_err().0,
            RateRefusal::Unverified
        );
        // Visitors with a cookie still pass.
        assert!(
            limiter
                .admit(t, a, credential_key("kept"), 1, false)
                .is_ok()
        );
    }
}
