//! The internal gateway for app-to-app calls at `http://<binding>.<api>.ruum.internal` (cards
//! B-3b and G-3; `docs/STEP3.md` "Apps calling apps", `docs/DESIGN.md` section 9.10).
//!
//! Every request to `<binding>.<api>.<internal_host>`:
//! 1. Authenticates the caller with its workload or delegated token and `CallerNetwork`
//!    (`crate::api::authenticate`).
//! 2. Asks the core (`POST /internal/runtime/v1/call`) to verify the active API binding, the
//!    called app's live manifest and SpiceDB `app_api_scope#call` tuples, any delegation chain
//!    (at most 3 hops), and the called app's sandbox upstream, and to record the call in the
//!    called app's telemetry attributed to the calling app.
//! 3. Strips `Authorization`, every `ruum-*`/`ruum_*` header, `X-Forwarded-*`, `Forwarded`,
//!    `X-Real-IP`, `Cookie`, `Host`, hop-by-hop headers and headers named in `Connection`.
//! 4. Signs a fresh short-lived (`60 s`) `Ruum-User` JWT (`actor: app`, `sub: app:<principal>`,
//!    `api`, `scopes`, and optional pairwise `on_behalf_of` + `chain`) with the platform user
//!    token key and attaches `Ruum-User`, `Ruum-Request-Id`, and `traceparent`.
//! 5. Forwards the request directly to the called app's resolved upstream (no redirects, no
//!    proxy from the environment) and returns the cleaned response.

use crate::RuntimeApi;
use crate::api::{self, ApiError};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use ruum_core::NodeId;
use ruum_core::apps::runtime_api::wire::{ApiCallAnswer, ApiCallQuery};
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use uuid::Uuid;

/// Maximum request body size forwarded through the internal gateway (10 MiB).
pub const MAX_CALL_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Lifetime of the short-lived `Ruum-User` token attached to internal gateway calls.
pub const USER_TOKEN_SECONDS: i64 = 60;
/// Timeout waiting for the called app's response headers.
const UPSTREAM_FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(30);

/// Hop-by-hop headers (RFC 9110 section 7.6.1 plus legacy `Proxy-Connection`).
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

/// Fixed test upstreams keyed by target app node ID (used by T-6 acceptance tests before a
/// real sandbox driver is wired, matching `ruum-gateway`'s `TestUpstreams`). Never populated
/// from request headers or app input.
#[derive(Default)]
pub struct TestUpstreams {
    inner: RwLock<HashMap<NodeId, String>>,
}

impl TestUpstreams {
    pub fn set(&self, app: NodeId, url: impl Into<String>) {
        let mut m = self.inner.write().unwrap_or_else(|e| e.into_inner());
        m.insert(app, url.into().trim_end_matches('/').to_string());
    }

    pub fn get(&self, app: NodeId) -> Option<String> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&app)
            .cloned()
    }

    pub fn remove(&self, app: NodeId) {
        self.inner
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&app);
    }
}

/// Builds the HTTP client used to reach called apps' upstreams: no redirects, no environment
/// proxy (`HTTP_PROXY`/`ALL_PROXY`).
pub fn upstream_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(30))
        .build()
        .expect("an internal gateway HTTP client builds")
}

/// Normalizes a `Host` header value: trims an optional numeric `:port` and trailing `.`, lower
/// case.
pub(crate) fn normalize_host(raw: &str) -> String {
    let without_port = raw.rsplit_once(':').map_or(raw, |(n, p)| {
        if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
            n
        } else {
            raw
        }
    });
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Parses `<binding>.<api>.<internal_host>` into `(binding, api)`.
///
/// Accepts exactly two valid binding/API labels before `.<internal_host>`. Everything else
/// (including `ruum.internal`, single-label subdomains, extra labels, or invalid characters)
/// returns `None`.
pub fn parse_internal_host(host: &str, internal_host: &str) -> Option<(String, String)> {
    let normalized = normalize_host(host);
    let prefix = normalized.strip_suffix(internal_host)?.strip_suffix('.')?;
    let (binding, api) = prefix.split_once('.')?;
    if api.contains('.') {
        return None;
    }
    if !crate::token::valid_binding_name(binding) || !crate::token::valid_binding_name(api) {
        return None;
    }
    Some((binding.to_string(), api.to_string()))
}

