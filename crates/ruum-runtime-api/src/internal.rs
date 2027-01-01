//! The internal gateway for app-to-app calls at `http://<binding>.<api>.ruum.internal` (cards
//! B-3b and G-3; `docs/STEP3.md` "Apps calling apps", `docs/DESIGN.md` section 9.10).
//!
//! Every request to `<binding>.<api>.<internal_host>`:
//! 1. Authenticates the caller with its workload or delegated token and `CallerNetwork`
//!    (`crate::api::authenticate`).
//! 2. Asks the core (`POST /internal/runtime/v1/call`) to verify the active API binding, the
//!    called app's live manifest and SpiceDB `app_api_scope#call` tuples, any delegation chain
//!    (at most 3 hops), the caller's rate (`429`), and the called app's sandbox upstream, to
//!    record the hop in the tenant's audit log (no record, no call; card G-3c), to sign the
//!    call's `Ruum-User`, and to give the call's ticket.
//! 3. Strips `Authorization`, every `ruum-*`/`ruum_*` header, `X-Forwarded-*`, `Forwarded`,
//!    `X-Real-IP`, `Cookie`, `Host`, hop-by-hop headers and headers named in `Connection`.
//! 4. Attaches the core's short-lived (`60 s`) `Ruum-User` JWT (`actor: app`,
//!    `sub: app:<principal>`, `api`, `scopes`, and optional pairwise `on_behalf_of` + `chain`),
//!    `Ruum-Request-Id`, and `traceparent`. The core signs it with the platform user-token key:
//!    this binary, which takes requests from sandbox code, holds no private key (review of
//!    B-3b, required change 3; decision 0006-1).
//! 5. Forwards the request directly to the called app's resolved upstream (no redirects, no
//!    proxy from the environment) and returns the cleaned response: without `Set-Cookie`,
//!    `ruum-*`/`ruum_*` and hop-by-hop headers (card G-3c). The whole call, from the request to
//!    the called app to the end of its answer, has a deadline (`504 unavailable`, hint
//!    `upstream_timeout`), and the answer a size cap (`502 unavailable`, hint
//!    `response_too_large`); the answer is read whole before the caller gets it, so either error
//!    reaches the caller as a clear error, and the connection to the called app is dropped
//!    (closed).
//! 6. Sends the call's final status with its ticket to the core (`POST .../call-done`), which
//!    writes the called app's one telemetry row of the call (card G-3c). Steps 5 and 6 run in a
//!    task of their own, so a caller that goes away mid-call cannot skip the row.
//!
//! **Cold starts** (card INT-COLD). The core's `/call` resolves the called app's upstream with
//! the same sandbox directory as the app gateway's `/upstream`, so a called app that scaled to
//! zero or is not started yet is woken there (one wake for many calls). The internal gateway
//! holds the call while the app wakes, as the app gateway does, all within the call's deadline
//! (`Caps::call_deadline`):
//! - While the core answers `starting`, it asks again after a pause that grows from
//!   [`WAKE_RETRY_FIRST`] to [`WAKE_RETRY_MAX`]. The core writes no audit record and gives no
//!   ticket for a `starting` answer, so the call still has one audit record and one telemetry
//!   row. The first question counts against the caller's rate of checks
//!   (`apps::call_rates`); each `starting` answer carries a held-call mark of that call, and
//!   the next question sends it, so it does not count again (card LIMITS-3, backlog T-312;
//!   `ruum_core::apps::call_rates::held`: one use per mark, a bounded chain). A question after
//!   the first is cut at the deadline (the core waits up to its own `WAKE_WAIT` before it
//!   answers `starting`).
//! - A called app whose instance runs but does not listen yet refuses the connection. A
//!   refused connection sent nothing to the app, so the gateway connects again after a pause
//!   that grows from [`CONNECT_RETRY_FIRST`] to [`CONNECT_RETRY_MAX`]. Any other failure is not
//!   tried again.
//! - An address is the called app's only as long as its sandbox runs: afterwards it may go to a
//!   sandbox of another tenant, which must not get the request and its `Ruum-User`. So the
//!   gateway starts to connect only to an address that the core gave at most [`ADDRESS_FRESH`]
//!   ago, and else asks the core again first (`CoreApi::upstream`; card SBX-2, finding S-6). One
//!   try ends after [`ADDRESS_CONNECT`]: the address of an ended sandbox is silent, and the
//!   kernel would go on trying it. So a connection opens at most the two together (2 s) after
//!   the core gave its address.
//! - At most `Caps::held_calls_per_tenant` calls of a tenant and `Caps::held_calls_global` in
//!   all are held at a time (`crate::limits::Limiter::hold_call`). A call over either bound is
//!   not held: it gets the error of an earlier release at once.
//! - The time spent while the core answered `starting` is taken from the call's deadline. Past
//!   the deadline the caller gets the error of an earlier release: `503 unavailable` "the
//!   called app is starting" before the ticket, or `504 unavailable` (`upstream_timeout`)
//!   while the gateway waits for the app to listen.

use crate::RuntimeApi;
use crate::api::{self, ApiError};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use ruum_core::NodeId;
use ruum_core::apps::runtime_api::wire::{
    ApiCallAnswer, ApiCallDone, ApiCallDoneAnswer, ApiCallQuery, SignedCallTicket, SignedUserToken,
};
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use uuid::Uuid;

