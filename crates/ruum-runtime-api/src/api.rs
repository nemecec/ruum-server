//! The six operations of `contracts/apps/runtime.openapi.yaml` (card R-3).
//!
//! Every operation first finds the caller ([`authenticate`]): exactly one `Authorization:
//! Bearer` header with a workload token (or, for `readBoundContent` and `listBoundChildren`, a
//! delegated token) that passes its check (`crate::token`), from a peer whose network identity
//! matches the token when a lookup is configured (`crate::caller`); then the caps
//! (`crate::limits`), before any call to the core, so a request over a cap never reaches it;
//! then a principal that still serves (the core's answer, kept for at most 3 s). Every core
//! call carries the app's token, which the core checks again. A request body (exchange, event)
//! must arrive within [`crate::limits::Caps::body_timeout`] (`408`). Errors
//! have the REST shape `{ "error": { "code", "message", "hint" } }` with existing codes; no
//! answer and no log line holds a token or file content (log fields are IDs and statuses).
//!
//! - `getAppSelf`: the core's `AppSelf`.
//! - `listAppSelfUsers`: the holders of a role as pairwise IDs (a `tenant_members` grant as one
//!   entry with `everyone: true`). `name` and `email` are never sent in step 3: the tenant
//!   policy for claims does not exist yet, and the gateway's user tokens carry neither.
//! - `exchangeAppUserToken`: the user token is checked against the gateway's key set (`401`
//!   for a bad one, also for a replayed one: each user token is exchanged at most once), its
//!   `aud`, `env` and `tenant` must be the caller's (`401`), its `actor` `user` or `agent`
//!   (`403`; `delegate` comes with B-3 and G-3, so every other actor is `403` in step 3), and a
//!   binding must have `on_behalf_of_user` (`403`). The delegated token names only those
//!   bindings and lives 300 s; the core signs it with the workload key.
//! - `readBoundContent`, `listBoundChildren`: the core's checks (bound content only, the
//!   user's right for a delegated token); streamed with `Content-Length`, under the byte rates.
//! - `publishAppEvent` (card R-6b3), with the switch [`crate::Config::app_events`]: a workload or a
//!   delegated token; a preview is `403`; then the rate, which counts every call, also a refused one
//!   ([`crate::limits::Limiter::count_event`]); the topic pattern and the `Idempotency-Key`; the body
//!   read with its cap (`413` past 256 KiB, before any parsing); a JSON object of at most 200
//!   properties; then the core publishes in one transaction, and `202` comes after its commit. The
//!   core takes the app, its live version and the person from the token, and the topic from the live
//!   manifest. Without the switch: only a workload token, and `501 not_implemented`, hint
//!   `event_delivery_not_ready`, for a good event with a declared topic.

use crate::RuntimeApi;
use crate::core_api::CoreContent;
use crate::token::{self, Credential, Workload};
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use ruum_core::TenantId;
use ruum_core::apps::events::{check_event, is_trace};
use ruum_core::apps::runtime_api::wire::{
    AppSelf, BindingTokenAnswer, BindingTokenQuery, Caller, EventAnswer, EventQuery,
    ExchangeAnswer, ExchangeQuery, HoldersAnswer, HoldersQuery, PrincipalAnswer, ReadQuery,
    Refusal, TopicAnswer, TopicQuery,
};
use ruum_core::identity::app_sign_in::AppEnv;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The largest event body (the contract: 256 KiB).
pub const MAX_EVENT_BYTES: usize = ruum_core::apps::events::MAX_CONTENT;
/// The largest body of an exchange request.
pub const MAX_EXCHANGE_BYTES: usize = 16 * 1024;
/// The longest cursor the runtime API passes on.
const MAX_CURSOR_CHARS: usize = 1024;

/// An error answer of the REST shape.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub hint: Option<&'static str>,
    pub retry_after: Option<u64>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            hint: None,
            retry_after: None,
        }
    }

    pub(crate) fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = (
            self.status,
            Json(json!({ "error": {
                "code": self.code,
                "message": self.message,
                "hint": self.hint,
            }})),
        )
            .into_response();
        if let Some(s) = self.retry_after
            && let Ok(v) = HeaderValue::from_str(&s.to_string())
        {
            r.headers_mut().insert(header::RETRY_AFTER, v);
        }
        r
    }
}

fn unauthenticated(message: &str) -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "unauthenticated", message)
        .hint("send the app's workload token as Authorization: Bearer")
}

pub(crate) fn denied(message: &str) -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "permission_denied", message)
}

fn not_found(message: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", message)
}

pub(crate) fn bad_request(message: &str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "bad_request", message)
}

pub(crate) fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "the platform could not answer; try again",
    )
}

pub(crate) fn core_failed(e: crate::core_api::CoreError) -> ApiError {
    tracing::error!(target: "ruum::runtime_api", error = %e, "a core call failed");
    unavailable()
}

/// Any path this API does not have.
pub async fn fallback() -> ApiError {
    not_found("no such operation")
}