fn dropped_request_header(name: &str) -> bool {
    name == "authorization"
        || name.starts_with("ruum-")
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
                | "content-length"
        )
        || HOP_BY_HOP.contains(&name)
}

/// Removes caller credentials, spoofable platform headers, and hop-by-hop headers before
/// forwarding an app-to-app request to the called app.
pub fn clean_request_headers(headers: &HeaderMap) -> HeaderMap {
    let listed: Vec<String> = headers
        .get_all(header::CONNECTION)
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
        out.append(name.clone(), value.clone());
    }
    out
}

fn clean_response_headers(headers: &HeaderMap) -> HeaderMap {
    let listed: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n) || listed.iter().any(|l| l == n) || n == "content-length" {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Propagates the W3C trace ID of a valid incoming `traceparent` with a fresh span ID, or starts
/// a fresh trace if absent or malformed.
pub fn next_traceparent(headers: &HeaderMap) -> String {
    let inherited_trace = headers
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            let mut parts = raw.trim().split('-');
            let (Some(ver), Some(trace), Some(span), Some(flags), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                return None;
            };
            let ok = ver == "00"
                && trace.len() == 32
                && span.len() == 16
                && flags.len() == 2
                && is_lower_hex(trace)
                && is_lower_hex(span)
                && is_lower_hex(flags)
                && trace.bytes().any(|b| b != b'0')
                && span.bytes().any(|b| b != b'0');
            ok.then_some(trace.to_string())
        });
    let mut rnd = ruum_core::identity::secret::random_bytes();
    while rnd[..16].iter().all(|b| *b == 0) || rnd[16..24].iter().all(|b| *b == 0) {
        rnd = ruum_core::identity::secret::random_bytes();
    }
    let trace_id = inherited_trace.unwrap_or_else(|| bytes_to_hex(&rnd[..16]));
    let span_id = bytes_to_hex(&rnd[16..24]);
    format!("00-{trace_id}-{span_id}-01")
}

fn is_empty_slice(s: &[String]) -> bool {
    s.is_empty()
}

#[derive(Serialize)]
struct AppUserClaims<'a> {
    iss: &'a str,
    aud: String,
    typ: &'static str,
    env: &'static str,
    sub: String,
    tenant: &'a str,
    roles: Vec<String>,
    node_roles: serde_json::Map<String, serde_json::Value>,
    actor: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_behalf_of: Option<&'a str>,
    api: &'a str,
    scopes: &'a [String],
    #[serde(skip_serializing_if = "is_empty_slice")]
    chain: &'a [String],
    iat: i64,
    exp: i64,
    jti: String,
}

