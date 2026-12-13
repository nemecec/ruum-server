//! Authentication of requests: the session cookie of the web UI (with the CSRF double submit),
//! or a bearer token (a Ruum access token of a user, an agent or a share link). The extractors
//! turn this, the `Ruum-Tenant` header and the `Idempotency-Key` header into a
//! [`ruum_core::Context`].
//!
//! - [`RequestContext`]: the caller in one tenant (the tenant of the token, or the `Ruum-Tenant`
//!   header of a user who is a member or guest there). Use it for node, upload, tag, agent,
//!   change, search and app password calls.
//! - [`Principal`]: the caller without a tenant (`getMe`, `listTenants`, ...). Use
//!   [`tenant_context`] for the `/v1/tenants/{tenant_id}` routes.
//! - [`MaybePrincipal`]: the caller if signed in, for public routes that act on a session.
//!
//! A missing or invalid credential is `401 unauthenticated` with
//! `WWW-Authenticate: Bearer resource_metadata="<origin>/.well-known/oauth-protected-resource"`,
//! so MCP clients find the authorization server (RFC 9728).
//!
//! Owned by the identity + tenants + agents area.

use crate::error::render;
use crate::state::AppState;
use crate::{IDEMPOTENCY_HEADER, TENANT_HEADER};
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::response::{IntoResponse, Response};
use ruum_core::audit::events::{self, ClientInfo};
use ruum_core::identity::{Authenticated, CSRF_HEADER, SESSION_COOKIE, auth, unauthenticated};
use ruum_core::tenants::MemberRole;
use ruum_core::{ApiError, Context, Error, ErrorCode, TenantId};

/// The context of an authenticated request in one tenant.
pub struct RequestContext(pub Context);

/// The authenticated caller, before a tenant is chosen.
pub struct Principal(pub Authenticated);

/// The caller if the request has valid credentials; `None` without credentials. Invalid
/// credentials are still refused with `401`.
pub struct MaybePrincipal(pub Option<Authenticated>);

/// The rejection of the extractors: the standard error JSON, with `WWW-Authenticate` on `401`.
pub struct AuthRejection {
    error: Error,
    resource_metadata: String,
}

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        let api = self.error.to_api();
        let unauthorized = api.code.http_status() == 401;
        let mut res = render(api);
        if unauthorized
            && let Ok(v) = HeaderValue::from_str(&www_authenticate(&self.resource_metadata))
        {
            res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        res
    }
}

/// The `WWW-Authenticate` value of a `401`.
pub fn www_authenticate(resource_metadata: &str) -> String {
    format!("Bearer resource_metadata=\"{resource_metadata}\"")
}

/// The URL of the protected resource metadata of this API.
pub fn resource_metadata_url(state: &AppState) -> String {
    format!(
        "{}/.well-known/oauth-protected-resource",
        state.config.public_url.trim_end_matches('/')
    )
}

impl AuthRejection {
    fn new(state: &AppState, error: Error) -> Self {
        Self {
            error,
            resource_metadata: resource_metadata_url(state),
        }
    }
}

/// The value of one cookie of the request.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_string())
}

/// The `Ruum-Tenant` header, if any. A value that is not a UUID is `bad_request`.
pub fn tenant_header(headers: &HeaderMap) -> Result<Option<TenantId>, Error> {
    match headers.get(TENANT_HEADER) {
        None => Ok(None),
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .map(Some)
            .ok_or_else(|| {
                Error::Api(
                    ApiError::new(
                        ErrorCode::BadRequest,
                        "the Ruum-Tenant header is not a UUID",
                    )
                    .with_hint("send the tenant ID from GET /v1/tenants"),
                )
            }),
    }
}