/// Dispatches by `Host` header: `ruum.internal` reaches the runtime API operations,
/// `<binding>.<api>.ruum.internal` reaches the internal gateway (card G-3 + B-3b), and every
/// other host gets `404`. Multiple `Host` headers are rejected `400`.
pub async fn host_only(State(rt): State<Arc<RuntimeApi>>, req: Request, next: Next) -> Response {
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let raw = match (hosts.next(), hosts.next()) {
        (Some(v), None) => v.to_str().ok(),
        (None, _) => None,
        (Some(_), Some(_)) => {
            return bad_request("multiple Host headers are not allowed").into_response();
        }
    };
    let Some(raw) = raw else {
        return not_found("no such host").into_response();
    };
    let host = crate::internal::normalize_host(raw);
    if host == rt.config.internal_host {
        return next.run(req).await;
    }
    if let Some((binding, api)) =
        crate::internal::parse_internal_host(&host, &rt.config.internal_host)
    {
        return crate::internal::handle(rt, binding, api, req).await;
    }
    not_found("no such host").into_response()
}

// ------------------------------------------------------------------------------ the caller

/// The caller of a request.
pub struct Authed {
    pub credential: Credential,
    pub caller: Caller,
    pub app: AppSelf,
    /// The app's token, passed on to the core (which checks it again). Never logged.
    pub token: String,
    _permit: crate::limits::Permit,
}

impl Authed {
    /// The delegation of a delegated token (the core takes it from the token, not from this).
    pub(crate) fn delegation(&self) -> Option<ruum_core::apps::runtime_api::wire::Delegation> {
        ruum_core::apps::runtime_api::admitted(&self.credential).1
    }
}

fn caller_of(w: &Workload) -> Caller {
    ruum_core::apps::runtime_api::caller_of(w)
}

/// The one bearer value of `Authorization` (two headers, another scheme or none: `401`).
fn bearer(headers: &HeaderMap) -> Result<&str, ApiError> {
    let mut all = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(v), None) = (all.next(), all.next()) else {
        return Err(unauthenticated(
            "exactly one Authorization header is needed",
        ));
    };
    let v = v
        .to_str()
        .map_err(|_| unauthenticated("the Authorization header is not text"))?;
    let (scheme, token) = v
        .split_once(' ')
        .ok_or_else(|| unauthenticated("the Authorization header is not a bearer token"))?;
    let token = token.trim();
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return Err(unauthenticated(
            "the Authorization header is not a bearer token",
        ));
    }
    if token.len() > token::MAX_TOKEN_BYTES {
        return Err(refused("the token is too long"));
    }
    Ok(token)
}

pub(crate) fn refused(reason: &str) -> ApiError {
    tracing::info!(target: "ruum::runtime_api", status = 401, reason, "a credential was refused");
    unauthenticated("the token is not a valid workload token for this call")
}

/// Finds the caller (see the module docs). `delegated`: whether the operation also takes a
/// delegated token.
pub async fn authenticate(
    rt: &Arc<RuntimeApi>,
    headers: &HeaderMap,
    peer: SocketAddr,
    delegated: bool,
) -> Result<Authed, ApiError> {
    let token = bearer(headers)?;
    let credential =
        token::verify_credential(token, &rt.workload_keys.get(), &rt.config.issuer, delegated)
            .map_err(|e| refused(&e.0))?;
    let w = credential.workload().clone();
    // The caps come before the first core call, the caller network check included (Kimi
    // review of RT-GATE, finding 3): a request over a cap never reaches the core or, through
    // it, the Kubernetes API server.
    let permit = rt.limiter.acquire(w.tenant, w.app).map_err(|which| {
        tracing::warn!(
            target: "ruum::runtime_api",
            tenant = %w.tenant,
            app = %w.app,
            cap = which.as_str(),
            "a request was refused at a cap"
        );
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests at once; try again",
        );
        e.retry_after = Some(1);
        e
    })?;
    if let Some(net) = &rt.network {
        let verdict = net.check(peer.ip(), token, &w).await;
        if let crate::caller::PeerCheck::Refused(reason) = verdict {
            // A security event (card RT-GATE): IDs, the reason and the peer, never the token.
            tracing::warn!(
                target: "ruum::security",
                event = "runtime_peer_refused",
                reason,
                tenant = %w.tenant,
                app = %w.app,
                deployment = %w.deployment,
                environment = w.environment.as_str(),
                peer = %peer.ip(),
                "a runtime API token came from an address that is not its sandbox"
            );
        }
        match verdict {
            crate::caller::PeerCheck::Admitted => {}
            crate::caller::PeerCheck::Failed => {
                return Err(core_failed(crate::core_api::CoreError(
                    "the caller network check failed".into(),
                )));
            }
            _ => return Err(refused("the token does not belong to the caller's network")),
        }
    }
    let caller = caller_of(&w);
    let app = match principal(rt, token, &caller).await? {
        PrincipalAnswer::Serving { app } => app,
        PrincipalAnswer::Gone => return Err(refused("the principal no longer serves")),
    };
    Ok(Authed {
        credential,
        caller,
        app,
        token: token.to_string(),
        _permit: permit,
    })
}

/// The core's answer about a principal, kept for at most `CHECK_TTL`.
async fn principal(rt: &RuntimeApi, token: &str, c: &Caller) -> Result<PrincipalAnswer, ApiError> {
    let now = Instant::now();
    if let Some(a) = rt.principals.get(c, now) {
        return Ok(a);
    }
    let a = rt.core.principal(token, c).await.map_err(core_failed)?;
    rt.principals.put(c, a.clone(), now);
    Ok(a)
}

// ------------------------------------------------------------------------------ replays

