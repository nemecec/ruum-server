//! Cleaning both ways (decision 0006 G point 2; `gateway.openapi.yaml` "The check of every
//! request" 3 and 4), the proxy to an upstream (card G-1b: a running sandbox, or the fixed test
//! upstream of the cleaning cases; one code path for both, [`send`]) and WebSockets.
//!
//! Request ([`clean_request`]): drop every header whose name starts with `ruum-` or `ruum_` (any
//! case; CGI, WSGI and PHP read `Ruum_User` as `Ruum-User`), the hop-by-hop headers and the names
//! listed in `Connection` (before the gateway adds its own), `X-Forwarded-*` (a prefix rule),
//! `Forwarded`, `X-Real-IP`, `tracestate`, `baggage` and `traceparent` (the gateway starts a new
//! trace), `Authorization` when the gateway authenticated the request with it, and the gateway's
//! cookies from `Cookie` (several `Cookie` headers merged into one, their other bytes unchanged,
//! also those that are not ASCII; a name is the gateway's when it
//! starts with `ruum` after an optional `__Host-` or `__Secure-` prefix, any case). The visitor's
//! IP address is never passed. Then [`add_gateway_headers`] adds `Ruum-User`, `Ruum-Request-Id`
//! and the new `traceparent`.
//!
//! Response ([`clean_response`]): drop an app's `Set-Cookie` whose name starts with `ruum` or
//! `__Host-ruum` / `__Secure-ruum` (any case), whose name is empty (`=ruum_app=x`: a browser sends
//! it back as `ruum_app=x`) or that has no `=`; drop hop-by-hop headers and the headers that would
//! let app code reach into the gateway's own part of the origin (card GATEWAY-3):
//! `Service-Worker-Allowed` (see [`crate::paths::worker_sees_gateway`]), and of `Clear-Site-Data`
//! everything but `"cache"` and `"storage"` (it would delete the gateway's cookies); add HSTS, `nosniff`,
//! `Referrer-Policy` and `frame-ancestors` ([`security_headers`]).
//!
//! # The proxy ([`send`], card G-1b)
//!
//! - **Streaming both ways.** The request body goes to the app as it arrives and the answer
//!   goes to the visitor as the app sends it; neither is read whole. A request body over
//!   [`ProxyConfig::max_body`] gets the `413` page: at once when its `Content-Length` says so
//!   (the app sees nothing), or when the stream passes the limit (the upstream request is cut
//!   off, so the app never gets a whole body). The forwarded request keeps the client's validated
//!   `Content-Length`, or is chunked when the client sent a chunked body (never both).
//! - **The upstream comes only from the core** (or the fixed test upstream). The gateway sets
//!   `Host` itself to the app's own host name; nothing of the request (its target, `Host`,
//!   `X-Forwarded-*` or `Ruum-*` headers) chooses where it goes. The client follows no redirect
//!   and uses no proxy from the environment: an app's redirect goes to the visitor as it is.
//! - **Limits.** Connecting has [`ProxyConfig::connect_timeout`] (1 s, as the check of a new
//!   address: the address of an ended sandbox is silent and may go to another tenant's sandbox
//!   while a longer try waits; card SBX-2, finding S-6). The app has [`ProxyConfig::first_byte`]
//!   (`RUUM_GATEWAY_UPSTREAM_TIMEOUT`; then the `504` page) until the head of its answer, counted
//!   from the end of the request's body; the body has its own limits ([`crate::uploads`]; then the
//!   `408` page). An answer's body that stalls longer than [`ProxyConfig::read_idle`] ends. An
//!   address that takes no
//!   connection is [`Sent::NoConnection`]: the caller forgets the cached address and, for a
//!   request without a body, asks the core once more (the instance may have scaled to zero).
//! - **Shares** (card GW-2). Each request takes an open slot of [`crate::sandbox::SandboxHold`]
//!   (per app, per visitor, per tenant and in all; `503` with `Retry-After` over a share, before the app is
//!   asked). The slot belongs to the request's body and the answer's body and is free when both
//!   are gone. An answer has no total time limit, so apps may stream for hours; the shares bound
//!   how many such answers are open. An upgrade that the app answers with an ordinary answer
//!   keeps its WebSocket slot the same way.
//! - **Recheck of long answers** (card LR-3, finding F-2). An app answer that stays open past
//!   [`ProxyConfig::answer_recheck_after`] gets the same access recheck as a WebSocket every
//!   [`ProxyConfig::ws_recheck`], through the caches that the invalidation feed drops. Short
//!   answers end before that and cost no recheck. A publish or rollback lets an open HTTP answer
//!   drain until the old instance stops, checking the visitor's right against the new deployment;
//!   a lost right or a core failure cuts the body (fail closed).
//!
//! # WebSockets
//!
//! An upgrade (`GET` with `Upgrade: websocket` and `upgrade` in `Connection`,
//! [`is_websocket_upgrade`]) reaches [`send`] only after the same access check as any request,
//! and gets the same cleaning and a fresh `Ruum-User`. The hop-by-hop rule drops `Connection` and
//! `Upgrade` on every other request; for this one case the forwarded request gets exactly
//! `Connection: upgrade` and `Upgrade: websocket` back, and the `101` answer the same two.
//!
//! - **Cross-site WebSocket hijacking** (decision of card G-1b, [`websocket_origin_ok`]): every
//!   app origin is its own site, and the app session cookie is `SameSite=Lax`, which a browser
//!   sends on a cross-site WebSocket handshake. So an upgrade whose `Origin` is not the app's own
//!   origin (`https://<host>`) gets the gateway's `403`. A missing `Origin` (not a browser) passes
//!   only for an agent token in `Authorization`, never with a cookie.
//! - **Shares.** Each open WebSocket takes a slot of [`crate::sandbox::SandboxHold`]: a per-app
//!   share (all deployments of the app), a per-visitor share, a per-tenant share and a global cap; over any of them,
//!   the `503` page before the app is asked.
//! - **A removed right ends an open WebSocket.** While a WebSocket is open, the gateway checks the
//!   host and the access again every [`ProxyConfig::ws_recheck`] (1 s; the answers come through
//!   `CoreCache`, which keeps them at most 3 s and drops changed entries on the invalidation feed).
//!   The recheck must find **the same visitor** as the handshake (review-g1b 1): the same person
//!   with the same app roles (what the handshake's `Ruum-User` token said), the same agent for the
//!   same person, or anonymous again. So on a public app a sign-out (the visitor would now pass as
//!   anonymous) or a removed role (the person would pass with other roles) closes it too. When the
//!   right or role is gone, the user signed out of Ruum, the public approval was withdrawn, or the
//!   core cannot answer (fail closed), the gateway writes a close frame (`1008`) to the visitor at
//!   once and drops both connections: within 5 s of the change. When a publish or rollback
//!   replaces the deployment while the visitor still has the same access, the gateway closes with
//!   `1012` (service restart), spread over [`ProxyConfig::ws_restart_spread`] so clients do not
//!   reconnect all at once while still closing within 5 s (card LR-3). When the app's side ends
//!   without a close frame of its own (sleep, crash or daily replacement), the gateway writes
//!   `1001` (going away). Every gateway close frame is written only between two frames of the app
//!   and never after the app already sent its own close frame ([`FrameTracker`]); in the middle of
//!   a frame the connections are dropped without one. Each direction is copied by its own task, so
//!   a side that stops reading cannot hold back the recheck or the idle close; a visitor that does
//!   not take the close frame within [`CLOSE_GRACE`] is dropped without it.
//! - **Idle.** A WebSocket without a byte either way for [`ProxyConfig::ws_idle`]
//!   (`RUUM_GATEWAY_WS_IDLE`) closes the same way (`1001`).
//!
//! # Open connections keep an app awake (card LR-2)
//!
//! Each body and each WebSocket of a sandbox has a [`Meter`] that notes when data moved; the
//! gateway reports that to the core about once a minute ([`crate::activity`], which says what
//! counts as data).

use crate::activity::{EventLines, Meter};
use crate::check::Visitor;
use crate::connections::{Client, Exchange, Warning};
use crate::reports::address;
use crate::sandbox::Places;
use crate::uploads::{self, Upload};
use crate::{Gateway, Site, pages};
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use futures::StreamExt;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use http::{Method, StatusCode, header};
use hyper_util::client::legacy;
use hyper_util::rt::TokioIo;
use std::collections::HashMap;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// The hop-by-hop headers (RFC 9110 7.6.1, and the old `Proxy-Connection`).
pub const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

/// Whether a header name (lower case) never passes from the internet to an app.
fn dropped_request_header(name: &str) -> bool {
    name.starts_with("ruum-")
        || name.starts_with("ruum_")
        || name.starts_with("x-forwarded-")
        || matches!(
            name,
            "forwarded"
                | "x-real-ip"
                | "tracestate"
                | "baggage"
                | "traceparent"
                | "host"
                | "cookie"
        )
        || HOP_BY_HOP.contains(&name)
}

/// The name of a cookie without a `__Host-` or `__Secure-` prefix (any case), lower case.
///
/// The cookie functions work on bytes: `document.cookie = "nimi=Jüri"` puts bytes into the header
/// that `HeaderValue::to_str` refuses, and one such cookie must not hide the others (card GATEWAY-3).
fn bare_cookie_name(name: &[u8]) -> Vec<u8> {
    let lower = name.trim_ascii().to_ascii_lowercase();
    for p in [b"__host-".as_slice(), b"__secure-"] {
        if let Some(rest) = lower.strip_prefix(p) {
            return rest.to_vec();
        }
    }
    lower
}