/// The `Idempotency-Key` header, if any.
pub fn idempotency_key(headers: &HeaderMap) -> Option<String> {
    headers
        .get(IDEMPOTENCY_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn is_safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Authenticates the request: a bearer token first, then the session cookie. `Ok(None)` when
/// the request has no credentials.
pub async fn authenticate(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Option<Authenticated>, Error> {
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let value = value.to_str().unwrap_or_default().trim();
        let token = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                unauthenticated(
                    "the Authorization header must be `Bearer <token>`",
                    "send a Ruum access token from POST /v1/oauth/token",
                )
            })?;
        let audience = state.services.tokens.audience().to_string();
        return auth::authenticate_bearer(&state.services, token, &audience)
            .await
            .map(Some);
    }
    let Some(secret) = cookie(headers, SESSION_COOKIE).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let who = auth::authenticate_session(&state.services, &secret).await?;
    if !is_safe(method) {
        // The header must carry the CSRF value of this session (decision 0002-3). Comparing it
        // only with the `ruum_csrf` cookie is not enough: a sibling host can set that cookie
        // (cookie tossing), and then a forged header and cookie would match each other.
        let header_value = headers
            .get(CSRF_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let expected = ruum_core::identity::csrf_token(&secret);
        if header_value.is_empty()
            || !ruum_core::identity::secret::constant_time_eq(
                header_value.as_bytes(),
                expected.as_bytes(),
            )
        {
            return Err(Error::Api(
                ApiError::new(ErrorCode::PermissionDenied, "the CSRF check failed")
                    .with_hint("send the value of the ruum_csrf cookie in the Ruum-Csrf header"),
            ));
        }
    }
    Ok(Some(who))
}

/// The context of `who` in `tenant` (a path parameter such as `/v1/tenants/{tenant_id}`).
/// Credentials bound to another tenant are refused; a user must be a member or guest there.
pub async fn tenant_context(
    state: &AppState,
    who: &Authenticated,
    tenant: TenantId,
    headers: &HeaderMap,
) -> Result<Context, Error> {
    if who.bound_tenant.is_some_and(|b| b != tenant) {
        return Err(Error::not_found("tenant"));
    }
    let ctx =
        auth::context_for(&state.services, who, Some(tenant), idempotency_key(headers)).await?;
    note_session_use(state, who, &ctx).await?;
    crate::names::note_tenant(&ctx);
    Ok(ctx)
}

tokio::task_local! {
    /// The client of the request being served ([`client_info`]), set by [`crate::router`].
    static CLIENT: ClientInfo;
}

/// Runs `f` with `client` as the client of the request ([`current_client`]).
pub async fn with_client<F: std::future::Future>(client: ClientInfo, f: F) -> F::Output {
    CLIENT.scope(client, f).await
}

/// The client of the request being served (IP and user agent, for audit entries); empty outside
/// a request of [`crate::router`].
pub fn current_client() -> ClientInfo {
    CLIENT.try_with(Clone::clone).unwrap_or_default()
}

/// The client of a request for the audit log: the client IP (as [`crate::limits::client_ip`]
/// finds it: the peer, or the last `X-Forwarded-For` address that a local proxy added) and the
/// `User-Agent` header. Without a known peer (tests that call the router directly) the IP is
/// `None`.
pub fn client_info(extensions: Option<&axum::http::Extensions>, headers: &HeaderMap) -> ClientInfo {
    let ip = extensions
        .and_then(|e| e.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>())
        .map(|c| crate::limits::client_ip(c.0.ip(), headers).to_string());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    ClientInfo { ip, user_agent }
}

/// Records the first use of a web session in a tenant (decision 0003-4, contract need C-14).
///
/// Only for a session cookie, in a tenant that is not the user's home tenant (the sign-in wrote
/// `auth.login` there), where the user is a member, admin or owner. It writes the
/// `session_tenants` marker and one `auth.login` with `via: session_first_use`, IP and user
/// agent, in one transaction in that tenant. A guest gets no row and no marker, so a host does
/// not learn when a guest is active. A failed write fails the request (design 15). Pairs that
/// are done are kept in [`crate::state::SessionsSeen`]; a guest is not kept, so a later
/// promotion to member is recorded.
pub async fn note_session_use(
    state: &AppState,
    who: &Authenticated,
    ctx: &Context,
) -> Result<(), Error> {
    let (Some(session), Some(user)) = (who.session_id, who.user()) else {
        return Ok(());
    };
    if state.sessions_seen.contains(session, ctx.tenant) {
        return Ok(());
    }
    let home = state.services.identity.get_user(user).await?.home_tenant_id;
    if home == ctx.tenant {
        state.sessions_seen.insert(session, ctx.tenant);
        return Ok(());
    }
    match state.services.tenants.role_of(ctx.tenant, user).await? {
        Some(r) if r >= MemberRole::Member => {
            events::session_first_use(
                state.services.audit.as_ref(),
                ctx.tenant,
                user,
                session,
                &current_client(),
            )
            .await?;
            state.sessions_seen.insert(session, ctx.tenant);
        }
        _ => {}
    }
    Ok(())
}

impl FromRequestParts<AppState> for Principal {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match authenticate(state, &parts.method, &parts.headers).await {
            Ok(Some(who)) => {
                crate::names::note_signed_in(who.actor.actor.kind);
                Ok(Principal(who))
            }
            Ok(None) => Err(AuthRejection::new(
                state,
                unauthenticated(
                    "this endpoint needs sign-in",
                    "sign in at /v1/auth/login, or send a bearer access token",
                ),
            )),
            Err(e) => Err(AuthRejection::new(state, e)),
        }
    }
}