/// The user tokens already exchanged, per tenant, each until its `exp` (backlog S-61, M-59).
///
/// Per tenant at most [`ReplaySet::PER_TENANT`]. When all tenants together hold
/// [`ReplaySet::TOTAL`] (after ended tokens are dropped), a tenant at or over its fair share
/// (`TOTAL / tenants`) is refused first; tenants under their share still get in, up to the hard
/// bound [`ReplaySet::HARD`], where every tenant is refused until tokens end. A live entry is
/// never dropped to make room: that would let its token be exchanged twice. A refusal is `429`.
pub struct ReplaySet {
    inner: Mutex<HashMap<TenantId, HashMap<String, i64>>>,
    per_tenant: usize,
    total: usize,
    hard: usize,
}

impl Default for ReplaySet {
    fn default() -> Self {
        Self::with_limits(Self::PER_TENANT, Self::TOTAL, Self::HARD)
    }
}

/// Whether a user token may be exchanged now.
#[derive(Debug, PartialEq, Eq)]
pub enum FirstUse {
    Yes,
    Replayed,
    Full,
}

impl ReplaySet {
    pub const PER_TENANT: usize = 10_000;
    pub const TOTAL: usize = 200_000;
    /// The hard bound of all entries: [`Self::TOTAL`] and a quarter more for tenants under
    /// their share.
    pub const HARD: usize = Self::TOTAL + Self::TOTAL / 4;

    /// A set with other limits (tests).
    pub fn with_limits(per_tenant: usize, total: usize, hard: usize) -> Self {
        Self {
            inner: Mutex::default(),
            per_tenant,
            total,
            hard: hard.max(total),
        }
    }