/// The name and the value of a cookie pair; `None` without a `=`.
fn split_cookie(pair: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = pair.iter().position(|b| *b == b'=')?;
    Some((&pair[..at], &pair[at + 1..]))
}

/// The cookie pairs of every `Cookie` header, without empty ones.
fn cookie_pairs(headers: &HeaderMap) -> impl Iterator<Item = &[u8]> {
    headers
        .get_all(http::header::COOKIE)
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b';'))
        .map(<[u8]>::trim_ascii)
        .filter(|pair| !pair.is_empty())
}

/// Whether a cookie name belongs to the gateway (it never reaches the app, and an app may not set
/// it): `ruum...` after an optional `__Host-` or `__Secure-` prefix, any case.
pub fn gateway_cookie_name(name: &[u8]) -> bool {
    bare_cookie_name(name).starts_with(b"ruum")
}

/// The `Cookie` header for the app: every `Cookie` header of the request merged, without the
/// gateway's cookies and empty pairs. `None` when nothing is left.
pub fn app_cookie_header(headers: &HeaderMap) -> Option<HeaderValue> {
    let kept: Vec<&[u8]> = cookie_pairs(headers)
        // A pair without `=` is a nameless cookie: its value may look like `ruum_app=...` only
        // with a `=`, so it is kept as the app's.
        .filter(|pair| !split_cookie(pair).is_some_and(|(name, _)| gateway_cookie_name(name)))
        .collect();
    if kept.is_empty() {
        return None;
    }
    HeaderValue::from_bytes(&kept.join(b"; ".as_slice())).ok()
}

/// The value of the gateway's cookie `name` (exact name, as the gateway sets it) in the request.
pub fn gateway_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    cookie_pairs(headers)
        .filter_map(split_cookie)
        .find(|(n, _)| *n == name.as_bytes())
        // The gateway's own values are ASCII.
        .and_then(|(_, v)| std::str::from_utf8(v.trim_ascii()).ok())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The headers of a request for the app (see the module docs). `strip_authorization` is true when