impl OptionalFromRequestParts<AppState> for Principal {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Option<Self>, Self::Rejection> {
        authenticate(state, &parts.method, &parts.headers)
            .await
            .map(|o| o.map(Principal))
            .map_err(|e| AuthRejection::new(state, e))
    }
}

impl FromRequestParts<AppState> for MaybePrincipal {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        authenticate(state, &parts.method, &parts.headers)
            .await
            .map(MaybePrincipal)
            .map_err(|e| {
                // On the public query route a core-pool timeout of the lookup is `504
                // statement_timeout` (card PUBQ-2, T-247).
                let e = if ruum_core::db_pool::scoped_public_core_timeouts().is_some() {
                    ruum_core::db_pool::map_public_timeout(e)
                } else {
                    e
                };
                AuthRejection::new(state, e)
            })
    }
}

impl FromRequestParts<AppState> for RequestContext {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Principal(who) =
            <Principal as FromRequestParts<AppState>>::from_request_parts(parts, state).await?;
        let tenant = tenant_header(&parts.headers).map_err(|e| AuthRejection::new(state, e))?;
        let ctx = auth::context_for(
            &state.services,
            &who,
            tenant,
            idempotency_key(&parts.headers),
        )
        .await
        .map_err(|e| AuthRejection::new(state, e))?;
        note_session_use(state, &who, &ctx)
            .await
            .map_err(|e| AuthRejection::new(state, e))?;
        crate::names::note_tenant(&ctx);
        Ok(RequestContext(ctx))
    }
}

/// Refuses share-link bearers with `user_required`: they can call only the node reads.
pub fn refuse_share_link(who: &Authenticated) -> Result<(), Error> {
    if who.actor.actor.kind == ruum_core::PrincipalKind::ShareLink {
        Err(Error::user_required())
    } else {
        Ok(())
    }
}

/// The signed-in user of an operation marked `x-ruum-user-only`: agents, apps and share-link
/// bearers get `user_required`.
pub fn require_user(who: &Authenticated) -> Result<ruum_core::UserId, Error> {
    if who.actor.is_user() && who.scope.is_none() {
        Ok(ruum_core::UserId(who.actor.actor.id.0))
    } else {
        Err(Error::user_required())
    }
}

/// A JSON request body. A body that is not valid JSON is `400 bad_request`; JSON that does not
/// fit the type is `422 validation_failed`; both with the standard error body. Any area may use
/// it in place of `axum::Json` for request bodies.
pub struct JsonBody<T>(pub T);

impl<T, S> axum::extract::FromRequest<S> for JsonBody<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|e| e.into_response())?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
            render(
                ApiError::new(
                    ErrorCode::BadRequest,
                    format!("the body is not valid JSON: {e}"),
                )
                .with_hint("send a JSON object with Content-Type: application/json"),
            )
        })?;
        serde_json::from_value(value).map(JsonBody).map_err(|e| {
            render(
                ApiError::new(
                    ErrorCode::ValidationFailed,
                    format!("the body is not valid: {e}"),
                )
                .with_hint("see the request schema in contracts/openapi.yaml"),
            )
        })
    }
}

/// Query parameters. Parameters that do not fit the type are `400 bad_request` with the
/// standard error body.
pub struct QueryParams<T>(pub T);

impl<T, S> FromRequestParts<S> for QueryParams<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let q = parts.uri.query().unwrap_or_default();
        axum::extract::Query::<T>::try_from_uri(&parts.uri)
            .map(|axum::extract::Query(v)| QueryParams(v))
            .map_err(|e| {
                render(
                    ApiError::new(
                        ErrorCode::BadRequest,
                        format!("the query parameters are not valid: {}", e.body_text()),
                    )
                    .with_hint(if q.is_empty() {
                        "add the required query parameters".to_string()
                    } else {
                        "see the parameters in contracts/openapi.yaml".to_string()
                    }),
                )
            })
    }
}