    /// The entries of all tenants.
    pub fn len(&self) -> usize {
        let m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        m.values().map(HashMap::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Records the first use of `jti` (valid until `exp`) in `tenant`.
    pub fn first_use(&self, tenant: TenantId, jti: &str, exp: i64, now: i64) -> FirstUse {
        let mut m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if m.get(&tenant).is_some_and(|s| s.contains_key(jti)) {
            return FirstUse::Replayed;
        }
        let mut total: usize = m.values().map(HashMap::len).sum();
        if total >= self.total {
            // Every tenant drops its ended tokens, so the total shrinks again.
            for s in m.values_mut() {
                s.retain(|_, e| *e > now);
            }
            m.retain(|_, s| !s.is_empty());
            total = m.values().map(HashMap::len).sum();
        }
        let tenants = m.len() + usize::from(!m.contains_key(&tenant));
        let share = self.total / tenants.max(1);
        let set = m.entry(tenant).or_default();
        if set.len() >= self.per_tenant {
            let before = set.len();
            set.retain(|_, e| *e > now);
            total -= before - set.len();
        }
        let full = set.len() >= self.per_tenant
            || total >= self.hard
            || (total >= self.total && set.len() >= share);
        if full {
            if set.is_empty() {
                m.remove(&tenant);
            }
            return FirstUse::Full;
        }
        set.insert(jti.to_string(), exp);
        FirstUse::Yes
    }
}

// ------------------------------------------------------------------------------ operations

/// `GET /v1/self` (`getAppSelf`).
pub async fn get_app_self(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<AppSelf>, ApiError> {
    let a = authenticate(&rt, &headers, peer, false).await?;
    Ok(Json(a.app))
}

#[derive(Deserialize)]
pub struct UsersQuery {
    role: Option<String>,
    cursor: Option<String>,
    limit: Option<String>,
}

fn valid_role(s: &str) -> bool {
    token::valid_binding_name(s)
}

/// `GET /v1/self/users` (`listAppSelfUsers`).
pub async fn list_app_self_users(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<UsersQuery>,
) -> Result<Json<Value>, ApiError> {
    let a = authenticate(&rt, &headers, peer, false).await?;
    let role = q
        .role
        .filter(|r| valid_role(r))
        .ok_or_else(|| bad_request("role must be an app role name"))?;
    let limit = match q.limit {
        None => 100,
        Some(l) => l
            .parse::<u32>()
            .ok()
            .filter(|l| (1..=200).contains(l))
            .ok_or_else(|| bad_request("limit must be 1 to 200"))?,
    };
    if q.cursor
        .as_ref()
        .is_some_and(|c| c.len() > MAX_CURSOR_CHARS)
    {
        return Err(bad_request("the cursor is not valid"));
    }
    let answer = rt
        .core
        .holders(
            &a.token,
            &HoldersQuery {
                caller: a.caller.clone(),
                role,
                cursor: q.cursor,
                limit,
            },
        )
        .await
        .map_err(core_failed)?;
    match answer {
        HoldersAnswer::Page { items, next_cursor } => {
            Ok(Json(json!({ "items": items, "next_cursor": next_cursor })))
        }
        HoldersAnswer::NoRole => Err(not_found("the role is not in the app's manifest")),
        HoldersAnswer::BadCursor => Err(bad_request("the cursor is not valid")),
        HoldersAnswer::Gone => Err(refused("the principal no longer serves")),
    }
}

pub(crate) fn too_large(max: usize) -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!("the body is larger than {max} bytes"),
    )
}

/// Reads a body with a cap, while reading: `413` past `max` bytes, and `408` when the whole
/// body has not arrived within `deadline` (a peer that trickles bytes holds its permit and its
/// connection only that long; backlog S-71, M-59).
pub(crate) async fn capped_body(
    body: Body,
    max: usize,
    deadline: Duration,
) -> Result<Bytes, ApiError> {
    match tokio::time::timeout(deadline, axum::body::to_bytes(body, max)).await {
        Ok(r) => r.map_err(|_| too_large(max)),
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

pub(crate) fn content_length_over(headers: &HeaderMap, max: usize) -> bool {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| n > max as u64)
}

/// `POST /v1/token/exchange` (`exchangeAppUserToken`).
pub async fn exchange(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (parts, body) = req.into_parts();
    let a = authenticate(&rt, &parts.headers, peer, false).await?;
    let Credential::Workload(w) = &a.credential else {
        return Err(refused("an exchange takes the workload token"));
    };
    if content_length_over(&parts.headers, MAX_EXCHANGE_BYTES) {
        return Err(too_large(MAX_EXCHANGE_BYTES));
    }
    let bytes = capped_body(body, MAX_EXCHANGE_BYTES, rt.config.caps.body_timeout).await?;
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| bad_request("the body is not JSON"))?;
    let Some(user_token) = v.get("user_token").and_then(Value::as_str) else {
        return Err(bad_request("user_token is required"));
    };
    let user = token::verify_user(user_token, &rt.user_keys.get(), &rt.config.issuer).map_err(|e| {
        tracing::info!(target: "ruum::runtime_api", status = 401, reason = %e.0, "a user token was refused");
        unauthenticated("the user token is not valid")
    })?;
    // The token was made for this caller: its audience, environment and tenant.
    let aud = token::expected_audience(w.app, w.environment, w.principal);
    if user.aud != aud || user.env != w.environment.as_str() || user.tenant != a.app.tenant_slug {
        tracing::info!(target: "ruum::runtime_api", status = 401, app = %w.app, "a user token of another caller was refused");
        return Err(unauthenticated("the user token was not made for this app"));
    }
    // Once per user token (until its exp): here first, then in the core's shared store, so
    // another runtime API process or a restart cannot exchange it again (Kimi run 14, R-3 2).
    match rt.replay.first_use(
        w.tenant,
        &user.jti,
        user.exp,
        ruum_core::now().unix_timestamp(),
    ) {
        FirstUse::Yes => {}
        FirstUse::Replayed => {
            tracing::info!(target: "ruum::runtime_api", status = 401, app = %w.app, "a replayed user token was refused");
            return Err(unauthenticated("the user token was exchanged before"));
        }
        FirstUse::Full => {
            let mut e = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "too many exchanges; try again",
            );
            e.retry_after = Some(1);
            return Err(e);
        }
    }
    // `user`, `agent`, and `app` (with `on_behalf_of` and chain < 3 hops; cards B-3b + G-3) may
    // be exchanged; `partner`, `anonymous`, and unknown actors are always refused.
    if user.actor != "user" && user.actor != "agent" && user.actor != "app" {
        return Err(denied("this actor cannot be exchanged").hint("actor_not_exchanged"));
    }
    let answer = rt
        .core
        .exchange(
            &a.token,
            &ExchangeQuery {
                caller: a.caller.clone(),
                sub: user.sub.clone(),
                actor: user.actor.clone(),
                on_behalf_of: user.on_behalf_of.clone(),
                chain: user.chain.clone(),
                jti: user.jti.clone(),
                // The delegated token is bound to the sandbox instance at this address (card
                // RT-GATE; Kimi re-check of RT-GATE, finding 1).
                peer: Some(ruum_core::runtime::peers::canonical(peer.ip())),
            },
        )
        .await
        .map_err(core_failed)?;
    let t = match answer {
        ExchangeAnswer::Granted { access_token, .. } => access_token,
        ExchangeAnswer::NoBinding => {
            return Err(denied("no binding of this app acts for the user")
                .hint("bindings need on_behalf_of_user"));
        }
        ExchangeAnswer::UnknownUser => {
            return Err(unauthenticated("the user token names nobody of this space"));
        }
        ExchangeAnswer::Replayed => {
            tracing::info!(target: "ruum::runtime_api", status = 401, app = %w.app, "a user token exchanged by another runtime API process was refused");
            return Err(unauthenticated("the user token was exchanged before"));
        }
        ExchangeAnswer::Gone => return Err(refused("the principal no longer serves")),
    };
    tracing::info!(target: "ruum::runtime_api", tenant = %w.tenant, app = %w.app, "a user token was exchanged");
    Ok(Json(json!({
        "access_token": t,
        "expires_in": token::DELEGATED_SECONDS,
    })))
}

/// The body of `issueBindingToken` (`additionalProperties: false` in the contract).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingTokenBody {
    #[serde(default)]
    scopes: Option<Vec<String>>,
}