/// the gateway authenticated the request with its `Authorization` header.
pub fn clean_request(headers: &HeaderMap, strip_authorization: bool) -> HeaderMap {
    // The names that `Connection` lists, read before anything is removed.
    let listed: Vec<String> = headers
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let n = name.as_str();
        if dropped_request_header(n) || listed.iter().any(|l| l == n) {
            continue;
        }
        if strip_authorization && n == "authorization" {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    if let Some(v) = app_cookie_header(headers) {
        out.insert(http::header::COOKIE, v);
    }
    out
}

/// A new W3C trace context: `00-<32 hex trace>-<16 hex span>-01`, never all zeros.
pub fn new_traceparent() -> (String, String) {
    let mut trace = [0u8; 16];
    let mut span = [0u8; 8];
    loop {
        rand::fill(&mut trace[..]);
        rand::fill(&mut span[..]);
        if trace.iter().any(|b| *b != 0) && span.iter().any(|b| *b != 0) {
            break;
        }
    }
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let trace_id = hex(&trace);
    (format!("00-{trace_id}-{}-01", hex(&span)), trace_id)
}

/// Adds the gateway's own headers after [`clean_request`].
pub fn add_gateway_headers(
    out: &mut HeaderMap,
    user_token: &str,
    request_id: Uuid,
    traceparent: &str,
) {
    if let Ok(v) = HeaderValue::from_str(user_token) {
        out.insert(HeaderName::from_static("ruum-user"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&request_id.to_string()) {
        out.insert(HeaderName::from_static("ruum-request-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(traceparent) {
        out.insert(HeaderName::from_static("traceparent"), v);
    }
}

/// Whether an app's `Set-Cookie` value may reach the browser (see the module docs).
pub fn app_set_cookie_allowed(raw: &[u8]) -> bool {
    let first = raw.split(|b| *b == b';').next().unwrap_or_default();
    let Some((name, _)) = split_cookie(first) else {
        return false;
    };
    !name.trim_ascii().is_empty() && !gateway_cookie_name(name)
}

/// What an app's `Clear-Site-Data` may clear: not the cookies (`"cookies"`, `"*"`), because the
/// gateway's are among them. `None` when nothing is left.
fn app_clear_site_data(headers: &HeaderMap) -> Option<HeaderValue> {
    let kept: Vec<&str> = headers
        .get_all("clear-site-data")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|d| matches!(*d, "\"cache\"" | "\"storage\""))
        .collect();
    if kept.is_empty() {
        return None;
    }
    HeaderValue::from_str(&kept.join(", ")).ok()
}

/// The headers of an app's answer that never reach the browser as they are (see the module docs).
const DROPPED_RESPONSE: &[&str] = &[
    "content-length",
    "clear-site-data",
    "service-worker-allowed",
];

/// The environment of an app origin, for `frame-ancestors`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// A live app: `'none'` unless the app sets its own value.
    Live,
    /// A preview: only the Ruum UI origin, whatever the app sends.
    Preview,
}

/// Removes the `frame-ancestors` directives of one CSP value.
fn without_frame_ancestors(csp: &str) -> String {
    csp.split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .filter(|d| {
            !d.to_ascii_lowercase()
                .split_whitespace()
                .next()
                .is_some_and(|n| n == "frame-ancestors")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Adds the response headers of every answer of an app origin: HSTS, `nosniff`,
/// `Referrer-Policy` and the `frame-ancestors` of the environment. The app's own
/// `Referrer-Policy` stays; a preview's CSP loses its `frame-ancestors` for the UI origin's.
pub fn security_headers(h: &mut HeaderMap, frame: Frame, ui_origin: &str) {
    h.insert(
        http::header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000"),
    );
    h.insert(
        http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if !h.contains_key(http::header::REFERRER_POLICY) {
        h.insert(
            http::header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        );
    }
    let csps: Vec<String> = h
        .get_all(http::header::CONTENT_SECURITY_POLICY)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    match frame {
        Frame::Live => {
            let own = csps.iter().any(|c| {
                c.split([';', ','])
                    .any(|d| d.trim().to_ascii_lowercase().starts_with("frame-ancestors"))
            });
            if !own {
                h.append(
                    http::header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("frame-ancestors 'none'"),
                );
            }
        }
        Frame::Preview => {
            h.remove(http::header::CONTENT_SECURITY_POLICY);
            for c in csps {
                let rest = without_frame_ancestors(&c);
                if !rest.is_empty()
                    && let Ok(v) = HeaderValue::from_str(&rest)
                {
                    h.append(http::header::CONTENT_SECURITY_POLICY, v);
                }
            }
            let fa = format!("frame-ancestors {}", ui_origin.trim_end_matches('/'));
            if let Ok(v) = HeaderValue::from_str(&fa) {
                h.append(http::header::CONTENT_SECURITY_POLICY, v);
            }
        }
    }
}

/// The headers of an app's answer for the browser (see the module docs).
pub fn clean_response(headers: &HeaderMap, frame: Frame, ui_origin: &str) -> HeaderMap {
    let listed: Vec<String> = headers
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .collect();
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n) || DROPPED_RESPONSE.contains(&n) || listed.iter().any(|l| l == n)
        {
            continue;
        }
        if n == "set-cookie" && !app_set_cookie_allowed(value.as_bytes()) {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    if let Some(v) = app_clear_site_data(headers) {
        out.insert(HeaderName::from_static("clear-site-data"), v);
    }
    security_headers(&mut out, frame, ui_origin);
    out
}

/// The fixed test upstream of the cleaning cases (`set_upstream` of the T-6 world): a deployment
/// whose requests go to a URL instead of its static files, before G-1b exists. Never set from the
/// environment; the production binary has none.
#[derive(Default)]
pub struct TestUpstreams {
    map: RwLock<HashMap<Uuid, String>>,
}

impl TestUpstreams {
    pub fn set(&self, deployment: Uuid, url: &str) {
        self.map
            .write()
            .expect("upstreams lock")
            .insert(deployment, url.trim_end_matches('/').to_string());
    }

    pub fn get(&self, deployment: Uuid) -> Option<String> {
        self.map
            .read()
            .expect("upstreams lock")
            .get(&deployment)
            .cloned()
    }
}

/// The largest request body the proxy forwards (16 MiB).
pub const MAX_FORWARD_BODY: u64 = 16 * 1024 * 1024;

/// The settings of the proxy (see the module docs).
#[derive(Clone, Debug)]
pub struct ProxyConfig {
    pub connect_timeout: Duration,
    /// From the end of the request's body to the head of the answer
    /// (`RUUM_GATEWAY_UPSTREAM_TIMEOUT`, default 60 s); also the longest time in which the app takes
    /// nothing of a body that waits for it.
    pub first_byte: Duration,
    /// The longest pause of the visitor inside a request's body, before the answer begins.
    pub upload_idle: Duration,
    /// The longest time of a request's body, before the answer begins.
    pub upload_total: Duration,
    /// The longest pause inside an answer's body, and inside a request's body after the answer
    /// began.
    pub read_idle: Duration,
    /// A WebSocket without traffic closes after this long (`RUUM_GATEWAY_WS_IDLE`, default
    /// 10 min).
    pub ws_idle: Duration,
    /// How often an open WebSocket's or long answer's access is checked again (at most 1 s, so a
    /// removed right ends it within 5 s together with the 3 s cache).
    pub ws_recheck: Duration,
    /// How long an HTTP answer may stay open before the gateway starts rechecking its access
    /// (card LR-3). Short answers end before this and cost no recheck; default 4 s (`CHECK_TTL` +
    /// `ws_recheck`, so a right removed right after the request starts still ends the answer
    /// within 5 s even without the invalidation feed).
    pub answer_recheck_after: Duration,
    /// How widely WebSocket `1012` closes are spread after a publish or rollback (card LR-3), so
    /// clients do not reconnect all at once while every socket still closes within 5 s.
    pub ws_restart_spread: Duration,
    pub max_body: u64,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            connect_timeout: crate::sandbox::PROBE_CONNECT,
            first_byte: Duration::from_secs(60),
            upload_idle: Duration::from_secs(30),
            // Provisional: 16 MiB over 0.25 Mbit/s take 9 minutes.
            upload_total: Duration::from_secs(600),
            read_idle: Duration::from_secs(300),
            ws_idle: Duration::from_secs(600),
            ws_recheck: Duration::from_secs(1),
            answer_recheck_after: Duration::from_secs(4),
            ws_restart_spread: Duration::from_secs(3),
            max_body: MAX_FORWARD_BODY,
        }
    }
}

/// The client of the proxy (see [`crate::connections::client`]).
pub fn client(cfg: &ProxyConfig) -> Client {
    crate::connections::client(cfg.connect_timeout, None)
}

/// A non-pooling client for the single fresh-connection retry of a safe, idempotent request
/// without a body after a kept connection closes before the app answers (backlog T-101).
pub fn fresh_client(cfg: &ProxyConfig) -> Client {
    crate::connections::fresh_client(cfg.connect_timeout)
}

/// Whether a request may be tried once more on a fresh connection when a kept upstream connection
/// closes before any answer arrives (backlog T-101): only safe, idempotent methods (`GET`,
/// `HEAD`, `OPTIONS`), without a body and not a WebSocket upgrade. Requests with side effects
/// (`POST`, `PUT`, `PATCH`, `DELETE`, or any custom method) are never sent twice.
pub fn may_retry_closed(method: &Method, has_body: bool, is_upgrade: bool) -> bool {
    !has_body && !is_upgrade && matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Whether a request is a WebSocket upgrade: `GET`, `Upgrade: websocket` and the token
/// `upgrade` in `Connection` (names and values without case).
pub fn is_websocket_upgrade(method: &Method, headers: &HeaderMap) -> bool {
    let upgrade = headers
        .get_all(header::UPGRADE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("websocket"))
        });
    let connection = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
        });
    method == Method::GET && upgrade && connection
}

/// The `Origin` rule of WebSocket upgrades (see the module docs): exactly one `Origin`, equal to
/// `https://<host>`; none only for an agent token or a partner API key.
pub fn websocket_origin_ok(headers: &HeaderMap, host: &str, visitor: &Visitor) -> bool {
    let mut all = headers.get_all(header::ORIGIN).iter();
    match (all.next(), all.next()) {
        (None, _) => matches!(
            visitor,
            Visitor::Agent { .. } | Visitor::Partner { .. } | Visitor::App { .. }
        ),
        (Some(v), None) => v
            .to_str()
            .map(|o| o.eq_ignore_ascii_case(&format!("https://{host}")))
            .unwrap_or(false),
        (Some(_), Some(_)) => false,
    }
}

/// A request that passed the check, ready to be sent.
pub struct Outgoing {
    pub method: Method,
    /// The path and query.
    pub target: String,
    /// The headers as the visitor sent them (cleaned at each send).
    pub headers: HeaderMap,
    /// The body; `None` for a request without one (it can be sent again).
    pub body: Option<Body>,
    /// The visitor's side of a WebSocket upgrade.
    pub upgrade: Option<hyper::upgrade::OnUpgrade>,
    chunked: bool,
    /// It was sent once more already ([`may_retry_closed`]). The caller can send it to another address
    /// after that, and there it has no further try: an app gets a request twice at most.
    sent_again: bool,
}

impl Outgoing {
    /// Takes the request apart. `Err` is the `413` page of a declared body over the limit.
    pub fn new(mut req: Request, site: &Site, max_body: u64) -> Result<Self, Box<Response>> {
        let upgrade =
            is_websocket_upgrade(req.method(), req.headers()).then(|| hyper::upgrade::on(&mut req));
        let (parts, body) = req.into_parts();
        let chunked = parts.headers.contains_key(header::TRANSFER_ENCODING);
        let length = parts
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        if length.is_some_and(|n| n > max_body) {
            return Err(Box::new(pages::too_large(site.look())));
        }
        let has_body = upgrade.is_none() && (chunked || length.is_some_and(|n| n > 0));
        Ok(Self {
            method: parts.method,
            target: parts
                .uri
                .path_and_query()
                .map(|p| p.as_str().to_string())
                .unwrap_or_else(|| "/".into()),
            headers: parts.headers,
            body: has_body.then_some(body),
            upgrade,
            chunked,
            sent_again: false,
        })
    }
}

/// The result of [`send`].
pub enum Sent {
    /// The answer for the visitor (the app's, or a page of the gateway).
    Answer(Response),
    /// The address took no connection. `Some`: nothing was sent and the request can go to
    /// another address; `None`: its body is gone.
    NoConnection(Option<Outgoing>),
}

/// Who sends: the visitor that passed the check.
pub struct Sender<'a> {
    pub visitor: &'a Visitor,
    pub strip_authorization: bool,
    /// [`visitor_key`] of the request.
    pub key: Uuid,
}

/// Who a request counts for among the visitors of `site`'s app (card GW-2): the person, partner key,
/// calling app or agent; for an anonymous visitor its address (IPv6 by the `/64`), which it cannot
/// choose as freely as a cookie. The key is a hash that lives only as long as the request.
pub(crate) fn visitor_key(site: &Site, visitor: &Visitor, client: Option<IpAddr>) -> Uuid {
    let (kind, who) = match visitor {
        Visitor::User { info, .. } => ("user", info.sub.clone().into_bytes()),
        Visitor::Agent { sub, on_behalf_of } => {
            ("agent", format!("{on_behalf_of}\0{sub}").into_bytes())
        }
        Visitor::Partner { key_id, .. } => ("partner", key_id.as_bytes().to_vec()),
        Visitor::App {
            caller_principal, ..
        } => ("app", caller_principal.as_bytes().to_vec()),
        Visitor::Anonymous { .. } => {
            let tenant = site.resolved.tenant_id;
            let bucket = client
                .and_then(|c| address::bucket_key(&[0; 32], tenant, c, address::Prefix::Host));
            ("anonymous", bucket.unwrap_or_default().to_vec())
        }
    };
    let mut h = blake3::Hasher::new();
    for part in [
        site.resolved.app_id.0.as_bytes(),
        kind.as_bytes(),
        &[0],
        &who,
    ] {
        h.update(part);
    }
    let mut key = [0; 16];
    key.copy_from_slice(&h.finalize().as_bytes()[..16]);
    Uuid::from_bytes(key)
}

/// Logs a request over a share of open requests (see [`Warning`]).
pub(crate) fn log_busy(site: &Site) {
    static WARNING: Warning = Warning::new();
    if let Some(more) = WARNING.due() {
        tracing::warn!(
            target: "ruum::gateway",
            tenant = %site.resolved.tenant_id,
            app = %site.resolved.app_id,
            more,
            "the share of open requests of an app, a tenant or the gateway is full"
        );
    }
}

/// `body` with an open slot (card GW-2): the slot is free once the body is read to its end or
/// dropped.
pub(crate) fn holding(body: Body, slot: Arc<Places>) -> Body {
    Body::from_stream(body.into_data_stream().map(move |chunk| {
        let _open = &slot;
        chunk
    }))
}

/// A body stream that fails when no byte comes for `idle`.
pub(crate) fn bounded(body: Body, idle: Duration) -> Body {
    let stream = futures::stream::try_unfold(body.into_data_stream(), move |mut data| async move {
        match tokio::time::timeout(idle, data.next()).await {
            Err(_) => Err(std::io::Error::other("the body stalled")),
            Ok(None) => Ok(None),
            Ok(Some(chunk)) => Ok(Some((chunk.map_err(std::io::Error::other)?, data))),
        }
    });
    Body::from_stream(stream)
}

/// Whether the browser says that a page of this origin asked, or that the visitor opened a page in a
/// window: only then the proof of the trace goes into the answer. Another origin that shows a
/// picture or a frame of the app could read `Server-Timing` when the app allows it
/// (`Timing-Allow-Origin`).
fn own_origin_asked(headers: &HeaderMap) -> bool {
    let value = |name: &str| headers.get(name).map_or(&b""[..], HeaderValue::as_bytes);
    value("sec-fetch-site") == b"same-origin"
        || (value("sec-fetch-mode") == b"navigate" && value("sec-fetch-dest") == b"document")
}

/// Makes an answer fit for a proof, which is for one browser: no cache between the browser and the
/// gateway (a CDN in front of an own domain) may keep it. An answer that the app wants kept for
/// everybody (`public`, `max-age` without `private`, `Expires`) stays as it is and gets no proof
/// (`false`). Every other answer without `private` or `no-store` gets `private`, which changes
/// nothing for the browser's own cache.
fn kept_from_shared_caches(answer: &mut HeaderMap) -> bool {
    let mut all = String::new();
    for v in answer.get_all(header::CACHE_CONTROL) {
        all.push_str(&String::from_utf8_lossy(v.as_bytes()).to_ascii_lowercase());
        all.push(',');
    }
    // `private="set-cookie"` is about that header only, so it does not count.
    if all
        .split(',')
        .any(|d| matches!(d.trim(), "private" | "no-store"))
    {
        return true;
    }
    let shared = all.split(',').any(|d| {
        let name = d.split('=').next().unwrap_or_default().trim();
        matches!(name, "public" | "s-maxage" | "max-age")
    });
    if shared || answer.contains_key(header::EXPIRES) {
        return false;
    }
    answer.append(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    true
}

/// `body`, noting its data in `meter` (card LR-2). With `lines` (server-sent events) only the
/// chunks with a field line are data.
fn metered(body: Body, meter: Option<Arc<Meter>>, mut lines: Option<EventLines>) -> Body {
    let Some(meter) = meter else {
        return body;
    };
    Body::from_stream(body.into_data_stream().map(move |chunk| {
        if let Ok(c) = &chunk
            && !c.is_empty()
            && lines.as_mut().is_none_or(|l| l.feed(c))
        {
            meter.data();
        }
        chunk
    }))
}

/// The line reader for an answer of server-sent events that the gateway can read: in a
/// compressed one, every byte is data.
fn event_lines(headers: &HeaderMap) -> Option<EventLines> {
    let is = |name: HeaderName, want: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(want))
    };
    let plain =
        !headers.contains_key(header::CONTENT_ENCODING) || is(header::CONTENT_ENCODING, "identity");
    (plain && is(header::CONTENT_TYPE, "text/event-stream")).then(EventLines::default)
}