/// Maximum request body size forwarded through the internal gateway (10 MiB).
pub const MAX_CALL_BODY_BYTES: usize = 10 * 1024 * 1024;
/// The largest answer body of a called app (card G-3c): 10 MiB, as the request. PROVISIONAL,
/// not measured (the person's rule: limits come from measurement); `Caps::call_response_bytes`.
pub const MAX_CALL_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
/// The total deadline of one call (card G-3c): 30 s from the request to the called app to the
/// end of its answer (before G-3c: 30 s to the first byte only). PROVISIONAL, not measured;
/// `Caps::call_deadline`.
pub const CALL_DEADLINE: Duration = Duration::from_secs(30);
/// The longest deadline a setting can give (card G-3d: 30 s, was 60 s): the call's ticket must
/// still be live when the status goes back to the core, also at a core whose clock is ahead
/// (see [`call_ticket_outlives_the_call`]). The default ([`CALL_DEADLINE`]) is the same.
pub const MAX_CALL_DEADLINE: Duration = Duration::from_secs(30);
/// The longest time the caller's request body of a call may take (card G-3d, backlog T-266):
/// `Caps::body_timeout` is clamped to it on the call path, because the body is read after the
/// core gave the call's ticket. The same as the default `Caps::body_timeout`.
pub const MAX_CALL_BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for the work between the steps of a call (the runtime API's own handling).
pub const CALL_SLACK: Duration = Duration::from_secs(5);
/// What the call's ticket must still have left after the body and the call (card G-3d; Kimi
/// review of G-3d): the call-done requests ([`CALL_DONE_TRIES`] of at most
/// [`crate::core_api::CORE_TIMEOUT`]), the clock difference between the core that gave the
/// ticket and the core that checks it (`SKEW_SECONDS`, 60 s; `exp` has no leeway), and
/// [`CALL_SLACK`].
pub const CALL_TICKET_MARGIN: Duration = Duration::from_secs(
    CALL_DONE_TRIES as u64 * crate::core_api::CORE_TIMEOUT.as_secs()
        + ruum_core::apps::runtime_tokens::SKEW_SECONDS as u64
        + CALL_SLACK.as_secs(),
);

/// Whether the longest call still ends with a live ticket (card G-3d, backlog T-266; review
/// of G-3c, note 4; Kimi review of G-3d): the clamped body time plus the clamped deadline plus
/// [`CALL_TICKET_MARGIN`] is less than the ticket's life. The ticket's life itself stays 120 s:
/// a core of the earlier release refuses a longer one (`exp - iat`), so a longer ticket would
/// need its own expand step.
pub const fn call_ticket_outlives_the_call() -> bool {
    let ticket = ruum_core::apps::runtime_tokens::CALL_TICKET_SECONDS as u64;
    MAX_CALL_BODY_TIMEOUT.as_secs() + MAX_CALL_DEADLINE.as_secs() + CALL_TICKET_MARGIN.as_secs()
        < ticket
        && MAX_CALL_DEADLINE.as_secs() >= CALL_DEADLINE.as_secs()
}

// Checked when the crate builds: a change of one of these limits that lets a slow call outlive
// its ticket does not compile (no `503` after the called app acted, for every call).
const _: () = assert!(
    call_ticket_outlives_the_call(),
    "a call ticket must outlive the longest internal gateway call"
);
/// The memory of call bodies (requests and answers; card GW-2: the memory, not the length) the
/// internal gateway holds for one tenant at a time (review of G-3c finding 4): 64 MiB, three
/// calls at both caps. PROVISIONAL, not measured;
/// `Caps::held_bytes_per_tenant`.
pub const HELD_BYTES_PER_TENANT: usize = 64 * 1024 * 1024;
/// The call body bytes the internal gateway holds in all at a time: 512 MiB, eight tenants at
/// their budget. PROVISIONAL, not measured; `Caps::held_bytes_global`.
pub const HELD_BYTES_GLOBAL: usize = 512 * 1024 * 1024;

/// The internal gateway calls of one tenant held at a time while their called app wakes (card
/// INT-COLD): PROVISIONAL, not measured; `Caps::held_calls_per_tenant`.
pub const HELD_CALLS_PER_TENANT: usize = 16;
/// The internal gateway calls held in all at a time while their called app wakes (card
/// INT-COLD): eight tenants at their bound. PROVISIONAL, not measured;
/// `Caps::held_calls_global`.
pub const HELD_CALLS_GLOBAL: usize = 128;
/// The first pause before a held call asks the core again after `starting` (card INT-COLD).
/// The core itself waits up to its `WAKE_WAIT` (4 s) before it answers `starting`.
pub const WAKE_RETRY_FIRST: Duration = Duration::from_millis(100);
/// The longest pause before a held call asks the core again (card INT-COLD).
pub const WAKE_RETRY_MAX: Duration = Duration::from_secs(1);
/// The first pause before a held call connects again to a called app that does not listen yet
/// (card INT-COLD).
pub const CONNECT_RETRY_FIRST: Duration = Duration::from_millis(10);
/// The longest pause before a held call connects again (card INT-COLD; the app gateway's
/// `HoldConfig::retry` is 100 ms).
pub const CONNECT_RETRY_MAX: Duration = Duration::from_millis(250);

/// How long the gateway connects to the address of a called app before it asks the core again
/// whose it is (card SBX-2, finding S-6). One question costs the core a database read and about
/// three reads of the Kubernetes API, so not before every try: a held call then asks as often as
/// it does while the app wakes ([`WAKE_RETRY_MAX`]).
pub const ADDRESS_FRESH: Duration = Duration::from_secs(1);
/// The longest one try to connect to a called app may take (card SBX-2, finding S-6; review of
/// SBX-2). A try that waits longer could reach another tenant's sandbox that got the address
/// meanwhile. Past it the call is held and tries again, as after a refused connection.
pub const ADDRESS_CONNECT: Duration = Duration::from_secs(1);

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
/// proxy (`HTTP_PROXY`/`ALL_PROXY`), at most [`ADDRESS_CONNECT`] for one connection.
pub fn upstream_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(ADDRESS_CONNECT)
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
/// Accepts exactly two valid binding/API labels before `.<internal_host>`; a label's `-` stands
/// for the name's `_` (`ruum_core::apps::bindings::dns_label`, the form of the binding's
/// address). Everything else (including `ruum.internal`, single-label subdomains, extra labels,
/// or invalid characters) returns `None`.
pub fn parse_internal_host(host: &str, internal_host: &str) -> Option<(String, String)> {
    let normalized = normalize_host(host);
    let prefix = normalized.strip_suffix(internal_host)?.strip_suffix('.')?;
    let (binding, api) = prefix.split_once('.')?;
    if api.contains('.') {
        return None;
    }
    let (binding, api) = (binding.replace('-', "_"), api.replace('-', "_"));
    let (binding, api) = (binding.as_str(), api.as_str());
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

/// Whether a header of the called app's answer never reaches the caller (card G-3c): cookies
/// (the caller is another app, never a browser), the platform's `ruum-*`/`ruum_*` names,
/// `Content-Length` (set again from the body) and hop-by-hop headers.
fn dropped_response_header(name: &str) -> bool {
    name.starts_with("ruum-")
        || name.starts_with("ruum_")
        || matches!(name, "set-cookie" | "set-cookie2" | "content-length")
        || HOP_BY_HOP.contains(&name)
}

/// Removes cookies, platform headers and hop-by-hop headers from the called app's answer.
pub fn clean_response_headers(headers: &HeaderMap) -> HeaderMap {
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
        if dropped_response_header(n) || listed.iter().any(|l| l == n) {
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

    // The call's deadline starts at its first question to the core: the time a held call
    // waits while the called app wakes is taken from it (card INT-COLD).
    let started = tokio::time::Instant::now();
    let deadline = rt.config.caps.call_deadline.min(MAX_CALL_DEADLINE);
    let mut query = ApiCallQuery {
        caller: a.caller.clone(),
        binding: binding.clone(),
        api: api.clone(),
        delegation: a.delegation(),
        status_after: rt.config.call_status_after,
        held: None,
    };
    let mut hold: Option<crate::limits::CallHeld> = None;
    let mut pause = WAKE_RETRY_FIRST;
    let answer = loop {
        let question = rt.core.call_api(&a.token, &query);
        let answer = if hold.is_none() {
            // The first question: bounded by the core client's timeout, as before card INT-COLD.
            question.await.map_err(api::core_failed)?
        } else {
            // A held call asks again only within its deadline (Kimi review of INT-COLD, finding
            // 1): the core may wait up to its own `WAKE_WAIT` before it answers `starting`. A
            // question cut at the deadline is the `starting` answer it was waiting for; the core
            // may have recorded the hop just before (the same as a core answer that comes too
            // late for the core client's timeout), but the called app gets no request.
            match tokio::time::timeout_at(started + deadline, question).await {
                Ok(answer) => answer.map_err(api::core_failed)?,
                Err(_) => {
                    wake_past_deadline(&a, started);
                    break ApiCallAnswer::Starting { held: None };
                }
            }
        };
        let ApiCallAnswer::Starting { held } = &answer else {
            break answer;
        };
        // The next question carries the core's held-call mark, so it does not count against
        // the caller's rate again (card LIMITS-3, T-312). A core without marks sends none.
        query.held = held.clone();
        // The called app wakes or starts (card INT-COLD): the call is held, within its deadline
        // and the bound of held calls, and asks again. A `starting` answer has no audit record
        // and no ticket.
        if hold.is_none() {
            match rt.limiter.hold_call(a.caller.tenant_id) {
                Ok(h) => hold = Some(h),
                Err(which) => {
                    held_calls_full(&a, which);
                    break answer;
                }
            }
        }
        if tokio::time::Instant::now() + pause >= started + deadline {
            wake_past_deadline(&a, started);
            break answer;
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(WAKE_RETRY_MAX);
    };
    // What is left of the deadline for the call to the called app.
    let left = deadline.saturating_sub(started.elapsed());

    let answered = tokio::time::Instant::now();
    // The question that asks again where the called app's sandbox runs.
    let whose = match &answer {
        ApiCallAnswer::Allowed {
            target_app_id,
            target_deployment_id,
            ..
        } => Some(UpstreamQuery {
            tenant_id: a.caller.tenant_id,
            app_id: *target_app_id,
            deployment_id: *target_deployment_id,
            environment: AppEnv::Live,
        }),
        _ => None,
    };
    let (target_app_id, resolved_api, upstream_url, user_token, ticket) = match answer {
        ApiCallAnswer::Allowed {
            target_app_id,
            api,
            upstream_url,
            user_token,
            ticket,
            ..
        } => (target_app_id, api, upstream_url, user_token, ticket),
        ApiCallAnswer::RateLimited { retry_after } => {
            let mut e = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "the app calls other apps too often; try again later",
            );
            e.retry_after = Some(retry_after);
            return Err(e);
        }
        ApiCallAnswer::Denied => {
            return Err(api::denied("the app may not call this bound API"));
        }
        ApiCallAnswer::Gone => {
            return Err(api::refused("the principal no longer serves"));
        }
        ApiCallAnswer::Starting { .. } => {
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

    let call = Allowed {
        target_app_id,
        upstream_url,
        answered,
        whose,
        user_token,
        deadline: left,
        hold,
    };
    // The call runs to its end in a task of its own: when the caller goes away mid-call, hyper
    // drops this handler, but the called app may already act on the request, so the call still
    // ends and its row is still written (review of G-3c, required change 2). The task is
    // bounded: the body timeout, the call's deadline and at most `CALL_DONE_TRIES` core calls.
    // A process that stops waits for it (`crate::serve_until`).
    let tenant = a.caller.tenant_id;
    let running = Running::one_more(&rt.calls);
    let task = tokio::spawn(async move {
        let _running = running;
        finish_call(rt, a, parts, body, call, ticket, resolved_api).await
    });
    match task.await {
        Ok(result) => result,
        Err(e) => {
            tracing::error!(
                target: "ruum::runtime_api",
                tenant = %tenant,
                target_app = %target_app_id,
                error = %e,
                "an internal gateway call failed in its task"
            );
            Err(api::unavailable())
        }
    }
}

/// How many calls run in this process. A call goes on without its caller, so no connection shows
/// it.
#[derive(Default)]
pub(crate) struct Running(AtomicUsize);

impl Running {
    pub(crate) fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// Counts one call until the answer is dropped (also by a panic).
    fn one_more(self: &Arc<Self>) -> RunningCall {
        self.0.fetch_add(1, Ordering::SeqCst);
        RunningCall(self.clone())
    }
}

struct RunningCall(Arc<Running>);

impl Drop for RunningCall {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Forwards an allowed call and records its final status with its ticket (card G-3c). Runs in
/// a task of its own, so it ends also when the caller went away.
async fn finish_call(
    rt: Arc<RuntimeApi>,
    a: api::Authed,
    parts: axum::http::request::Parts,
    body: Body,
    call: Allowed,
    ticket: Option<SignedCallTicket>,
    resolved_api: String,
) -> Result<Response, ApiError> {
    let target_app_id = call.target_app_id;
    let result = forward(&rt, &a, parts, body, call).await;
    let status = match &result {
        Ok(r) => r.status(),
        Err(e) => e.status,
    };
    // The call's one telemetry row, with its final status (card G-3c). The answer is held
    // until the row is written: when it cannot be written, the caller gets `503` in place of
    // the answer (fail closed, as the row before the call was; review of G-3c finding 2).
    let result = match ticket {
        Some(ticket) => {
            let done = ApiCallDone {
                caller: a.caller.clone(),
                ticket,
                status: status.as_u16(),
            };
            if record_status(&rt, &a, &done, target_app_id).await {
                result
            } else {
                Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "the called app answered, but the platform could not record the call; \
                     its effect in the called app is unknown",
                ))
            }
        }
        None => {
            // The core wrote the row before the call: this runtime API does not send the status
            // afterwards, or a core of an earlier release answered (rolling deploy).
            if rt.config.call_status_after {
                tracing::warn!(
                    target: "ruum::runtime_api",
                    tenant = %a.caller.tenant_id,
                    target_app = %target_app_id,
                    "the core sent no call ticket: the call's status is not recorded"
                );
            }
            result
        }
    };
    let status = match &result {
        Ok(r) => r.status(),
        Err(e) => e.status,
    };
    tracing::info!(
        target: "ruum::runtime_api",
        tenant = %a.caller.tenant_id,
        caller_app = %a.caller.app_id,
        caller_principal = %a.caller.principal,
        target_app = %target_app_id,
        api = %resolved_api,
        status = status.as_u16(),
        "internal gateway app API call ended"
    );
    result
}

/// How often the runtime API sends a call's status to the core before it gives up.
const CALL_DONE_TRIES: usize = 2;

/// Sends the call's final status with its ticket to the core; whether the core wrote the row.
/// A request that failed is sent again: when the core had claimed the ticket, it refuses the
/// second one, so a row is never written twice.
async fn record_status(
    rt: &Arc<RuntimeApi>,
    a: &api::Authed,
    done: &ApiCallDone,
    target_app_id: NodeId,
) -> bool {
    for _ in 0..CALL_DONE_TRIES {
        match rt.core.call_done(&a.token, done).await {
            Ok(ApiCallDoneAnswer::Recorded) => return true,
            Ok(ApiCallDoneAnswer::Refused) => {
                tracing::error!(
                    target: "ruum::runtime_api",
                    tenant = %a.caller.tenant_id,
                    target_app = %target_app_id,
                    "the core refused the status of an internal gateway call"
                );
                return false;
            }
            Err(e) => tracing::warn!(
                target: "ruum::runtime_api",
                tenant = %a.caller.tenant_id,
                target_app = %target_app_id,
                error = %e,
                "the status of an internal gateway call was not recorded"
            ),
        }
    }
    false
}

/// What the core allowed for one call.
struct Allowed {
    target_app_id: NodeId,
    upstream_url: Option<String>,
    /// When the core gave `upstream_url` ([`ADDRESS_FRESH`]), and the question that asks again.
    answered: tokio::time::Instant,
    whose: Option<UpstreamQuery>,
    user_token: Option<SignedUserToken>,
    /// What is left of the call's deadline (card INT-COLD: the wait while the core answered
    /// `starting` is taken from it).
    deadline: Duration,
    /// The call's place among the held calls, when it was held while the app woke.
    hold: Option<crate::limits::CallHeld>,
}

/// The called app did not wake within the call's deadline (card INT-COLD): the caller gets the
/// `starting` error.
fn wake_past_deadline(a: &api::Authed, started: tokio::time::Instant) {
    tracing::info!(
        target: "ruum::runtime_api",
        tenant = %a.caller.tenant_id,
        caller_app = %a.caller.app_id,
        waited_ms = started.elapsed().as_millis() as u64,
        "the called app did not wake within the call's deadline"
    );
}

/// The bound of held calls refused to hold one more (card INT-COLD): the call gets the error
/// of an earlier release at once.
fn held_calls_full(a: &api::Authed, which: crate::limits::Refused) {
    tracing::warn!(
        target: "ruum::runtime_api",
        tenant = %a.caller.tenant_id,
        caller_app = %a.caller.app_id,
        bound = which.as_str(),
        "internal gateway did not hold a call while its called app wakes: the bound of held calls is reached"
    );
}

/// Why the called app's answer did not reach the caller (card G-3c).
enum Upstream {
    /// No answer: the connection or the request failed.
    Failed(reqwest::Error),
    /// The called app stopped running while the call was held: nothing was sent.
    Gone,
    /// The answer body is over the cap.
    TooLarge,
    /// The answer broke off while it was read.
    Broken,
    /// The tenant's or the global budget of held call bodies is spent.
    Busy(crate::limits::Refused),
}

/// The largest block of a [`HeldBody`].
const BODY_BLOCK_MAX: usize = 1024 * 1024;

/// A call body in memory (card GW-2). The budgets of held bytes count its memory, not its length:
/// each block is held in full before it is allocated, and no block ever grows, so no hidden spare
/// room and no second copy exist. A new block is as large as all before it together, at least the
/// rest of the chunk and at most [`BODY_BLOCK_MAX`]; so the memory is at most twice the length,
/// and the number of blocks stays small also when a body comes byte by byte.
#[derive(Default)]
struct HeldBody {
    blocks: Vec<Vec<u8>>,
    len: usize,
    memory: usize,
}

impl HeldBody {
    /// Copies `chunk` (never kept itself: it can pin a larger read buffer), its memory held in
    /// `held` first. `cap` is the largest body.
    fn push(
        &mut self,
        mut chunk: &[u8],
        cap: usize,
        held: &mut crate::limits::BytesHeld,
    ) -> Result<(), crate::limits::Refused> {
        if let Some(last) = self.blocks.last_mut() {
            let n = chunk.len().min(last.capacity() - last.len());
            last.extend_from_slice(&chunk[..n]);
            self.len += n;
            chunk = &chunk[n..];
        }
        if chunk.is_empty() {
            return Ok(());
        }
        let size = self
            .memory
            .min(BODY_BLOCK_MAX)
            .min(cap.saturating_sub(self.len))
            .max(chunk.len());
        held.grow(size)?;
        let mut block = Vec::with_capacity(size);
        block.extend_from_slice(chunk);
        self.len += chunk.len();
        self.memory += size;
        self.blocks.push(block);
        Ok(())
    }

    fn into_blocks(self) -> Vec<bytes::Bytes> {
        // `Bytes` keeps the block as it is, with its spare room (which is held).
        self.blocks.into_iter().map(bytes::Bytes::from).collect()
    }
}

/// Reads the caller's request body (at most [`MAX_CALL_BODY_BYTES`], within `deadline`), the
/// memory of each chunk held in `held` before it is kept.
async fn read_call_body(
    body: Body,
    deadline: Duration,
    held: &mut crate::limits::BytesHeld,
    a: &api::Authed,
) -> Result<Vec<bytes::Bytes>, ApiError> {
    let read = async {
        let mut out = HeldBody::default();
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "the request body broke off",
                )
            })?;
            if out.len + chunk.len() > MAX_CALL_BODY_BYTES {
                return Err(api::too_large(MAX_CALL_BODY_BYTES));
            }
            out.push(&chunk, MAX_CALL_BODY_BYTES, held)
                .map_err(|which| bodies_busy(a, which))?;
        }
        Ok(out.into_blocks())
    };
    match tokio::time::timeout(deadline, read).await {
        Ok(r) => r,
        Err(_) => {
            tracing::info!(target: "ruum::runtime_api", status = 408, "a request body was too slow");
            Err(ApiError::new(
                StatusCode::REQUEST_TIMEOUT,
                "bad_request",
                "the request body did not arrive in time",
            ))
        }
    }
}