/// `POST /v1/bindings/{binding}/token` (`issueBindingToken`, card B-3b).
///
/// Mints a short-lived (`60 s`) `app_binding` token for calling an external HTTP API through
/// the app gateway. Accepts a workload token or (for a `delegate: true` binding) a delegated
/// token.
pub async fn issue_binding_token(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(binding): Path<String>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (parts, body) = req.into_parts();
    let a = authenticate(&rt, &parts.headers, peer, true).await?;
    if !token::valid_binding_name(&binding) {
        return Err(bad_request("binding must be a valid binding name"));
    }
    if content_length_over(&parts.headers, MAX_EXCHANGE_BYTES) {
        return Err(too_large(MAX_EXCHANGE_BYTES));
    }
    let bytes = capped_body(body, MAX_EXCHANGE_BYTES, rt.config.caps.body_timeout).await?;
    let scopes = if bytes.is_empty() {
        None
    } else {
        let parsed: BindingTokenBody = serde_json::from_slice(&bytes)
            .map_err(|_| bad_request("the body is not JSON, or has a field other than scopes"))?;
        parsed.scopes
    };
    let answer = rt
        .core
        .binding_token(
            &a.token,
            &BindingTokenQuery {
                caller: a.caller.clone(),
                binding: binding.clone(),
                scopes,
                delegation: a.delegation(),
            },
        )
        .await
        .map_err(core_failed)?;
    match answer {
        BindingTokenAnswer::Issued {
            access_token,
            expires_in,
            api,
            scopes,
        } => {
            tracing::info!(
                target: "ruum::runtime_api",
                tenant = %a.caller.tenant_id,
                app = %a.caller.app_id,
                binding = %binding,
                api = %api,
                "issued short-lived API binding token"
            );
            Ok(Json(json!({
                "access_token": access_token,
                "expires_in": expires_in,
                "api": api,
                "scopes": scopes,
            })))
        }
        BindingTokenAnswer::Denied => Err(denied(
            "the binding is not an active external API binding or does not grant the requested scopes",
        )),
        BindingTokenAnswer::Gone => Err(refused("the principal no longer serves")),
        BindingTokenAnswer::RateLimited { retry_after } => {
            let mut e = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "the app calls other apps too often; try again later",
            );
            e.retry_after = Some(retry_after);
            Err(e)
        }
    }
}

fn read_refused(r: Refusal) -> ApiError {
    match r {
        Refusal::NotFound => not_found("no such node, or it is not visible"),
        Refusal::Denied => denied("the node is not inside a binding of this app"),
        Refusal::Gone => refused("the principal no longer serves"),
        Refusal::BadCursor => bad_request("the cursor is not valid"),
    }
}

fn node_of(id: &str) -> Result<ruum_core::NodeId, ApiError> {
    Uuid::parse_str(id)
        .map(ruum_core::NodeId)
        .map_err(|_| not_found("no such node, or it is not visible"))
}

/// `GET /v1/nodes/{node_id}/content` (`readBoundContent`).
pub async fn read_bound_content(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let a = authenticate(&rt, &headers, peer, true).await?;
    let node = node_of(&node_id)?;
    let q = ReadQuery {
        caller: a.caller.clone(),
        node_id: node,
        delegation: a.delegation(),
        cursor: None,
        limit: None,
    };
    let CoreContent { length, body } =
        match rt.core.content(&a.token, &q).await.map_err(core_failed)? {
            Ok(c) => c,
            Err(r) => return Err(read_refused(r)),
        };
    let (tenant, app) = (a.caller.tenant_id, a.caller.app_id);
    let limiter = rt.limiter.clone();
    // The permit lives as long as the stream.
    let permit = a._permit;
    // Each chunk first waits for its app's and tenant's buckets, then for the global one; a
    // reservation that is dropped before its chunk goes (the client went away) gives its bytes
    // back, so cancelled streams leave no debt for other tenants (crate::limits).
    let stream = body.then(move |chunk| {
        let limiter = limiter.clone();
        let _keep = &permit;
        let n = chunk.as_ref().map_or(0, |b| b.len() as u64);
        async move {
            if n > 0 {
                let own = limiter.reserve_own(tenant, app, n, Instant::now());
                own.wait().await;
                let global = limiter.reserve_global(n, Instant::now());
                global.wait().await;
                own.commit();
                global.commit();
            }
            chunk
        }
    });
    let mut resp = Response::new(Body::from_stream(stream));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Some(n) = length
        && let Ok(v) = HeaderValue::from_str(&n.to_string())
    {
        h.insert(header::CONTENT_LENGTH, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[derive(Deserialize)]
pub struct ChildrenQuery {
    cursor: Option<String>,
    limit: Option<String>,
}

/// `GET /v1/nodes/{node_id}/children` (`listBoundChildren`).
pub async fn list_bound_children(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(node_id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<ChildrenQuery>,
) -> Result<Json<Value>, ApiError> {
    let a = authenticate(&rt, &headers, peer, true).await?;
    let node = node_of(&node_id)?;
    let limit = match q.limit {
        None => 100,
        Some(l) => l
            .parse::<u32>()
            .ok()
            .filter(|l| (1..=200).contains(l))
            .ok_or_else(|| bad_request("limit must be 1 to 200"))?,
    };
    if q.cursor
        .as_ref()
        .is_some_and(|c| c.len() > MAX_CURSOR_CHARS)
    {
        return Err(bad_request("the cursor is not valid"));
    }
    let r = ReadQuery {
        caller: a.caller.clone(),
        node_id: node,
        delegation: a.delegation(),
        cursor: q.cursor,
        limit: Some(limit),
    };
    match rt.core.children(&a.token, &r).await.map_err(core_failed)? {
        Ok(p) => Ok(Json(
            json!({ "items": p.items, "next_cursor": p.next_cursor }),
        )),
        Err(r) => Err(read_refused(r)),
    }
}

/// The topic pattern of the contract (`^[a-z][a-z0-9_.]{0,99}$`).
pub fn valid_topic(t: &str) -> bool {
    let b = t.as_bytes();
    !b.is_empty()
        && b.len() <= 100
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'.')
}

/// `POST /v1/events/{topic}` (`publishAppEvent`).
pub async fn publish_app_event(
    State(rt): State<Arc<RuntimeApi>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(topic): Path<String>,
    req: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = req.into_parts();
    let on = rt.config.app_events;
    let a = authenticate(&rt, &parts.headers, peer, on).await?;
    if on {
        return publish(&rt, &a, topic, &parts.headers, body).await;
    }
    if !valid_topic(&topic) {
        return Err(bad_request(
            "the topic does not match ^[a-z][a-z0-9_.]{0,99}$",
        ));
    }
    match rt
        .core
        .topic(
            &a.token,
            &TopicQuery {
                caller: a.caller.clone(),
                topic: topic.clone(),
            },
        )
        .await
        .map_err(core_failed)?
    {
        TopicAnswer::Declared => {}
        TopicAnswer::Undeclared => {
            return Err(denied(
                "the topic is not declared by this app's live manifest",
            ));
        }
        TopicAnswer::Gone => return Err(refused("the principal no longer serves")),
    }
    if content_length_over(&parts.headers, MAX_EVENT_BYTES) {
        return Err(too_large(MAX_EVENT_BYTES));
    }
    let bytes = capped_body(body, MAX_EVENT_BYTES, rt.config.caps.body_timeout).await?;
    check_event(&bytes, None).map_err(bad_request)?;
    if a.caller.environment != AppEnv::Live {
        return Err(denied("a preview publishes no events"));
    }
    Err(events_not_ready())
}

fn events_not_ready() -> ApiError {
    ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "not_implemented",
        "event delivery comes with a later release",
    )
    .hint("event_delivery_not_ready")
}

fn too_many_events(seconds: u64) -> ApiError {
    let mut e = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "too many events; try again later",
    );
    e.retry_after = Some(seconds);
    e
}

/// The one `Idempotency-Key` of a request, if any. What it may be: [`check_event`].
fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let mut all = headers.get_all("idempotency-key").iter();
    match (all.next(), all.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => match v.to_str() {
            Ok(v) => Ok(Some(v.to_owned())),
            Err(_) => Err(bad_request("the Idempotency-Key is not visible ASCII")),
        },
        _ => Err(bad_request("send one Idempotency-Key")),
    }
}