/// State of [`rechecked`], an open HTTP answer whose access is rechecked once it outlives
/// [`ProxyConfig::answer_recheck_after`] (card LR-3).
struct RecheckedAnswer {
    data: axum::body::BodyDataStream,
    gw: Arc<Gateway>,
    site: Site,
    headers: HeaderMap,
    visitor: Visitor,
    every: Duration,
    sleep: Pin<Box<tokio::time::Sleep>>,
}

/// `body`, rechecking the visitor's access once it stays open past
/// [`ProxyConfig::answer_recheck_after`] and then every [`ProxyConfig::ws_recheck`] (card LR-3,
/// F-2). Short answers end before that and cost no recheck. A publish or rollback
/// ([`crate::Access::Replaced`]) lets the answer drain until the old instance stops, while still
/// checking the visitor's right against the new deployment; a lost right or a core failure cuts
/// the body (fail closed).
fn rechecked(
    body: Body,
    gw: Arc<Gateway>,
    site: Site,
    headers: HeaderMap,
    visitor: Visitor,
    started: tokio::time::Instant,
) -> Body {
    let every = gw.proxy.ws_recheck;
    let after = gw.proxy.answer_recheck_after;
    let state = RecheckedAnswer {
        data: body.into_data_stream(),
        gw,
        site,
        headers,
        visitor,
        every,
        sleep: Box::pin(tokio::time::sleep_until(started + after)),
    };
    let stream = futures::stream::try_unfold(state, |mut state| async move {
        loop {
            tokio::select! {
                biased;
                () = state.sleep.as_mut() => {
                    match crate::still_allowed(&state.gw, &state.site, &state.headers, &state.visitor).await {
                        crate::Access::Allowed | crate::Access::Replaced => {
                            state.sleep.as_mut().reset(tokio::time::Instant::now() + state.every);
                        }
                        crate::Access::Denied | crate::Access::Unavailable => {
                            tracing::info!(
                                target: "ruum::gateway",
                                "an open answer lost its access"
                            );
                            return Err(std::io::Error::other("the access ended"));
                        }
                    }
                }
                next = state.data.next() => {
                    return match next {
                        None => Ok(None),
                        Some(chunk) => Ok(Some((chunk.map_err(std::io::Error::other)?, state))),
                    };
                }
            }
        }
    });
    Body::from_stream(stream)
}

/// Sends a request that passed the check to `upstream` (`http://<host>:<port>`), cleaned both
/// ways (see the module docs). A WebSocket upgrade that the app accepts is joined here.
pub async fn send(
    gw: &Arc<Gateway>,
    site: &Site,
    from: &Sender<'_>,
    mut out: Outgoing,
    upstream: &str,
) -> Sent {
    let cfg = &gw.proxy;
    let started = tokio::time::Instant::now();
    if out.upgrade.is_some() && !websocket_origin_ok(&out.headers, &site.name, from.visitor) {
        tracing::warn!(
            target: "ruum::security",
            event = "gateway.websocket_origin_refused",
            "a WebSocket upgrade from another origin was refused"
        );
        return Sent::Answer(pages::forbidden(site.look()));
    }
    let (tenant, app) = (site.resolved.tenant_id, site.resolved.app_id);
    let slot = if out.upgrade.is_some() {
        let Some(slot) = gw.sandboxes.open_socket(tenant, app, from.key) else {
            static WARNING: Warning = Warning::new();
            if let Some(more) = WARNING.due() {
                tracing::warn!(target: "ruum::gateway", more, "the WebSocket share of an app is full");
            }
            return Sent::Answer(pages::busy(site.look()));
        };
        Arc::new(slot)
    } else {
        // Not counted for the automatic rollback: visitors open these requests, not the app.
        let Some(slot) = gw.sandboxes.open_request(tenant, app, from.key) else {
            log_busy(site);
            return Sent::Answer(pages::busy(site.look()));
        };
        Arc::new(slot)
    };
    let subject = crate::subject_of(from.visitor);
    let claims = gw.tokens.claims(
        site.audience(),
        site.info.environment.as_str(),
        &site.host.tenant_slug,
        &subject,
    );
    let Ok(user_token) = gw.tokens.sign(&claims) else {
        return Sent::Answer(pages::unavailable(site.look()));
    };
    let (traceparent, trace_id) = new_traceparent();
    let session = match from.visitor {
        Visitor::User { session, .. } => Some(session.as_str()),
        _ => None,
    };
    // People only: a program has no page that reports.
    let proof = matches!(
        from.visitor,
        Visitor::User { .. } | Visitor::Anonymous { .. }
    )
    .then(|| {
        crate::session::trace_proof(
            gw.tokens.trace_proof_key(),
            crate::session::VisitSite::of(site),
            session,
            &trace_id,
            ruum_core::now().unix_timestamp(),
        )
    });
    let asked = own_origin_asked(&out.headers);
    let mut headers = clean_request(&out.headers, from.strip_authorization);
    // One framing only: the validated length, or chunked; no length without a body.
    if out.chunked || out.body.is_none() {
        let zero = headers
            .get(header::CONTENT_LENGTH)
            .is_some_and(|v| v.as_bytes() == b"0");
        if out.chunked || !zero {
            headers.remove(header::CONTENT_LENGTH);
        }
    }
    if out.upgrade.is_some() {
        // The one exception to the hop-by-hop rule (see the module docs).
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    }
    if let Ok(h) = HeaderValue::from_str(&site.name) {
        headers.insert(header::HOST, h);
    }
    add_gateway_headers(&mut headers, &user_token, Uuid::now_v7(), &traceparent);
    let body = out.body.take();
    let had_body = body.is_some();
    // The path goes to the app as the visitor sent it, and as `crate::paths` checked it. It starts
    // with `/`, so it cannot change the host.
    let uri = format!("{upstream}{}", out.target).parse::<http::Uri>();
    let (Ok(uri), true) = (uri, out.target.starts_with('/')) else {
        return Sent::Answer(pages::bad_request(site.look()));
    };
    let meter = site
        .info
        .sandbox
        .then(|| Arc::new(gw.activity.meter(crate::upstream_query(site))));
    let (body, mut upload) = match body {
        None => (Body::empty(), Upload::none()),
        Some(b) => {
            let limits = uploads::Limits {
                bytes: cfg.max_body,
                idle: cfg.upload_idle,
                total: cfg.upload_total,
                idle_after_answer: cfg.read_idle,
            };
            let (b, upload) = Upload::of(b, limits);
            // Both bodies hold the slot: an app can answer before the visitor sent it all.
            let b = metered(b, meter.clone(), None);
            (holding(b, slot.clone()), upload)
        }
    };
    let retryable =
        !out.sent_again && may_retry_closed(&out.method, had_body, out.upgrade.is_some());
    let retry_headers = retryable.then(|| headers.clone());
    let retry_uri = retryable.then(|| uri.clone());
    let first_byte_deadline = tokio::time::Instant::now() + cfg.first_byte;
    let mut request = Request::new(body);
    *request.method_mut() = out.method.clone();
    *request.uri_mut() = uri;
    *request.headers_mut() = headers;
    let connection = legacy::connect::capture_connection(&mut request);
    // A failed or slow answer to a request with a body may be the visitor's doing (a slow or
    // broken upload): it never counts toward the automatic rollback (card W-3c).
    let failed = || {
        if !had_body {
            gw.metrics.record_gateway_5xx(site, from.visitor);
        }
    };
    let answer = tokio::select! {
        biased;
        answer = gw.upstream_http.request(request) => Some(answer),
        () = upload.app_is_late(cfg.first_byte) => None,
    };
    let up = match answer {
        None => {
            failed();
            return Sent::Answer(pages::timeout(site.look()));
        }
        Some(Err(_)) if upload.over() => {
            return Sent::Answer(pages::too_large(site.look()));
        }
        Some(Err(_)) if upload.late() => {
            return Sent::Answer(pages::body_late(site.look()));
        }
        Some(Err(e)) if e.is_connect() => {
            tracing::warn!(target: "ruum::gateway", "the upstream took no connection");
            return Sent::NoConnection((!had_body).then_some(out));
        }
        Some(Err(e)) if retryable && Exchange::of(&connection).is_some_and(|x| x.unanswered()) => {
            // Backlog T-101: a kept connection failed before one byte of an answer came. Try once
            // more on a fresh (non-pooled) connection within the same first-byte deadline.
            tracing::debug!(target: "ruum::gateway", error = %e, "kept upstream connection closed; retrying once on a fresh connection");
            out.sent_again = true;
            let mut retry_req = Request::new(Body::empty());
            *retry_req.method_mut() = out.method.clone();
            *retry_req.uri_mut() = retry_uri.expect("retry_uri present when retryable");
            *retry_req.headers_mut() = retry_headers.expect("retry_headers present when retryable");
            match tokio::time::timeout_at(
                first_byte_deadline,
                gw.upstream_http_fresh.request(retry_req),
            )
            .await
            {
                Err(_) => {
                    failed();
                    return Sent::Answer(pages::timeout(site.look()));
                }
                Ok(Err(e2)) if e2.is_connect() => {
                    tracing::warn!(target: "ruum::gateway", "the upstream took no connection on retry");
                    return Sent::NoConnection(Some(out));
                }
                Ok(Err(e2)) => {
                    tracing::warn!(target: "ruum::gateway", error = %e2, "the upstream did not answer on retry");
                    failed();
                    return Sent::Answer(pages::page(
                        StatusCode::BAD_GATEWAY,
                        "The app did not answer.",
                        site.frame(),
                        &gw.config.ui_origin,
                    ));
                }
                Ok(Ok(r)) => r,
            }
        }
        Some(Err(e)) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the upstream did not answer");
            failed();
            return Sent::Answer(pages::page(
                StatusCode::BAD_GATEWAY,
                "The app did not answer.",
                site.frame(),
                &gw.config.ui_origin,
            ));
        }
        Some(Ok(r)) => r,
    };
    upload.answered();
    let status = up.status();
    let mut headers = clean_response(up.headers(), site.frame(), &gw.config.ui_origin);
    if status == StatusCode::SWITCHING_PROTOCOLS {
        let Some(visitor_side) = out.upgrade.take() else {
            // A 101 to a request that asked for no upgrade.
            gw.metrics.record_gateway_5xx(site, from.visitor);
            return Sent::Answer(pages::not_running(site.look()));
        };
        gw.metrics.record_upstream(site, from.visitor, status);
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        tokio::spawn(splice(
            gw.clone(),
            site.clone(),
            out.headers,
            from.visitor.clone(),
            visitor_side,
            hyper::upgrade::on(up),
            slot,
            meter,
        ));
        let mut r = Response::new(Body::empty());
        *r.status_mut() = status;
        *r.headers_mut() = headers;
        return Sent::Answer(r);
    }
    // Not a cookie and not kept by the browser: the page reads it from memory (card CONSENT-1).
    if let Some(proof) = proof
        && asked
        && kept_from_shared_caches(&mut headers)
        && let Ok(v) = HeaderValue::from_str(&format!(
            "{};desc=\"{proof}\"",
            crate::session::TRACE_TIMING
        ))
    {
        headers.append(HeaderName::from_static("server-timing"), v);
    }
    gw.metrics.record_upstream(site, from.visitor, status);
    let lines = event_lines(up.headers());
    let answer = bounded(Body::new(up.into_body()), cfg.read_idle);
    let answer = metered(answer, meter, lines);
    let answer = rechecked(
        answer,
        gw.clone(),
        site.clone(),
        out.headers,
        from.visitor.clone(),
        started,
    );
    let mut r = Response::new(holding(answer, slot));
    *r.status_mut() = status;
    *r.headers_mut() = headers;
    Sent::Answer(r)
}