/// The paging parameters of lists (`cursor`, `limit`).
#[derive(Debug, Default, serde::Deserialize)]
pub struct Paging {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

impl Paging {
    /// The page request; `limit` must be 1 to 1000.
    pub fn page(&self) -> Result<ruum_core::PageRequest, Error> {
        if self
            .limit
            .is_some_and(|l| l == 0 || l > ruum_core::paging::MAX_PAGE_SIZE)
        {
            return Err(Error::Api(ApiError::new(
                ErrorCode::BadRequest,
                "limit must be 1 to 1000",
            )));
        }
        Ok(ruum_core::PageRequest {
            cursor: self.cursor.clone().map(ruum_core::Cursor),
            limit: self.limit,
        })
    }
}

/// The largest request body that the idempotency layer keeps a key for. Larger writes (content
/// uploads) run without the replay guard; chunk uploads are idempotent by their hash.
const IDEMPOTENT_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// The response headers that a replay sends again.
const REPLAYED_HEADERS: &[&str] = &["content-type", "location", "etag", "cache-control"];

/// The tenant of a `/v1/tenants/{tenant_id}/...` path, if the path is one.
fn path_tenant(path: &str) -> Option<TenantId> {
    path.strip_prefix("/v1/tenants/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

/// Gives the key up when the request does not finish: the handler panicked or the client went
/// away (the future is dropped). Without it the key would stay "running" and every retry would
/// get `409 conflict` until it expires.
struct AbandonOnDrop {
    store: std::sync::Arc<dyn ruum_core::identity::idempotency::IdempotencyStore>,
    key: Option<ruum_core::identity::idempotency::KeyRef>,
}

impl AbandonOnDrop {
    /// The request finished; the caller stores or abandons the key itself.
    fn disarm(&mut self) {
        self.key = None;
    }
}

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        if let Some(key) = self.key.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let store = self.store.clone();
            rt.spawn(async move {
                if let Err(e) = store.abandon(&key).await {
                    tracing::warn!(error = %e, "could not give up an idempotency key");
                }
            });
        }
    }
}

/// A write whose body the idempotency layer must not hash or store: `computeAppPseudonym`
/// (`POST /v1/apps/{id}/pseudonyms`, card O-2). Its body holds the personal value, and an
/// unkeyed hash of it in `idempotency_keys` would let a reader of the table test guessed values
/// offline (decision 0006-8: the value is never stored). The operation writes only an audit
/// entry, so a retry is harmless (it counts once more against the rate limit).
///
/// Also `setAppSecret` (`PUT /v1/apps/{id}/secrets/{name}`, card W-4): its body holds a secret
/// value, which is stored only sealed. It sets an absolute value, so a retry stores the same
/// value again.
fn keeps_no_request_hash(method: &Method, path: &str) -> bool {
    let tail = path
        .strip_prefix("/v1/apps/")
        .and_then(|rest| rest.split_once('/'))
        .map(|(_, tail)| tail.trim_end_matches('/'));
    match (method, tail) {
        (&Method::POST, Some("pseudonyms")) => true,
        (&Method::PUT, Some(t)) => t
            .strip_prefix("secrets/")
            .is_some_and(|name| !name.is_empty() && !name.contains('/')),
        _ => false,
    }
}

/// The platform admin console (`/v1/platform/...`, card ADMIN-1) runs outside the idempotency
/// layer. A stored answer is keyed by tenant and user, not by the credential: a replay would
/// hand an admin's answer to the same user's bearer token or other identity, without the
/// handler's platform admin check (Kimi review of ADMIN-1, finding 1). Its only write sets
/// absolute values, so a retry without a key is harmless.
///
/// The public read routes (`/v1/public/...`, `queryPublicDatabase`) run outside it too: they
/// write nothing and the contract takes no `Idempotency-Key` there. The layer would look up the
/// caller's session and claim a key on the core pool before the route's public timeout scope
/// (`ruum_core::db_pool::with_public_core_timeouts`), without its statement and lock timeouts
/// (Kimi re-check 3 of PUBQ-2).
fn outside_idempotency(path: &str) -> bool {
    path.starts_with("/v1/platform/")
        || path.starts_with("/v1/issue-receipts/")
        || path.starts_with("/v1/public/")
}