/// `publishAppEvent` with the switch of events on (see the module docs).
async fn publish(
    rt: &RuntimeApi,
    a: &Authed,
    topic: String,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    if a.caller.environment != AppEnv::Live {
        return Err(denied("a preview publishes no events"));
    }
    let (tenant, app) = (a.caller.tenant_id, a.caller.app_id);
    if let Some(seconds) = rt.limiter.count_event(tenant, app, Instant::now()) {
        return Err(too_many_events(seconds));
    }
    if !valid_topic(&topic) {
        return Err(bad_request(
            "the topic does not match ^[a-z][a-z0-9_.]{0,99}$",
        ));
    }
    let key = idempotency_key(headers)?;
    if content_length_over(headers, MAX_EVENT_BYTES) {
        return Err(too_large(MAX_EVENT_BYTES));
    }
    let bytes = capped_body(body, MAX_EVENT_BYTES, rt.config.caps.body_timeout).await?;
    check_event(&bytes, key.as_deref()).map_err(bad_request)?;
    let content =
        String::from_utf8(Vec::from(bytes)).map_err(|_| bad_request("the event is not JSON"))?;
    let trace = headers.get("traceparent").and_then(|v| v.to_str().ok());
    let q = EventQuery {
        caller: a.caller.clone(),
        topic,
        content,
        idempotency_key: key,
        trace: trace.filter(|t| is_trace(t)).map(str::to_owned),
        delegation: a.delegation(),
    };
    published(rt.core.event(&a.token, &q).await.map_err(core_failed)?)
}