/// The close frame `1008` (policy violation): the access ended.
pub const CLOSE_POLICY: [u8; 4] = [0x88, 0x02, 0x03, 0xF0];
/// The close frame `1001` (going away): idle, or the app's side ended without a close frame of its
/// own (sleep, crash or daily replacement; card LR-3).
pub const CLOSE_IDLE: [u8; 4] = [0x88, 0x02, 0x03, 0xE9];
/// The close frame `1012` (service restart): the host now serves another deployment after a
/// publish or rollback (card LR-3).
pub const CLOSE_RESTART: [u8; 4] = [0x88, 0x02, 0x03, 0xF4];

/// Follows the frame borders of a WebSocket byte stream (RFC 6455 5.2), so the gateway writes
/// its own close frame only between two frames of the app and never after a close frame that the
/// app already sent (card LR-3), and tells data frames from control frames (card LR-2).
#[derive(Debug, Default)]
pub struct FrameTracker {
    head: Vec<u8>,
    remaining: u64,
    /// The payload that `remaining` counts is of a data frame.
    data: bool,
    /// Whether a close frame (opcode 8) was seen on this stream.
    saw_close: bool,
}

impl FrameTracker {
    /// Whether the stream is between two frames.
    pub fn at_border(&self) -> bool {
        self.head.is_empty() && self.remaining == 0
    }

    /// Whether the stream already carried a close frame (opcode 8).
    pub fn saw_close(&self) -> bool {
        self.saw_close
    }