/// The idempotency layer (`Idempotency-Key`, table `idempotency_keys`). For a write with the
/// header from an authenticated caller it claims the key, runs the request and stores the
/// response; a retry with the same request gets the stored response, another request with the
/// same key gets `409 idempotency_key_reused`. Requests without the header pass through.
///
/// - A request whose size is not known to be at most 16 MiB (no `Content-Length`, or a larger
///   one) runs without the replay guard, so a large chunked upload is never refused for its key.
/// - A response that holds a secret shown once is not kept (see
///   `ruum_core::identity::idempotency::storable`); a retry gets `409 conflict`.
/// - A handler that panics, or a client that goes away, gives the key up.
/// - `computeAppPseudonym` and `setAppSecret` run without the replay guard
///   ([`keeps_no_request_hash`]).
pub async fn idempotency(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::body::HttpBody as _;
    use ruum_core::identity::idempotency::{
        Begin, KeyRef, StoredResponse, check_key, request_hash,
    };
    let Some(key) = idempotency_key(req.headers()) else {
        return next.run(req).await;
    };
    if is_safe(req.method())
        || keeps_no_request_hash(req.method(), req.uri().path())
        || outside_idempotency(req.uri().path())
    {
        return next.run(req).await;
    }
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let size = declared.or_else(|| req.body().size_hint().exact());
    if size.is_none_or(|n| n > IDEMPOTENT_BODY_LIMIT as u64) {
        return next.run(req).await;
    }
    let who = match authenticate(&state, req.method(), req.headers()).await {
        Ok(Some(w)) => w,
        Ok(None) => return next.run(req).await,
        Err(e) => return AuthRejection::new(&state, e).into_response(),
    };
    if let Err(e) = check_key(&key) {
        return crate::error::HttpError(e).into_response();
    }
    let requested = match tenant_header(req.headers()) {
        Ok(t) => t.or_else(|| path_tenant(req.uri().path())),
        // The handler answers the bad header.
        Err(_) => return next.run(req).await,
    };
    let tenant = match who.bound_tenant {
        Some(t) => t,
        None => {
            let Some(u) = who.user() else {
                return next.run(req).await;
            };
            // The tenant of the request when the caller is in it; else the home tenant. A
            // tenant the caller is not in is answered by the handler, and keeps no key there.
            let in_requested = match requested {
                Some(t) => auth::context_for(&state.services, &who, Some(t), None)
                    .await
                    .ok()
                    .map(|c| c.tenant),
                None => None,
            };
            match in_requested {
                Some(t) => t,
                None if requested.is_some() => return next.run(req).await,
                None => match state.services.identity.get_user(u).await {
                    Ok(user) => user.home_tenant_id,
                    Err(e) => return crate::error::HttpError(e).into_response(),
                },
            }
        }
    };
    let (parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, IDEMPOTENT_BODY_LIMIT).await {
        Ok(b) => b,
        Err(_) => {
            return render(ApiError::new(
                ErrorCode::PayloadTooLarge,
                "the request body is larger than its Content-Length",
            ));
        }
    };
    let uri = parts.uri.to_string();
    let tenant_value = parts
        .headers
        .get(TENANT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let hash = request_hash(parts.method.as_str(), &uri, tenant_value.as_deref(), &bytes);
    let key_ref = KeyRef {
        tenant,
        actor: who.actor.actor.id.0,
        key,
    };
    let store = state.services.idempotency.clone();
    match store
        .begin(&key_ref, parts.method.as_str(), parts.uri.path(), hash)
        .await
    {
        Ok(Begin::Replay(stored)) => {
            let mut res = Response::new(axum::body::Body::from(stored.body));
            *res.status_mut() = axum::http::StatusCode::from_u16(stored.status).unwrap_or_default();
            for (k, v) in stored.headers {
                if let (Ok(k), Ok(v)) = (
                    axum::http::HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    res.headers_mut().insert(k, v);
                }
            }
            res.headers_mut()
                .insert("idempotent-replayed", HeaderValue::from_static("true"));
            return res;
        }
        Ok(Begin::Fresh) => {}
        Err(e) => return crate::error::HttpError(e).into_response(),
    }
    let mut guard = AbandonOnDrop {
        store: store.clone(),
        key: Some(key_ref.clone()),
    };
    let req = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    let res = next.run(req).await;
    let (rparts, rbody) = res.into_parts();
    let rbytes = match axum::body::to_bytes(rbody, usize::MAX).await {
        Ok(b) => b,
        // The body failed: the guard gives the key up.
        Err(_) => {
            return crate::error::HttpError(Error::Internal("the response failed".into()))
                .into_response();
        }
    };
    guard.disarm();
    if rparts.status.is_server_error() {
        if let Err(e) = store.abandon(&key_ref).await {
            tracing::warn!(error = %e, "could not give up an idempotency key");
        }
    } else {
        let stored = StoredResponse {
            status: rparts.status.as_u16(),
            headers: rparts
                .headers
                .iter()
                .filter(|(k, _)| REPLAYED_HEADERS.contains(&k.as_str()))
                .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.to_string(), v.to_string())))
                .collect(),
            body: rbytes.to_vec(),
        };
        // The store keeps no secret: a response with one is kept as `409 conflict`.
        if let Err(e) = store.finish(&key_ref, &stored).await {
            tracing::warn!(error = %e, "could not store an idempotent response");
        }
    }
    Response::from_parts(rparts, axum::body::Body::from(rbytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_parsed() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; ruum_session=abc; ruum_csrf=x"),
        );
        assert_eq!(cookie(&h, "ruum_session").as_deref(), Some("abc"));
        assert_eq!(cookie(&h, "ruum_csrf").as_deref(), Some("x"));
        assert_eq!(cookie(&h, "nope"), None);
    }

    /// Kimi re-check 3 of PUBQ-2: the public read route runs outside the idempotency layer, so
    /// no session lookup or key claim happens before its public timeout scope.
    #[test]
    fn the_public_query_route_is_outside_idempotency() {
        let id = "0190b6c4-5f3e-7cc1-9a4b-1f2e3d4c5b6a";
        assert!(outside_idempotency(&format!(
            "/v1/public/tenants/{id}/databases/{id}/query"
        )));
        assert!(!outside_idempotency(&format!("/v1/databases/{id}/query")));
        assert!(!outside_idempotency("/v1/publications"));
    }

    #[test]
    fn the_pseudonym_route_keeps_no_request_hash() {
        let id = "0190b6c4-5f3e-7cc1-9a4b-1f2e3d4c5b6a";
        assert!(keeps_no_request_hash(
            &Method::POST,
            &format!("/v1/apps/{id}/pseudonyms")
        ));
        // Every other write keeps the replay guard.
        assert!(!keeps_no_request_hash(
            &Method::PUT,
            &format!("/v1/apps/{id}/pseudonyms")
        ));
        // setAppSecret (card W-4): its body holds a secret value.
        assert!(keeps_no_request_hash(
            &Method::PUT,
            &format!("/v1/apps/{id}/secrets/STRIPE_KEY")
        ));
        for (method, path) in [
            (
                Method::POST,
                format!("/v1/apps/{id}/secrets/STRIPE_KEY/rotate"),
            ),
            (Method::DELETE, format!("/v1/apps/{id}/secrets/STRIPE_KEY")),
            (Method::PUT, format!("/v1/apps/{id}/secrets")),
            (Method::PUT, format!("/v1/apps/{id}/settings")),
        ] {
            assert!(!keeps_no_request_hash(&method, &path), "{method} {path}");
        }
        for path in [
            format!("/v1/apps/{id}/telemetry-fields/confirm"),
            format!("/v1/apps/{id}/deployments"),
            format!("/v1/apps/{id}"),
            "/v1/apps".to_string(),
            format!("/v1/nodes/{id}/pseudonyms"),
        ] {
            assert!(!keeps_no_request_hash(&Method::POST, &path), "{path}");
        }
    }

    #[test]
    fn the_path_tenant_is_found() {
        let t = TenantId::new();
        assert_eq!(path_tenant(&format!("/v1/tenants/{t}/members")), Some(t));
        assert_eq!(path_tenant(&format!("/v1/tenants/{t}")), Some(t));
        assert_eq!(path_tenant("/v1/tenants"), None);
        assert_eq!(path_tenant("/v1/agents"), None);
    }

    #[test]
    fn a_bad_tenant_header_is_bad_request() {
        let mut h = HeaderMap::new();
        h.insert(TENANT_HEADER, HeaderValue::from_static("not-a-uuid"));
        let e = tenant_header(&h).unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::BadRequest);
    }
}