/// Handles one app-to-app call to `http://<binding>.<api>.<internal_host><path>`.
pub async fn handle(rt: Arc<RuntimeApi>, binding: String, api: String, req: Request) -> Response {
    match handle_inner(rt, binding, api, req).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

async fn handle_inner(
    rt: Arc<RuntimeApi>,
    binding: String,
    api: String,
    req: Request,
) -> Result<Response, ApiError> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
        .ok_or_else(|| api::refused("missing peer address"))?;
    let (parts, body) = req.into_parts();
    let a = api::authenticate(&rt, &parts.headers, peer, true).await?;

    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    if !path_and_query.starts_with('/') || path_and_query.starts_with("//") {
        return Err(api::bad_request(
            "the request target must be a relative path",
        ));
    }

    if api::content_length_over(&parts.headers, MAX_CALL_BODY_BYTES) {
        return Err(api::too_large(MAX_CALL_BODY_BYTES));
    }

    let answer = rt
        .core
        .call_api(
            &a.token,
            &ApiCallQuery {
                caller: a.caller.clone(),
                binding: binding.clone(),
                api: api.clone(),
                delegation: a.delegation(),
            },
        )
        .await
        .map_err(api::core_failed)?;

    let (target_app_id, tenant_slug, resolved_api, scopes, on_behalf_of, chain, upstream_url) =
        match answer {
            ApiCallAnswer::Allowed {
                target_app_id,
                tenant_slug,
                api,
                scopes,
                on_behalf_of,
                chain,
                upstream_url,
                ..
            } => (
                target_app_id,
                tenant_slug,
                api,
                scopes,
                on_behalf_of,
                chain,
                upstream_url,
            ),
            ApiCallAnswer::Denied => {
                return Err(api::denied("the app may not call this bound API"));
            }
            ApiCallAnswer::Gone => {
                return Err(api::refused("the principal no longer serves"));
            }
            ApiCallAnswer::Starting => {
                let mut e = ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "the called app is starting; try again",
                );
                e.retry_after = Some(2);
                return Err(e);
            }
            ApiCallAnswer::OverLimit => {
                let mut e = ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "the called app is busy; try again",
                );
                e.retry_after = Some(2);
                return Err(e);
            }
            ApiCallAnswer::NotRunning => {
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "unavailable",
                    "the called app is not running",
                ));
            }
        };

    let Some(base_upstream) = rt.upstreams.get(target_app_id).or(upstream_url) else {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            "the called app has no running upstream",
        ));
    };

    let Some(signer) = &rt.user_signer else {
        tracing::error!(
            target: "ruum::runtime_api",
            "internal gateway refused call: no user token signing key configured"
        );
        return Err(api::unavailable());
    };

    let now = ruum_core::now().unix_timestamp();
    let claims = AppUserClaims {
        iss: &rt.config.issuer,
        aud: format!("app:{}", target_app_id.0),
        typ: "app_user",
        env: "live",
        sub: format!("app:{}", a.caller.principal),
        tenant: &tenant_slug,
        roles: Vec::new(),
        node_roles: serde_json::Map::new(),
        actor: "app",
        on_behalf_of: on_behalf_of.as_deref(),
        api: &resolved_api,
        scopes: &scopes,
        chain: &chain,
        iat: now,
        exp: now + USER_TOKEN_SECONDS,
        jti: Uuid::now_v7().to_string(),
    };
    let user_token = signer.sign(&claims).map_err(|e| {
        tracing::error!(target: "ruum::runtime_api", error = %e, "failed to sign internal Ruum-User token");
        api::unavailable()
    })?;

    let req_bytes =
        api::capped_body(body, MAX_CALL_BODY_BYTES, rt.config.caps.body_timeout).await?;
    let traceparent = next_traceparent(&parts.headers);
    let request_id = Uuid::now_v7();

    let mut out_headers = clean_request_headers(&parts.headers);
    if let Ok(v) = HeaderValue::from_str(&user_token) {
        out_headers.insert(HeaderName::from_static("ruum-user"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&request_id.to_string()) {
        out_headers.insert(HeaderName::from_static("ruum-request-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&traceparent) {
        out_headers.insert(HeaderName::from_static("traceparent"), v);
    }

    let target_url = format!("{}{}", base_upstream.trim_end_matches('/'), path_and_query);
    let mut upstream_req = rt
        .upstream_http
        .request(parts.method, target_url)
        .headers(out_headers);
    if !req_bytes.is_empty() {
        upstream_req = upstream_req.body(req_bytes);
    }

    let up = match tokio::time::timeout(UPSTREAM_FIRST_BYTE_TIMEOUT, upstream_req.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) if e.is_timeout() => {
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "unavailable",
                "the called app timed out",
            ));
        }
        Ok(Err(e)) => {
            tracing::warn!(
                target: "ruum::runtime_api",
                tenant = %a.caller.tenant_id,
                caller_app = %a.caller.app_id,
                target_app = %target_app_id,
                error = %e.without_url(),
                "internal gateway upstream call failed"
            );
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "the called app did not answer",
            ));
        }
        Err(_) => {
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "unavailable",
                "the called app timed out",
            ));
        }
    };

    let status = up.status();
    let resp_headers = clean_response_headers(up.headers());
    let stream = up
        .bytes_stream()
        .map(|chunk| chunk.map_err(|e| std::io::Error::other(e.without_url())));
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    *resp.headers_mut() = resp_headers;

    tracing::info!(
        target: "ruum::runtime_api",
        tenant = %a.caller.tenant_id,
        caller_app = %a.caller.app_id,
        caller_principal = %a.caller.principal,
        target_app = %target_app_id,
        api = %resolved_api,
        status = status.as_u16(),
        request_id = %request_id,
        "internal gateway forwarded app API call"
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_internal_hosts_only() {
        assert_eq!(
            parse_internal_host("orders.api.ruum.internal", "ruum.internal"),
            Some(("orders".into(), "api".into()))
        );
        assert_eq!(
            parse_internal_host("Orders.API.Ruum.Internal:8080", "ruum.internal"),
            Some(("orders".into(), "api".into()))
        );
        assert_eq!(
            parse_internal_host("billing_v2.v1_api.ruum.internal.", "ruum.internal"),
            Some(("billing_v2".into(), "v1_api".into()))
        );
        for bad in [
            "ruum.internal",
            "orders.ruum.internal",
            "a.b.c.ruum.internal",
            "orders.api.other.internal",
            "1orders.api.ruum.internal",
            "orders.api-bad.ruum.internal",
            ".api.ruum.internal",
            "orders..ruum.internal",
        ] {
            assert_eq!(
                parse_internal_host(bad, "ruum.internal"),
                None,
                "expected None for {bad}"
            );
        }
    }

    #[test]
    fn clean_request_strips_authorization_and_platform_headers() {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret-workload-jwt"),
        );
        h.insert(
            HeaderName::from_static("ruum-user"),
            HeaderValue::from_static("forged"),
        );
        h.insert(
            HeaderName::from_static("ruum_user"),
            HeaderValue::from_static("forged-underscore"),
        );
        h.insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("1.2.3.4"),
        );
        h.insert(header::COOKIE, HeaderValue::from_static("ruum_app=x"));
        h.insert(
            header::CONNECTION,
            HeaderValue::from_static("x-hop-custom, keep-alive"),
        );
        h.insert(
            HeaderName::from_static("x-hop-custom"),
            HeaderValue::from_static("gone"),
        );
        h.insert(
            HeaderName::from_static("x-app-header"),
            HeaderValue::from_static("kept"),
        );

        let cleaned = clean_request_headers(&h);
        assert!(cleaned.get(header::AUTHORIZATION).is_none());
        assert!(cleaned.get("ruum-user").is_none());
        assert!(cleaned.get("ruum_user").is_none());
        assert!(cleaned.get("x-forwarded-for").is_none());
        assert!(cleaned.get(header::COOKIE).is_none());
        assert!(cleaned.get(header::CONNECTION).is_none());
        assert!(cleaned.get("x-hop-custom").is_none());
        assert_eq!(
            cleaned.get("x-app-header").and_then(|v| v.to_str().ok()),
            Some("kept")
        );
    }

    #[test]
    fn traceparent_preserves_valid_trace_and_replaces_span() {
        let mut h = HeaderMap::new();
        let incoming = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        h.insert(
            HeaderName::from_static("traceparent"),
            HeaderValue::from_static(incoming),
        );
        let next = next_traceparent(&h);
        assert!(next.starts_with("00-4bf92f3577b34da6a3ce929d0e0e4736-"));
        assert_ne!(next, incoming);

        // Malformed traceparent gets replaced with a fresh valid one.
        let mut bad = HeaderMap::new();
        bad.insert(
            HeaderName::from_static("traceparent"),
            HeaderValue::from_static("00-00000000000000000000000000000000-00f067aa0ba902b7-01"),
        );
        let fresh = next_traceparent(&bad);
        assert_eq!(fresh.len(), 55);
        assert!(!fresh.starts_with("00-00000000000000000000000000000000-"));
    }
}