    /// The length of a frame head and of its payload, once the head says both.
    fn parse(h: &[u8]) -> Option<(usize, u64)> {
        if h.len() < 2 {
            return None;
        }
        let masked = h[1] & 0x80 != 0;
        let short = h[1] & 0x7f;
        let ext = match short {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        if h.len() < 2 + ext {
            return None;
        }
        let payload = match short {
            126 => u64::from(u16::from_be_bytes([h[2], h[3]])),
            127 => u64::from_be_bytes([h[2], h[3], h[4], h[5], h[6], h[7], h[8], h[9]]),
            n => u64::from(n),
        };
        Some((2 + ext + if masked { 4 } else { 0 }, payload))
    }

    /// Takes the next bytes of the stream. True when they hold a part of a data frame (text,
    /// binary or a continuation), not only of ping, pong, close or unknown frames.
    pub fn feed(&mut self, mut data: &[u8]) -> bool {
        let mut moved = false;
        while !data.is_empty() {
            if self.remaining > 0 {
                let n = usize::try_from(self.remaining)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                self.remaining -= n as u64;
                moved |= self.data;
                data = &data[n..];
                continue;
            }
            self.head.push(data[0]);
            data = &data[1..];
            if let Some((head, payload)) = Self::parse(&self.head)
                && self.head.len() == head
            {
                self.data = matches!(self.head[0] & 0x0f, 0..=2);
                self.saw_close |= self.head[0] & 0x0f == 8;
                moved |= self.data;
                self.head.clear();
                self.remaining = payload;
            }
        }
        moved
    }
}

/// How long the gateway waits for the app-to-visitor copy to write its close frame and end,
/// once the WebSocket closes; a visitor that does not read by then is dropped without one.
pub const CLOSE_GRACE: Duration = Duration::from_millis(500);

/// Joins the visitor's and the app's upgraded connections until one ends, the access ends or
/// the WebSocket is idle (see the module docs).
///
/// Each direction is copied by its own task, and this loop only watches them, the recheck and
/// the idle limit (review-g1b 2). So a side that stops reading stalls only its own copy: the
/// recheck and the idle close still run on time, and closing aborts both copies, which frees the
/// WebSocket slot.
#[allow(clippy::too_many_arguments)]
async fn splice(
    gw: Arc<Gateway>,
    site: Site,
    headers: HeaderMap,
    visitor: Visitor,
    visitor_side: hyper::upgrade::OnUpgrade,
    app_side: hyper::upgrade::OnUpgrade,
    _slot: Arc<Places>,
    meter: Option<Arc<Meter>>,
) {
    let cfg = gw.proxy.clone();
    let (app, visitor_io) = match tokio::join!(app_side, visitor_side) {
        (Ok(a), Ok(v)) => (TokioIo::new(a), TokioIo::new(v)),
        _ => {
            tracing::warn!(target: "ruum::gateway", "a WebSocket upgrade did not complete");
            return;
        }
    };
    let (mut vr, mut vw) = tokio::io::split(visitor_io);
    let (mut ar, mut aw) = tokio::io::split(app);
    let started = tokio::time::Instant::now();
    // The time of the last byte either way, in milliseconds after `started`.
    let last = Arc::new(AtomicU64::new(0));
    let touch = {
        let last = last.clone();
        move || {
            let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            last.store(ms, Ordering::Relaxed);
        }
    };
    let (close_tx, mut close_rx) = tokio::sync::watch::channel::<Option<[u8; 4]>>(None);
    // Returns `true` when the visitor's side ended, `false` when writing to the app failed (so
    // `down` may still be forwarding the app's own close frame or writing `1001`).
    let mut up = tokio::spawn({
        let (touch, meter) = (touch.clone(), meter.clone());
        async move {
            let mut frames = FrameTracker::default();
            let mut buf = vec![0u8; 16 * 1024];
            let visitor_ended = loop {
                match vr.read(&mut buf).await {
                    Ok(0) | Err(_) => break true,
                    Ok(n) => {
                        if aw.write_all(&buf[..n]).await.is_err() || aw.flush().await.is_err() {
                            break false;
                        }
                        touch();
                        if frames.feed(&buf[..n])
                            && let Some(m) = &meter
                        {
                            m.data();
                        }
                    }
                }
            };
            let _ = aw.shutdown().await;
            visitor_ended
        }
    });
    let mut down = tokio::spawn(async move {
        let mut frames = FrameTracker::default();
        let mut buf = vec![0u8; 16 * 1024];
        let close = loop {
            tokio::select! {
                biased;
                changed = close_rx.changed() => {
                    break if changed.is_ok() { *close_rx.borrow() } else { None };
                }
                r = ar.read(&mut buf) => match r {
                    // The app's side ended (sleep, crash or replacement): send `1001` when between
                    // two frames and the app has not sent its own close frame (card LR-3).
                    Ok(0) | Err(_) => break Some(CLOSE_IDLE),
                    Ok(n) => {
                        let data = frames.feed(&buf[..n]);
                        if vw.write_all(&buf[..n]).await.is_err() || vw.flush().await.is_err() {
                            break None;
                        }
                        touch();
                        if data && let Some(m) = &meter {
                            m.data();
                        }
                    }
                },
            }
        };
        // The close frame only between two frames of the app, and never a second one after the
        // app's own close frame (card LR-3).
        if let Some(frame) = close
            && frames.at_border()
            && !frames.saw_close()
        {
            let _ = tokio::time::timeout(CLOSE_GRACE, async {
                let _ = vw.write_all(&frame).await;
                let _ = vw.flush().await;
            })
            .await;
        }
        let _ = vw.shutdown().await;
    });
    let mut tick = tokio::time::interval(cfg.ws_recheck);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // After a publish or rollback, close with `1012` at a random point in `ws_restart_spread` so
    // clients do not reconnect all at once. Rechecks still run meanwhile, so a lost right closes
    // at once with `1008`.
    let mut restart_at: Option<tokio::time::Instant> = None;
    let (close, wait_down) = loop {
        let wait_restart = async {
            match restart_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = &mut up => {
                let visitor_ended = r.unwrap_or(true);
                break (None, !visitor_ended);
            }
            _ = &mut down => break (None, false),
            () = wait_restart => {
                tracing::info!(
                    target: "ruum::gateway",
                    "an open WebSocket closed after a new release"
                );
                break (Some(CLOSE_RESTART), false);
            }
            _ = tick.tick() => {
                let idle_ms = u64::try_from(started.elapsed().as_millis())
                    .unwrap_or(u64::MAX)
                    .saturating_sub(last.load(Ordering::Relaxed));
                if Duration::from_millis(idle_ms) >= cfg.ws_idle {
                    break (Some(CLOSE_IDLE), false);
                }
                match crate::still_allowed(&gw, &site, &headers, &visitor).await {
                    crate::Access::Allowed => {
                        restart_at = None;
                    }
                    crate::Access::Replaced => {
                        if restart_at.is_none() {
                            let delay = cfg.ws_restart_spread.mul_f64(rand::random());
                            if delay.is_zero() {
                                tracing::info!(
                                    target: "ruum::gateway",
                                    "an open WebSocket closed after a new release"
                                );
                                break (Some(CLOSE_RESTART), false);
                            }
                            restart_at = Some(tokio::time::Instant::now() + delay);
                        }
                    }
                    crate::Access::Denied | crate::Access::Unavailable => {
                        tracing::info!(target: "ruum::gateway", "an open WebSocket lost its access");
                        break (Some(CLOSE_POLICY), false);
                    }
                }
            }
        }
    };
    up.abort();
    if close.is_some() && !down.is_finished() {
        let _ = close_tx.send(close);
        if tokio::time::timeout(CLOSE_GRACE, &mut down).await.is_err() {
            tracing::info!(target: "ruum::gateway", "a WebSocket visitor did not take the close");
        }
    } else if wait_down && !down.is_finished() {
        let _ = tokio::time::timeout(CLOSE_GRACE, &mut down).await;
    }
    // An aborted copy drops its halves, and so both connections (a finished one did already).
    down.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proof_of_a_trace_goes_to_one_browser_only() {
        let h = |pairs: &[(&'static str, &'static str)]| {
            let mut out = HeaderMap::new();
            for (n, v) in pairs {
                out.append(HeaderName::from_static(n), HeaderValue::from_static(v));
            }
            out
        };
        for (site, mode, dest, goes) in [
            ("same-origin", "cors", "empty", true),
            ("none", "navigate", "document", true),
            ("cross-site", "navigate", "document", true),
            ("cross-site", "navigate", "iframe", false),
            ("none", "no-cors", "image", false),
            ("cross-site", "no-cors", "image", false),
            ("same-site", "cors", "empty", false),
        ] {
            let asked = h(&[
                ("sec-fetch-site", site),
                ("sec-fetch-mode", mode),
                ("sec-fetch-dest", dest),
            ]);
            assert_eq!(own_origin_asked(&asked), goes, "{site} {mode} {dest}");
        }
        assert!(!own_origin_asked(&HeaderMap::new()));
        // What the app says, and what the browser gets with a proof (`None`: no proof).
        type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a [&'a str]>);
        let cases: [Case; 9] = [
            (&[("cache-control", "no-store")], Some(&["no-store"])),
            (
                &[("cache-control", "Private, max-age=60")],
                Some(&["Private, max-age=60"]),
            ),
            (
                &[("cache-control", "no-cache")],
                Some(&["no-cache", "private"]),
            ),
            (&[], Some(&["private"])),
            (
                &[("last-modified", "Thu, 01 Jan 2026 00:00:00 GMT")],
                Some(&["private"]),
            ),
            (
                &[("cache-control", "private=\"set-cookie\"")],
                Some(&["private=\"set-cookie\"", "private"]),
            ),
            (&[("cache-control", "Public, max-age=60")], None),
            (
                &[
                    ("cache-control", "no-cache"),
                    ("cache-control", "s-maxage=5"),
                ],
                None,
            ),
            (&[("expires", "Thu, 01 Jan 2099 00:00:00 GMT")], None),
        ];
        for (app, want) in cases {
            let mut answer = HeaderMap::new();
            for (n, v) in app {
                answer.append(
                    HeaderName::from_bytes(n.as_bytes()).unwrap(),
                    HeaderValue::from_str(v).unwrap(),
                );
            }
            let before = answer.clone();
            assert_eq!(
                kept_from_shared_caches(&mut answer),
                want.is_some(),
                "{app:?}"
            );
            match want {
                Some(want) => {
                    let got: Vec<_> = answer.get_all("cache-control").iter().collect();
                    assert_eq!(got, want.to_vec(), "{app:?}");
                }
                None => assert_eq!(answer, before),
            }
        }
    }

    #[test]
    fn frame_borders_are_followed() {
        let mut t = FrameTracker::default();
        assert!(t.at_border());
        // A short unmasked text frame, fed byte by byte.
        for b in [0x81u8, 0x03, b'a', b'b'] {
            t.feed(&[b]);
            assert!(!t.at_border());
        }
        t.feed(b"c");
        assert!(t.at_border());
        // A 126 frame (300 bytes) and a masked empty frame in one write.
        let mut data = vec![0x82u8, 126, 0x01, 0x2c];
        data.extend(std::iter::repeat_n(7u8, 300));
        data.extend([0x89u8, 0x80, 1, 2, 3, 4]);
        t.feed(&data[..10]);
        assert!(!t.at_border());
        t.feed(&data[10..]);
        assert!(t.at_border());
        // A 127 frame head split in the middle of its length.
        let mut big = vec![0x82u8, 127, 0, 0, 0, 0];
        t.feed(&big);
        assert!(!t.at_border());
        big = vec![0, 0, 0, 2, 9, 9];
        t.feed(&big);
        assert!(t.at_border());
    }

    #[test]
    fn only_data_frames_are_data() {
        let mut t = FrameTracker::default();
        // A ping, a pong and a close, masked and not, whole and byte by byte.
        let control = [
            0x89u8, 0x02, b'h', b'i', 0x8a, 0x82, 1, 2, 3, 4, 5, 6, 0x88, 0x02, 0x03, 0xe8,
        ];
        assert!(!t.feed(&control));
        assert!(control.iter().all(|b| !t.feed(&[*b])));
        // Text, a continuation and binary; also each later part of one.
        for op in [0x81u8, 0x00, 0x82] {
            assert!(t.feed(&[op, 0x02, b'x']));
            assert!(t.feed(b"y"));
            assert!(!t.feed(&control[..4]));
        }
        assert!(t.feed(&[control.as_slice(), &[0x81, 0x00]].concat()));
        assert!(t.at_border());
    }

    #[test]
    fn close_frames_are_tracked_and_close_codes_match_rfc() {
        for (frame, code) in [
            (CLOSE_IDLE, 1001u16),
            (CLOSE_POLICY, 1008u16),
            (CLOSE_RESTART, 1012u16),
        ] {
            assert_eq!(frame[0], 0x88);
            assert_eq!(frame[1], 0x02);
            assert_eq!(u16::from_be_bytes([frame[2], frame[3]]), code);
        }

        // Data and ping/pong frames never count as a close frame.
        let mut t = FrameTracker::default();
        assert!(t.at_border() && !t.saw_close());
        t.feed(&[0x81, 0x02, b'h', b'i', 0x89, 0x00, 0x8a, 0x00]);
        assert!(t.at_border() && !t.saw_close());

        // An empty close frame sets saw_close and stays at a border.
        t.feed(&[0x88, 0x00]);
        assert!(t.at_border() && t.saw_close());

        // A close frame with a code, fed byte by byte.
        let mut t = FrameTracker::default();
        for b in [0x88u8, 0x02, 0x03] {
            t.feed(&[b]);
            assert!(!t.at_border());
        }
        t.feed(&[0xE8]);
        assert!(t.at_border() && t.saw_close());

        // A truncated close frame is not at a border.
        let mut t = FrameTracker::default();
        t.feed(&[0x88, 0x02, 0x03]);
        assert!(!t.at_border());
    }

    #[tokio::test(start_paused = true)]
    async fn short_answer_costs_no_recheck_and_long_answer_stops_on_denial() {
        use crate::Config;
        use crate::core_api::{CoreApi, CoreError, CoreResult};
        use crate::host::{MemoryHostLookup, Resolved};
        use crate::static_files::NoSiteFiles;
        use crate::token::UserTokenSigner;
        use ruum_core::identity::app_sign_in::AppEnv;
        use ruum_core::identity::app_sign_in::wire::{
            AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest,
            PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo,
            SessionRequest,
        };
        use ruum_core::{NodeId, TenantId};
        use std::sync::Mutex;
        use std::sync::atomic::AtomicUsize;

        struct StubCore {
            deployments: AtomicUsize,
            sessions: AtomicUsize,
            allowed: Mutex<bool>,
            fail: Mutex<bool>,
        }

        #[async_trait::async_trait]
        impl CoreApi for StubCore {
            async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
                self.deployments.fetch_add(1, Ordering::SeqCst);
                if *self.fail.lock().unwrap() {
                    return Err(CoreError("core down".into()));
                }
                Ok(Some(DeploymentInfo {
                    environment: AppEnv::Live,
                    access: "platform".into(),
                    public_approved: false,
                    public_role: None,
                    serving: true,
                    sandbox: true,
                    telemetry_mode: "privacy".into(),
                    report_widget_enabled: false,
                    report_widget_position: "bottom_right".into(),
                }))
            }
            async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
                Ok(None)
            }
            async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
                self.sessions.fetch_add(1, Ordering::SeqCst);
                if *self.fail.lock().unwrap() {
                    return Err(CoreError("core down".into()));
                }
                let ok = *self.allowed.lock().unwrap();
                Ok(Some(SessionInfo {
                    sub: "pairwise:p1".into(),
                    allowed: ok,
                    roles: if ok { vec!["member".into()] } else { vec![] },
                    admitted: ok,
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

        let hosts = Arc::new(MemoryHostLookup::default());
        let core = Arc::new(StubCore {
            deployments: AtomicUsize::new(0),
            sessions: AtomicUsize::new(0),
            allowed: Mutex::new(true),
            fail: Mutex::new(false),
        });
        let gw = Arc::new(Gateway::new(
            Config {
                apps_domain: "ruumapps.localhost".into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts.clone(),
            core.clone(),
            UserTokenSigner::generate("https://ruum.localhost"),
            Arc::new(NoSiteFiles),
        ));
        let (tenant_id, app_id, d1, d2) =
            (TenantId::new(), NodeId::new(), Uuid::now_v7(), Uuid::now_v7());
        let app_host =
            crate::host::parse("garden.acme.ruumapps.localhost", "ruumapps.localhost").unwrap();
        hosts.set(
            app_host.clone(),
            Resolved {
                tenant_id,
                app_id,
                deployment_id: d1,
            },
        );
        let site = crate::site_of(&gw, "garden.acme.ruumapps.localhost", &Method::GET)
            .await
            .unwrap();
        gw.drop_all();
        let before_d = core.deployments.load(Ordering::SeqCst);
        let before_s = core.sessions.load(Ordering::SeqCst);
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_static("__Host-ruum_app=s"));
        let visitor = Visitor::User {
            info: SessionInfo {
                sub: "pairwise:p1".into(),
                allowed: true,
                roles: vec!["member".into()],
                admitted: true,
                session_id: None,
            },
            session: "s".into(),
        };

        // A short answer ends before `answer_recheck_after` and costs no recheck.
        let started = tokio::time::Instant::now();
        let short = rechecked(
            Body::from("ok"),
            gw.clone(),
            site.clone(),
            headers.clone(),
            visitor.clone(),
            started,
        );
        let bytes = axum::body::to_bytes(short, 1024).await.unwrap();
        assert_eq!(&bytes[..], b"ok");
        assert_eq!(core.deployments.load(Ordering::SeqCst), before_d);
        assert_eq!(core.sessions.load(Ordering::SeqCst), before_s);

        // A long answer survives a publish (`Access::Replaced`) and stops on denial.
        let drip = || {
            Body::from_stream(futures::stream::unfold(0u32, |n| async move {
                if n > 0 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from(format!("c{n}"))),
                    n + 1,
                ))
            }))
        };
        let started = tokio::time::Instant::now();
        let mut stream = rechecked(
            drip(),
            gw.clone(),
            site.clone(),
            headers.clone(),
            visitor.clone(),
            started,
        )
        .into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), bytes::Bytes::from("c0"));
        // Publish a new deployment: the long answer must keep flowing past `answer_recheck_after`.
        hosts.set(
            app_host,
            Resolved {
                tenant_id,
                app_id,
                deployment_id: d2,
            },
        );
        gw.drop_all();
        for i in 1..=6u32 {
            assert_eq!(
                stream.next().await.unwrap().unwrap(),
                bytes::Bytes::from(format!("c{i}"))
            );
        }
        assert!(core.sessions.load(Ordering::SeqCst) > before_s);
        // Revoke access: the stream ends on the next recheck.
        *core.allowed.lock().unwrap() = false;
        gw.drop_all();
        assert!(stream.next().await.unwrap().is_err());