/// The answer to the app for an answer of the core.
fn published(answer: EventAnswer) -> Result<Response, ApiError> {
    let conflict = |code, message: &str| ApiError::new(StatusCode::CONFLICT, code, message);
    Err(match answer {
        EventAnswer::Accepted {
            event_id,
            subscribers,
        } => {
            let body = json!({ "event_id": event_id, "subscribers": subscribers });
            return Ok((StatusCode::ACCEPTED, Json(body)).into_response());
        }
        EventAnswer::Off => events_not_ready(),
        EventAnswer::Undeclared => denied("the topic is not declared by this app's live manifest"),
        EventAnswer::AgentDelegation => {
            denied("a delegated token that carries an agent publishes no events")
        }
        EventAnswer::Gone => refused("the principal no longer serves"),
        EventAnswer::Invalid => bad_request("the event or its Idempotency-Key is not valid"),
        EventAnswer::KeyReused => conflict(
            "idempotency_key_reused",
            "the Idempotency-Key was used for another event",
        ),
        EventAnswer::TooManySubscribers => conflict(
            "conflict",
            "too many subscriptions match this topic; the event was not stored",
        )
        .hint("too_many_subscriptions"),
        EventAnswer::RateLimited { retry_after } => too_many_events(retry_after),
        EventAnswer::StorageFull { retry_after } => {
            let mut e = too_many_events(retry_after).hint("event_storage_full");
            e.message = "the space has no room for more events".into();
            e
        }
        EventAnswer::MakingRoom { retry_after } => {
            let mut e = unavailable().hint("event_not_stored");
            e.message = "old events are being removed; the event was not stored".into();
            e.retry_after = Some(retry_after);
            e
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_token_is_exchanged_once() {
        let r = ReplaySet::default();
        let t = TenantId(Uuid::now_v7());
        assert_eq!(r.first_use(t, "j1", 100, 50), FirstUse::Yes);
        assert_eq!(r.first_use(t, "j1", 100, 60), FirstUse::Replayed);
        // The same jti in another tenant is another token.
        assert_eq!(
            r.first_use(TenantId(Uuid::now_v7()), "j1", 100, 60),
            FirstUse::Yes
        );
    }

    #[test]
    fn a_tenant_fills_only_its_own_share() {
        let r = ReplaySet::default();
        let a = TenantId(Uuid::now_v7());
        let b = TenantId(Uuid::now_v7());
        for i in 0..ReplaySet::PER_TENANT {
            assert_eq!(r.first_use(a, &format!("j{i}"), 1000, 10), FirstUse::Yes);
        }
        assert_eq!(r.first_use(a, "one more", 1000, 10), FirstUse::Full);
        assert_eq!(r.first_use(b, "j0", 1000, 10), FirstUse::Yes);
        // Ended tokens make room again.
        assert_eq!(r.first_use(a, "later", 2000, 1001), FirstUse::Yes);
    }

    /// Kimi review 6: the total is a hard bound, and a tenant under its share still gets in
    /// until that bound, while a tenant over its share is refused first.
    #[test]
    fn the_replay_set_has_a_hard_bound() {
        let r = ReplaySet::with_limits(100, 10, 15);
        let big = TenantId(Uuid::now_v7());
        for i in 0..10 {
            assert_eq!(r.first_use(big, &format!("b{i}"), 1000, 10), FirstUse::Yes);
        }
        // At the total, the tenant over its share is refused first.
        assert_eq!(r.first_use(big, "b-more", 1000, 10), FirstUse::Full);
        // New tenants under their share still get in, up to the hard bound.
        let mut admitted = 0;
        for _ in 0..20 {
            let other = TenantId(Uuid::now_v7());
            if r.first_use(other, "o", 1000, 10) == FirstUse::Yes {
                admitted += 1;
            }
        }
        assert_eq!(admitted, 5);
        assert_eq!(r.len(), 15);
        // Ended tokens make room again.
        assert_eq!(r.first_use(big, "later", 3000, 2000), FirstUse::Yes);
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn bearer_needs_one_header() {
        let mut h = HeaderMap::new();
        assert!(bearer(&h).is_err());
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer abc"),
        );
        assert_eq!(bearer(&h).unwrap(), "abc");
        h.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer def"),
        );
        assert!(bearer(&h).is_err());
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert!(bearer(&h).is_err());
    }

    /// A core whose `principal` and `peer` are slow and count the calls in flight (both: a
    /// request over a cap reaches neither; Kimi review of RT-GATE, finding 3).
    struct SlowCore {
        now: std::sync::atomic::AtomicUsize,
        max: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl crate::core_api::CoreApi for SlowCore {
        async fn principal(
            &self,
            _token: &str,
            _c: &Caller,
        ) -> crate::core_api::CoreResult<PrincipalAnswer> {
            use std::sync::atomic::Ordering::SeqCst;
            let n = self.now.fetch_add(1, SeqCst) + 1;
            self.max.fetch_max(n, SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.now.fetch_sub(1, SeqCst);
            Ok(PrincipalAnswer::Gone)
        }
        async fn peer(
            &self,
            _token: &str,
            _q: &ruum_core::apps::runtime_api::wire::PeerQuery,
        ) -> crate::core_api::CoreResult<ruum_core::apps::runtime_api::wire::PeerAnswer> {
            use std::sync::atomic::Ordering::SeqCst;
            let n = self.now.fetch_add(1, SeqCst) + 1;
            self.max.fetch_max(n, SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.now.fetch_sub(1, SeqCst);
            Ok(ruum_core::apps::runtime_api::wire::PeerAnswer::Admitted)
        }
        async fn holders(
            &self,
            _: &str,
            _: &HoldersQuery,
        ) -> crate::core_api::CoreResult<HoldersAnswer> {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn exchange(
            &self,
            _: &str,
            _: &ExchangeQuery,
        ) -> crate::core_api::CoreResult<ExchangeAnswer> {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn content(
            &self,
            _: &str,
            _: &ReadQuery,
        ) -> crate::core_api::CoreResult<Result<CoreContent, Refusal>> {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn children(
            &self,
            _: &str,
            _: &ReadQuery,
        ) -> crate::core_api::CoreResult<
            Result<ruum_core::apps::runtime_api::wire::ChildPage, Refusal>,
        > {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn topic(&self, _: &str, _: &TopicQuery) -> crate::core_api::CoreResult<TopicAnswer> {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn call_api(
            &self,
            _: &str,
            _: &ruum_core::apps::runtime_api::wire::ApiCallQuery,
        ) -> crate::core_api::CoreResult<ruum_core::apps::runtime_api::wire::ApiCallAnswer>
        {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn call_done(
            &self,
            _: &str,
            _: &ruum_core::apps::runtime_api::wire::ApiCallDone,
        ) -> crate::core_api::CoreResult<ruum_core::apps::runtime_api::wire::ApiCallDoneAnswer>
        {
            Err(crate::core_api::CoreError("unused".into()))
        }
        async fn binding_token(
            &self,
            _: &str,
            _: &BindingTokenQuery,
        ) -> crate::core_api::CoreResult<BindingTokenAnswer> {
            Err(crate::core_api::CoreError("unused".into()))
        }
    }

    /// The most core calls (`peer`, then `principal`) in flight when 20 requests of one app
    /// arrive at once on an empty principal cache, with the production caller network, and
    /// how many were refused `429`.
    async fn burst(per_app: usize) -> (usize, usize) {
        use ruum_core::apps::workload_tokens::WorkloadTokenIssuer;
        use ruum_core::runtime::{Environment, WorkloadIdentity};
        const ISS: &str = "https://ruum.localhost";
        let issuer = WorkloadTokenIssuer::generate(ISS);
        let keys = token::KeySet::from_jwks(&issuer.jwks()).unwrap();
        let core = Arc::new(SlowCore {
            now: Default::default(),
            max: Default::default(),
        });
        let mut config = crate::Config::new(ISS, "ruum.internal");
        config.caps.per_app = per_app;
        let rt = Arc::new(
            crate::RuntimeApi::new(config, keys.clone(), keys, core.clone()).with_network(
                Arc::new(crate::caller::CoreCallerNetwork::new(core.clone())),
            ),
        );
        let id = WorkloadIdentity {
            tenant: TenantId(Uuid::now_v7()),
            app: ruum_core::NodeId(Uuid::now_v7()),
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        };
        let t = issuer.issue(&id).unwrap();
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", t.expose())).unwrap(),
        );
        let peer: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let mut tasks = Vec::new();
        for _ in 0..20 {
            let (rt, h) = (rt.clone(), h.clone());
            tasks.push(tokio::spawn(async move {
                authenticate(&rt, &h, peer, false)
                    .await
                    .err()
                    .map(|e| e.status)
            }));
        }
        let mut limited = 0;
        for t in tasks {
            if t.await.unwrap() == Some(StatusCode::TOO_MANY_REQUESTS) {
                limited += 1;
            }
        }
        (core.max.load(std::sync::atomic::Ordering::SeqCst), limited)
    }

    /// Kimi review 2: the caps come before the core call, so requests over the app's cap never
    /// reach the core, also on an empty principal cache. Positive control: with a cap of 32,
    /// the same burst reaches the core more than twice at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn requests_over_a_cap_never_reach_the_core() {
        let (max, limited) = burst(2).await;
        assert!(max <= 2, "{max} core calls at once");
        assert!(limited >= 1, "nothing was refused");
        let (max, limited) = burst(32).await;
        assert!(
            max > 2,
            "the positive control reached the core only {max} at once"
        );
        assert_eq!(limited, 0);
    }

    /// Each answer of the core as the app sees it. Only an accepted event is a `2xx`.
    #[test]
    fn answers_of_a_publish() {
        let ok = published(EventAnswer::Accepted {
            event_id: Uuid::now_v7(),
            subscribers: 0,
        });
        assert_eq!(ok.unwrap().status(), StatusCode::ACCEPTED);
        let retry_after = 7;
        for (answer, status, code, hint, retry) in [
            (
                EventAnswer::Off,
                501,
                "not_implemented",
                Some("event_delivery_not_ready"),
                None,
            ),
            (
                EventAnswer::Undeclared,
                403,
                "permission_denied",
                None,
                None,
            ),
            (
                EventAnswer::AgentDelegation,
                403,
                "permission_denied",
                None,
                None,
            ),
            (EventAnswer::Invalid, 400, "bad_request", None, None),
            (
                EventAnswer::KeyReused,
                409,
                "idempotency_key_reused",
                None,
                None,
            ),
            (
                EventAnswer::TooManySubscribers,
                409,
                "conflict",
                Some("too_many_subscriptions"),
                None,
            ),
            (
                EventAnswer::RateLimited { retry_after },
                429,
                "rate_limited",
                None,
                Some(7),
            ),
            (
                EventAnswer::StorageFull { retry_after },
                429,
                "rate_limited",
                Some("event_storage_full"),
                Some(7),
            ),
            (
                EventAnswer::MakingRoom { retry_after },
                503,
                "unavailable",
                Some("event_not_stored"),
                Some(7),
            ),
        ] {
            let what = format!("{answer:?}");
            let e = published(answer).unwrap_err();
            let got = (e.status.as_u16(), e.code, e.hint, e.retry_after);
            assert_eq!(got, (status, code, hint, retry), "{what}");
        }
        assert_eq!(
            published(EventAnswer::Gone).unwrap_err().status.as_u16(),
            401
        );
    }

    #[test]
    fn topics_follow_the_pattern() {
        assert!(valid_topic("orders.created"));
        assert!(valid_topic("a"));
        for bad in ["", "Orders", "1x", "a-b", "a/b", &"a".repeat(101)] {
            assert!(!valid_topic(bad), "{bad}");
        }
    }
}