/// The tenant's or the global budget of held call bodies is spent (`503`, try again).
fn bodies_busy(a: &api::Authed, which: crate::limits::Refused) -> ApiError {
    tracing::warn!(
        target: "ruum::runtime_api",
        tenant = %a.caller.tenant_id,
        caller_app = %a.caller.app_id,
        budget = which.as_str(),
        "internal gateway refused a call: the budget of held call bodies is spent"
    );
    let mut e = ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "too many app calls carry large bodies at this time; try again",
    );
    e.retry_after = Some(1);
    e
}

/// Reads the caller's body, sends the call to the called app and reads its whole answer within
/// the call's deadline and size cap (card G-3c).
async fn forward(
    rt: &Arc<RuntimeApi>,
    a: &api::Authed,
    parts: axum::http::request::Parts,
    body: Body,
    call: Allowed,
) -> Result<Response, ApiError> {
    let fixed = rt.upstreams.get(call.target_app_id);
    // A fixed test upstream has no sandbox to ask about.
    let whose = call.whose.filter(|_| fixed.is_none());
    let Some(base_upstream) = fixed.or(call.upstream_url) else {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            "the called app has no running upstream",
        ));
    };

    // The core signs the `Ruum-User`; a core without the key answers no token (fail closed).
    let Some(user_token) = call.user_token else {
        tracing::error!(
            target: "ruum::runtime_api",
            "internal gateway refused call: the core sent no Ruum-User"
        );
        return Err(api::unavailable());
    };

    // The call's bodies count against the budgets of held bytes, chunk by chunk as they
    // arrive, until its answer has gone out (Kimi re-check of G-3c, finding 2).
    let mut held = rt.limiter.hold(a.caller.tenant_id);
    // Clamped, so the ticket outlives the call (card G-3d, backlog T-266).
    let body_timeout = rt.config.caps.body_timeout.min(MAX_CALL_BODY_TIMEOUT);
    let req_bytes = read_call_body(body, body_timeout, &mut held, a).await?;
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let traceparent = next_traceparent(&parts.headers);
    let request_id = Uuid::now_v7();

    let mut out_headers = clean_request_headers(&parts.headers);
    if let Ok(v) = HeaderValue::from_str(user_token.expose()) {
        out_headers.insert(HeaderName::from_static("ruum-user"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&request_id.to_string()) {
        out_headers.insert(HeaderName::from_static("ruum-request-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&traceparent) {
        out_headers.insert(HeaderName::from_static("traceparent"), v);
    }

    let target_url = |base: &str| format!("{}{}", base.trim_end_matches('/'), path_and_query);
    // A `HEAD` answer has no body: its `Content-Length` is the called app's (card G-3d).
    let is_head = parts.method == axum::http::Method::HEAD;
    let method = parts.method;
    let req_len: usize = req_bytes.iter().map(bytes::Bytes::len).sum();
    // A new request for each connection try (card INT-COLD): the body is in memory.
    let upstream_req = |base: &str| {
        let r = rt
            .upstream_http
            .request(method.clone(), target_url(base))
            .headers(out_headers.clone());
        if req_len == 0 {
            r
        } else {
            let blocks = req_bytes.clone().into_iter().map(Ok::<_, std::io::Error>);
            r.header(header::CONTENT_LENGTH, req_len)
                .body(reqwest::Body::wrap_stream(futures::stream::iter(blocks)))
        }
    };

    let deadline = call.deadline;
    // The configured deadline, for the caller's message.
    let full_deadline = rt.config.caps.call_deadline.min(MAX_CALL_DEADLINE);
    let mut call_hold = call.hold;
    let tenant = a.caller.tenant_id;
    let cap = rt.config.caps.call_response_bytes;
    // The request, the answer's head and its whole body, within one deadline. When the future
    // ends early (over the cap, past the deadline), the answer is dropped before its end, so
    // the connection to the called app is closed and never reused.
    // The called app's `Content-Length` of a `HEAD` answer (card G-3d).
    let mut head_length: Option<u64> = None;
    let exchange = async {
        // A called app that runs but does not listen yet refuses the connection: nothing was
        // sent, so the call is held and connects again (card INT-COLD).
        let mut pause = CONNECT_RETRY_FIRST;
        let (mut address, mut known) = (base_upstream, call.answered);
        let up = loop {
            // Whose is the address now (card SBX-2, S-6)? Also before the first connection: the
            // caller's body may have taken long. Without an answer nothing is sent.
            let failed = match &whose {
                Some(q) if known.elapsed() >= ADDRESS_FRESH => match rt.core.upstream(q).await {
                    Ok(UpstreamAnswer::Ready { url }) => {
                        (address, known) = (url, tokio::time::Instant::now());
                        continue;
                    }
                    Ok(UpstreamAnswer::Starting) => Upstream::Gone,
                    Ok(_) => return Err(Upstream::Gone),
                    Err(e) => {
                        tracing::warn!(
                            target: "ruum::runtime_api",
                            %tenant,
                            error = %e,
                            "the core did not say where a called app runs; the held call asks again"
                        );
                        Upstream::Gone
                    }
                },
                _ => match upstream_req(&address).send().await {
                    Ok(up) => break up,
                    Err(e) if e.is_connect() => Upstream::Failed(e),
                    Err(e) => return Err(Upstream::Failed(e)),
                },
            };
            if call_hold.is_none() {
                match rt.limiter.hold_call(tenant) {
                    Ok(h) => call_hold = Some(h),
                    Err(which) => {
                        held_calls_full(a, which);
                        return Err(failed);
                    }
                }
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(CONNECT_RETRY_MAX);
        };
        // The app listens: the call is no longer held.
        drop(call_hold.take());
        if !is_head && up.content_length().is_some_and(|n| n > cap as u64) {
            return Err(Upstream::TooLarge);
        }
        let held = &mut held;
        let status = up.status();
        if is_head {
            head_length = head_content_length(up.headers());
        }
        let headers = clean_response_headers(up.headers());
        let mut body = HeldBody::default();
        let mut stream = up.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Upstream::Broken)?;
            if body.len + chunk.len() > cap {
                return Err(Upstream::TooLarge);
            }
            body.push(&chunk, cap, held).map_err(Upstream::Busy)?;
        }
        Ok((status, headers, body))
    };
    let (status, resp_headers, resp_body) = match tokio::time::timeout(deadline, exchange).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(Upstream::TooLarge)) => {
            tracing::warn!(
                target: "ruum::runtime_api",
                tenant = %a.caller.tenant_id,
                caller_app = %a.caller.app_id,
                target_app = %call.target_app_id,
                cap,
                "internal gateway refused an answer over the size cap"
            );
            // An existing code with a hint: the error codes are a closed enum (review of
            // G-3c, required change 1).
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                format!("the called app's answer is larger than {cap} bytes"),
            )
            .hint("response_too_large"));
        }
        Ok(Err(Upstream::Failed(e))) => {
            let timed_out = e.is_timeout();
            tracing::warn!(
                target: "ruum::runtime_api",
                tenant = %a.caller.tenant_id,
                caller_app = %a.caller.app_id,
                target_app = %call.target_app_id,
                error = %e.without_url(),
                "internal gateway upstream call failed"
            );
            if timed_out {
                return Err(call_timed_out(full_deadline));
            }
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "the called app did not answer",
            ));
        }
        Ok(Err(Upstream::Gone)) => {
            tracing::info!(
                target: "ruum::runtime_api",
                %tenant,
                target_app = %call.target_app_id,
                "the called app stopped running before the call reached it"
            );
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "the called app is not running",
            ));
        }
        Ok(Err(Upstream::Busy(which))) => return Err(bodies_busy(a, which)),
        Ok(Err(Upstream::Broken)) => {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "the called app's answer broke off",
            ));
        }
        Err(_) => {
            tracing::warn!(
                target: "ruum::runtime_api",
                tenant = %a.caller.tenant_id,
                caller_app = %a.caller.app_id,
                target_app = %call.target_app_id,
                deadline_ms = deadline.as_millis() as u64,
                "internal gateway call passed its deadline"
            );
            return Err(call_timed_out(full_deadline));
        }
    };

    // The held bytes are given back when the answer's body is dropped: after it went out, or
    // when the caller went away.
    let len = resp_body.len;
    let blocks = resp_body
        .into_blocks()
        .into_iter()
        .map(Ok::<_, std::convert::Infallible>);
    let out = futures::stream::iter(blocks).map(move |c| {
        let _held = &held;
        c
    });
    let mut resp = Response::new(Body::from_stream(out));
    *resp.status_mut() = status;
    *resp.headers_mut() = resp_headers;
    if status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
    {
        // These answers have no length.
    } else if is_head {
        // The length the body would have; none when the called app gave none.
        if let Some(n) = head_length {
            resp.headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(n));
        }
    } else {
        resp.headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    tracing::debug!(
        target: "ruum::runtime_api",
        request_id = %request_id,
        "internal gateway forwarded app API call"
    );
    Ok(resp)
}