        // Core failure during recheck fails closed (safe side for design-longrun open point 1).
        *core.allowed.lock().unwrap() = true;
        *core.fail.lock().unwrap() = true;
        gw.drop_all();
        let started = tokio::time::Instant::now();
        let mut quiet = rechecked(
            Body::from_stream(futures::stream::pending::<Result<bytes::Bytes, std::io::Error>>()),
            gw.clone(),
            site,
            headers,
            visitor,
            started,
        )
        .into_data_stream();
        assert!(quiet.next().await.unwrap().is_err());
    }

    #[test]
    fn events_are_read_by_line_only_when_they_can_be() {
        let read = |pairs: &[(&str, &str)]| event_lines(&map(pairs)).is_some();
        assert!(read(&[(
            "Content-Type",
            "Text/Event-Stream; charset=utf-8"
        )]));
        assert!(read(&[
            ("Content-Type", "text/event-stream"),
            ("Content-Encoding", "identity")
        ]));
        assert!(!read(&[
            ("Content-Type", "text/event-stream"),
            ("Content-Encoding", "gzip")
        ]));
        assert!(!read(&[("Content-Type", "text/plain")]));
        assert!(!read(&[]));
    }

    #[test]
    fn websocket_upgrades_are_recognized_narrowly() {
        let h = map(&[
            ("Upgrade", "websocket"),
            ("Connection", "keep-alive, Upgrade"),
        ]);
        assert!(is_websocket_upgrade(&Method::GET, &h));
        assert!(!is_websocket_upgrade(&Method::POST, &h));
        let h2c = map(&[("Upgrade", "h2c"), ("Connection", "Upgrade")]);
        assert!(!is_websocket_upgrade(&Method::GET, &h2c));
        let no_conn = map(&[("Upgrade", "websocket")]);
        assert!(!is_websocket_upgrade(&Method::GET, &no_conn));
        // The cleaning still drops both for every request; send adds them back only here.
        let out = clean_request(&h, false);
        assert!(out.get("upgrade").is_none() && out.get("connection").is_none());
    }

    #[test]
    fn a_websocket_needs_the_apps_own_origin() {
        let user = Visitor::Anonymous { roles: Vec::new() };
        let agent = Visitor::Agent {
            sub: "pairwise:a".into(),
            on_behalf_of: "pairwise:b".into(),
        };
        let host = "garden.acme.ruumapps.net";
        let ok = map(&[("Origin", "https://garden.acme.ruumapps.net")]);
        assert!(websocket_origin_ok(&ok, host, &user));
        for bad in [
            "https://evil.example",
            "http://garden.acme.ruumapps.net",
            "https://garden.acme.ruumapps.net.evil.example",
            "https://orchard.acme.ruumapps.net",
            "null",
        ] {
            assert!(
                !websocket_origin_ok(&map(&[("Origin", bad)]), host, &user),
                "{bad}"
            );
            assert!(
                !websocket_origin_ok(&map(&[("Origin", bad)]), host, &agent),
                "{bad}"
            );
        }
        assert!(!websocket_origin_ok(&HeaderMap::new(), host, &user));
        assert!(websocket_origin_ok(&HeaderMap::new(), host, &agent));
        let two = map(&[
            ("Origin", "https://garden.acme.ruumapps.net"),
            ("Origin", "https://evil.example"),
        ]);
        assert!(!websocket_origin_ok(&two, host, &user));
    }

    fn map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (n, v) in pairs {
            h.append(
                HeaderName::from_bytes(n.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn requests_lose_ruum_forwarding_trace_and_hop_headers() {
        let h = map(&[
            ("Ruum-User", "x"),
            ("ruum_user", "x"),
            ("RUUM-Anything", "x"),
            ("X-Forwarded-For", "203.0.113.7"),
            ("x-forwarded-anything", "x"),
            ("Forwarded", "for=x"),
            ("X-Real-IP", "x"),
            ("tracestate", "x"),
            ("baggage", "x"),
            (
                "traceparent",
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            ),
            ("Keep-Alive", "timeout=5"),
            ("TE", "trailers"),
            ("Proxy-Authorization", "x"),
            ("Connection", "close, X-Drop-Me"),
            ("X-Drop-Me", "x"),
            ("X-Keep", "kept"),
            ("Authorization", "Basic abc"),
            ("Host", "garden.acme.ruumapps.localhost"),
        ]);
        let out = clean_request(&h, false);
        let mut names: Vec<&str> = out.keys().map(|k| k.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["authorization", "x-keep"], "{names:?}");
        let out = clean_request(&h, true);
        assert!(out.get("authorization").is_none());
        let mut out = clean_request(&h, true);
        add_gateway_headers(&mut out, "tok", Uuid::now_v7(), &new_traceparent().0);
        assert_eq!(out.get_all("ruum-user").iter().count(), 1);
        assert_eq!(out.get_all("traceparent").iter().count(), 1);
        assert_ne!(
            out.get("traceparent").unwrap(),
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
        );
    }

    #[test]
    fn the_gateways_cookies_are_removed_by_name_rules() {
        let h = map(&[
            ("Cookie", "__Host-ruum_app=s; theme=dark"),
            ("Cookie", "__Secure-ruum_app=x; sid=abc; RUUM_VISIT=y"),
            (
                "Cookie",
                "__host-Ruum_Visit=z; lang=et; ruum_app=w; __Secure-RUUM_visit=v; ;",
            ),
        ]);
        let out = clean_request(&h, false);
        let c: Vec<&str> = out
            .get_all("cookie")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(c, vec!["theme=dark; sid=abc; lang=et"]);
        assert_eq!(gateway_cookie(&h, "__Host-ruum_app").as_deref(), Some("s"));
        assert_eq!(gateway_cookie(&h, "__Host-ruum_visit"), None);
        for n in [
            "__Host-ruum_app",
            "ruum_app",
            "RUUM_X",
            "__SECURE-ruumish",
            "__host-RUUM",
        ] {
            assert!(gateway_cookie_name(n.as_bytes()), "{n}");
        }
        for n in ["theme", "__Host-app", "xruum", "__Host-"] {
            assert!(!gateway_cookie_name(n.as_bytes()), "{n}");
        }
        assert_eq!(app_cookie_header(&map(&[("Cookie", "ruum_app=1")])), None);
    }

    #[test]
    fn an_apps_set_cookie_for_ruum_names_is_dropped() {
        for bad in [
            "ruum_app=1; Path=/",
            "__Host-ruum_app=1; Path=/; Secure",
            "RUUM_session=1",
            "Ruumish=1",
            "__host-RUUM_visit=1",
            "__Secure-ruum=1",
            "=ruum_app=x",
            "ruum_app_x",
            "t6bad8",
            " =x",
        ] {
            assert!(!app_set_cookie_allowed(bad.as_bytes()), "{bad}");
        }
        for ok in [
            "theme=1; Path=/",
            "cart=2; HttpOnly",
            "__Host-app=1; Secure; Path=/",
        ] {
            assert!(app_set_cookie_allowed(ok.as_bytes()), "{ok}");
        }
    }

    /// A header of raw bytes.
    fn bytes(name: &'static str, values: &[&[u8]]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(name, HeaderValue::from_bytes(v).unwrap());
        }
        h
    }

    #[test]
    fn a_cookie_that_is_not_ascii_hides_no_other_cookie() {
        let name: &[u8] = "nimi=Jüri".as_bytes();
        for h in [
            bytes(
                "cookie",
                &[&[name, b"; __Host-ruum_app=s; a=\xff"].concat()],
            ),
            bytes("cookie", &[name, b"__Host-ruum_app=s", b"a=\xff"]),
        ] {
            assert_eq!(gateway_cookie(&h, "__Host-ruum_app").as_deref(), Some("s"));
            let out = clean_request(&h, false);
            let all: Vec<_> = out.get_all("cookie").iter().collect();
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].as_bytes(), [name, b"; a=\xff"].concat());
        }
        // The app may set such a cookie too, but never one with the gateway's name.
        let h = bytes(
            "set-cookie",
            &[
                name,
                b"n\xc3\xa4=1",
                b"__Host-ruum_app=\xc3\xa4",
                b" ruum_x=\xff",
            ],
        );
        let out = clean_response(&h, Frame::Live, "https://ruum.localhost");
        let kept: Vec<_> = out.get_all("set-cookie").iter().collect();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].as_bytes(), name);
    }

    #[test]
    fn no_bytes_around_a_gateway_cookie_let_it_pass() {
        // Every byte that a header value may have, before and after the cookie's pair.
        for b in (0u8..=255).filter(|b| HeaderValue::from_bytes(&[*b]).is_ok()) {
            // A `;` ends the pair; the rest would be another cookie, without a name.
            let in_name = if b == b';' { b'x' } else { b };
            let around: &[&[u8]] = &[
                &[b"a=", &[b][..], b"; __Host-ruum_app=secret; b=", &[b]].concat(),
                &[&[b][..], b";__Secure-ruum_app=secret;", &[b]].concat(),
                &[b"RUUM_app=secret", &[b][..]].concat(),
                &[b"x=1; \t ruum_", &[in_name][..], b"=secret"].concat(),
            ];
            for v in around {
                let kept = app_cookie_header(&bytes("cookie", &[v]));
                let kept = kept.as_ref().map(HeaderValue::as_bytes).unwrap_or_default();
                assert!(
                    !kept.windows(6).any(|w| w == b"secret"),
                    "{}",
                    v.escape_ascii()
                );
            }
        }
    }

    #[test]
    fn an_app_cannot_clear_the_gateways_cookies_or_widen_a_worker() {
        let clean = |values: &[&str]| {
            let mut h = HeaderMap::new();
            for v in values {
                h.append("clear-site-data", v.parse().unwrap());
            }
            clean_response(&h, Frame::Live, "https://ruum.localhost")
                .get("clear-site-data")
                .map(|v| v.to_str().unwrap().to_string())
        };
        for gone in [
            &["\"cookies\""][..],
            &["\"*\""],
            &["\"Cookies\", *"],
            &["\"cookies\"", "\"*\""],
            &["\"executionContexts\""],
        ] {
            assert_eq!(clean(gone), None, "{gone:?}");
        }
        assert_eq!(
            clean(&["\"cache\",\"cookies\"", " \"storage\" "]).as_deref(),
            Some("\"cache\", \"storage\"")
        );
        let h = map(&[("Service-Worker-Allowed", "/"), ("X-Keep", "1")]);
        let out = clean_response(&h, Frame::Live, "https://ruum.localhost");
        assert!(out.get("service-worker-allowed").is_none());
        assert_eq!(out.get("x-keep").unwrap(), "1");
    }

    #[test]
    fn frame_ancestors_follow_the_environment() {
        let mut h = HeaderMap::new();
        security_headers(&mut h, Frame::Live, "https://ruum.localhost");
        assert_eq!(
            h.get("content-security-policy").unwrap(),
            "frame-ancestors 'none'"
        );
        assert_eq!(h.get("x-content-type-options").unwrap(), "nosniff");
        assert!(h.get("strict-transport-security").is_some());
        assert!(h.get("referrer-policy").is_some());
        let mut h = map(&[(
            "Content-Security-Policy",
            "frame-ancestors https://partner.example",
        )]);
        security_headers(&mut h, Frame::Live, "https://ruum.localhost");
        let v: Vec<_> = h.get_all("content-security-policy").iter().collect();
        assert_eq!(v, vec!["frame-ancestors https://partner.example"]);
        let mut h = map(&[(
            "Content-Security-Policy",
            "default-src 'self'; frame-ancestors https://partner.example",
        )]);
        security_headers(&mut h, Frame::Preview, "https://ruum.localhost/");
        let v: Vec<_> = h
            .get_all("content-security-policy")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        assert_eq!(
            v,
            vec![
                "default-src 'self'",
                "frame-ancestors https://ruum.localhost"
            ]
        );
    }

    #[test]
    fn responses_lose_hop_headers_and_ruum_cookies() {
        let h = map(&[
            ("Set-Cookie", "ruum_app=1"),
            ("Set-Cookie", "theme=dark"),
            ("Connection", "close, X-Hop"),
            ("X-Hop", "1"),
            ("Transfer-Encoding", "chunked"),
            ("Content-Type", "text/plain"),
        ]);
        let out = clean_response(&h, Frame::Live, "https://ruum.localhost");
        let sc: Vec<_> = out.get_all("set-cookie").iter().collect();
        assert_eq!(sc, vec!["theme=dark"]);
        assert!(out.get("x-hop").is_none() && out.get("transfer-encoding").is_none());
        assert_eq!(out.get("content-type").unwrap(), "text/plain");
    }

    #[test]
    fn traceparents_are_well_formed() {
        let (tp, id) = new_traceparent();
        let parts: Vec<&str> = tp.split('-').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(
            (parts[0], parts[1].len(), parts[2].len(), parts[3]),
            ("00", 32, 16, "01")
        );
        assert_eq!(parts[1], id);
        assert_ne!(new_traceparent().1, id);
    }

    /// Backlog T-101: only safe, idempotent methods without a body (and never upgrades or methods
    /// with side effects) may be tried once more on a fresh connection.
    #[test]
    fn only_safe_idempotent_bodyless_requests_may_retry_a_closed_connection() {
        for safe in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(may_retry_closed(&safe, false, false), "{safe}");
            assert!(!may_retry_closed(&safe, true, false), "{safe} with body");
            assert!(!may_retry_closed(&safe, false, true), "{safe} upgrade");
        }
        let custom = Method::from_bytes(b"PURGE").unwrap();
        for side_effect in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::CONNECT,
            custom,
        ] {
            assert!(
                !may_retry_closed(&side_effect, false, false),
                "{side_effect}"
            );
            assert!(
                !may_retry_closed(&side_effect, true, false),
                "{side_effect}"
            );
        }
    }
}