/// The called app's `Content-Length` of a `HEAD` answer (card G-3d; review of G-3c, note 6):
/// one decimal number, or the same number in every field. Anything else gives no length, so
/// the caller never gets a value the gateway did not check.
fn head_content_length(headers: &HeaderMap) -> Option<u64> {
    let mut found: Option<u64> = None;
    for v in headers.get_all(header::CONTENT_LENGTH) {
        let v = v.to_str().ok()?.trim();
        if v.is_empty() || v.len() > 19 || !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u64 = v.parse().ok()?;
        match found {
            Some(m) if m != n => return None,
            _ => found = Some(n),
        }
    }
    found
}

fn call_timed_out(deadline: Duration) -> ApiError {
    ApiError::new(
        StatusCode::GATEWAY_TIMEOUT,
        "unavailable",
        format!(
            "the called app did not answer within {} ms",
            deadline.as_millis()
        ),
    )
    .hint("upstream_timeout")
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
        // The DNS form of the binding's address (`dns_label`: `-` for `_`).
        assert_eq!(
            parse_internal_host("billing-v2.v1-api.ruum.internal", "ruum.internal"),
            Some(("billing_v2".into(), "v1_api".into()))
        );
        for bad in [
            "ruum.internal",
            "orders.ruum.internal",
            "a.b.c.ruum.internal",
            "orders.api.other.internal",
            "1orders.api.ruum.internal",
            "orders.-api.ruum.internal",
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

    /// Card G-3c: the called app's cookies and `ruum-*`/`ruum_*` headers never reach the
    /// caller; its own headers do.
    #[test]
    fn clean_response_strips_cookies_and_platform_headers() {
        let mut h = HeaderMap::new();
        h.append(header::SET_COOKIE, HeaderValue::from_static("session=abc"));
        h.append(header::SET_COOKIE, HeaderValue::from_static("other=def"));
        h.insert(
            HeaderName::from_static("set-cookie2"),
            HeaderValue::from_static("legacy=1"),
        );
        h.insert(
            HeaderName::from_static("ruum-user"),
            HeaderValue::from_static("a-token"),
        );
        h.insert(
            HeaderName::from_static("ruum-request-id"),
            HeaderValue::from_static("x"),
        );
        h.insert(
            HeaderName::from_static("ruum_user"),
            HeaderValue::from_static("underscore"),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("5"));
        h.insert(header::CONNECTION, HeaderValue::from_static("x-hop"));
        h.insert(
            HeaderName::from_static("x-hop"),
            HeaderValue::from_static("gone"),
        );
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        h.insert(
            HeaderName::from_static("x-app"),
            HeaderValue::from_static("kept"),
        );
        let cleaned = clean_response_headers(&h);
        for gone in [
            "set-cookie",
            "set-cookie2",
            "ruum-user",
            "ruum-request-id",
            "ruum_user",
            "content-length",
            "connection",
            "x-hop",
        ] {
            assert!(cleaned.get(gone).is_none(), "{gone} passed");
        }
        assert_eq!(cleaned.get("x-app").unwrap(), "kept");
        assert_eq!(
            cleaned.get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
    }

    /// Card G-3d: a `HEAD` answer keeps the called app's length when it is one plain number.
    #[test]
    fn head_answers_keep_one_plain_content_length() {
        let mut h = HeaderMap::new();
        assert_eq!(head_content_length(&h), None);
        h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("1234"));
        assert_eq!(head_content_length(&h), Some(1234));
        h.append(header::CONTENT_LENGTH, HeaderValue::from_static("1234"));
        assert_eq!(head_content_length(&h), Some(1234));
        h.append(header::CONTENT_LENGTH, HeaderValue::from_static("99"));
        assert_eq!(head_content_length(&h), None);
        for bad in ["-1", "+5", "1 2", "0x10", "", "99999999999999999999"] {
            let mut h = HeaderMap::new();
            h.insert(header::CONTENT_LENGTH, HeaderValue::from_str(bad).unwrap());
            assert_eq!(head_content_length(&h), None, "{bad}");
        }
    }

    /// Card G-3d (backlog T-266): the longest call ends with a live ticket.
    #[test]
    fn the_call_ticket_outlives_the_longest_call() {
        assert!(call_ticket_outlives_the_call());
        // Body 10 s + deadline 30 s + call-done 10 s + clock skew 60 s + slack 5 s = 115 s.
        let longest = MAX_CALL_BODY_TIMEOUT + MAX_CALL_DEADLINE + CALL_TICKET_MARGIN;
        assert_eq!(longest, Duration::from_secs(115));
        assert!(longest.as_secs() < ruum_core::apps::runtime_tokens::CALL_TICKET_SECONDS as u64);
    }

    /// Card GW-2: the budget of held bytes covers all the memory of a body, however it arrives,
    /// and a refused block is not allocated.
    #[test]
    fn a_held_body_counts_its_memory() {
        use crate::limits::{Caps, Limiter, Refused};
        let tenant = ruum_core::TenantId::new();
        let cap = MAX_CALL_BODY_BYTES;
        for chunk in [1usize, 700, 16 * 1024, 3 * 1024 * 1024] {
            let l = Limiter::new(Caps::default());
            let mut held = l.hold(tenant);
            let mut body = HeldBody::default();
            let mut sent = Vec::new();
            // One byte at a time only for a small body.
            let total = if chunk == 1 { 100_000 } else { cap };
            while sent.len() < total {
                let n = chunk.min(total - sent.len());
                let part = vec![(sent.len() % 251) as u8; n];
                body.push(&part, cap, &mut held).unwrap();
                sent.extend_from_slice(&part);
                let memory: usize = body.blocks.iter().map(Vec::capacity).sum();
                assert_eq!(l.held_bytes(), memory, "chunks of {chunk}");
                assert!(memory <= 2 * sent.len(), "chunks of {chunk}: {memory}");
            }
            // A body at the cap takes no more than the cap: three calls at both caps (60 MiB) fit
            // into a tenant's budget, as before.
            assert!(l.held_bytes() <= (total + BODY_BLOCK_MAX).min(cap));
            assert!(body.blocks.len() < 40, "{} blocks", body.blocks.len());
            assert_eq!(body.len, total);
            assert_eq!(body.into_blocks().concat(), sent);
        }
        let l = Limiter::new(Caps {
            held_bytes_per_tenant: 100,
            ..Caps::default()
        });
        let mut held = l.hold(tenant);
        let mut body = HeldBody::default();
        body.push(&[1; 60], cap, &mut held).unwrap();
        // One more byte needs a block of 60: over the budget, so nothing is kept.
        assert_eq!(body.push(&[1], cap, &mut held), Err(Refused::Tenant));
        assert_eq!((l.held_bytes(), body.len, body.blocks.len()), (60, 60, 1));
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
