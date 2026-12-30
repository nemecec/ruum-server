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

/// The value of one cookie of the request. Splits raw header bytes on `;` so non-ASCII bytes in
/// an unrelated cookie do not hide other cookies on the same header.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let target = name.as_bytes();
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|v| v.as_bytes().split(|&b| b == b';'))
        .filter_map(|pair| {
            let pair = pair.trim_ascii();
            let eq = pair.iter().position(|&b| b == b'=')?;
            Some((pair[..eq].trim_ascii(), pair[eq + 1..].trim_ascii()))
        })
        .find(|(k, _)| *k == target)
        .and_then(|(_, v)| std::str::from_utf8(v).ok())
        .map(str::to_string)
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

/// Set by a handler as an extension of its answer: the request wrote nothing, so the idempotency
/// layer keeps no answer and gives the key up; a retry runs again. `queryDatabase` sets it for a
/// read and for a refused or failed statement: its answer holds data of the tenant's own database,
/// which must not enter the platform database (card IDEMP-1, WEB-2). [`crate::error::render`] sets it
/// for a refusal that the client repairs before it sends the same request again
/// (`ruum_core::ApiError::send_again`, card REVIEW-46).
#[derive(Clone, Copy, Debug)]
pub struct NothingWritten;

/// Ends the key when the handler panics: it is given up, so a retry runs again; or it stays taken
/// when the write is known to be committed ([`end_failed`]). A drop for another reason
/// (the time limit of a request whose client went away, the end of the process) leaves the key
/// taken: the write may be committed, and a retry must not write a second time (card IDEMP-1,
/// WEB-4).
struct EndOnPanic {
    store: std::sync::Arc<dyn ruum_core::identity::idempotency::IdempotencyStore>,
    key: ruum_core::identity::idempotency::KeyRef,
    commit: ruum_core::identity::idempotency::CommitMark,
}

impl Drop for EndOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let (store, key) = (self.store.clone(), self.key.clone());
            let committed = self.commit.is_set();
            rt.spawn(async move { end_failed(&*store, &key, committed, 500).await });
        }
    }
}

/// Ends the key of a request without an answer to keep: gives it up, or, when its write is known
/// to be committed, keeps `409 conflict` for a retry (card IDEMP-1).
async fn end_failed(
    store: &dyn ruum_core::identity::idempotency::IdempotencyStore,
    key: &ruum_core::identity::idempotency::KeyRef,
    committed: bool,
    status: u16,
) {
    let ended = if committed {
        let answer = ruum_core::identity::idempotency::failed_after_commit(status);
        store.finish(key, &answer).await
    } else {
        store.abandon(key).await
    };
    if let Err(e) = ended {
        tracing::warn!(error = %e, committed, "could not end an idempotency key");
    }
}

/// How long a write with a key may still run after its client went away. Provisional: long
/// enough for every operation of today, not measured. After it the write is stopped and its key
/// stays taken.
const AFTER_CLIENT_LEFT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The same for a publish and for the restore of a version: a release goes on in a task of its own
/// whatever happens here (card PUBLISH-2), and its migrations can take longer than
/// [`AFTER_CLIENT_LEFT`]. So its key waits for its answer, and a retry gets that answer.
/// Provisional, not measured.
const AFTER_CLIENT_LEFT_RELEASE: std::time::Duration = std::time::Duration::from_secs(2 * 60 * 60);

/// How long the write at `path` may still run after its client went away.
fn after_client_left(path: &str) -> std::time::Duration {
    let release =
        path.ends_with("/publish") || (path.contains("/versions/") && path.ends_with("/restore"));
    if release {
        AFTER_CLIENT_LEFT_RELEASE
    } else {
        AFTER_CLIENT_LEFT
    }
}

/// How many writes may go on after their client went away: of one caller, and in this process.
/// Without a limit a caller could start writes and disconnect, and each would hold its body (up to
/// [`IDEMPOTENT_BODY_LIMIT`]) and its place in the queue for the database. A write over the limit
/// stops when its client goes away, and its key stays taken. Provisional, not measured.
const LEFT_WRITES_PER_CALLER: usize = 32;
const LEFT_WRITES: usize = 256;

/// The writes whose client went away, by caller.
static LEFT: std::sync::Mutex<std::collections::BTreeMap<uuid::Uuid, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The place of one write in [`LEFT`] while it lives.
struct LeftWrite(uuid::Uuid);

impl LeftWrite {
    /// `None` when the caller or the process has too many.
    fn take(caller: uuid::Uuid) -> Option<Self> {
        let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        let own = left.get(&caller).copied().unwrap_or(0);
        if own >= LEFT_WRITES_PER_CALLER || left.values().sum::<usize>() >= LEFT_WRITES {
            return None;
        }
        left.insert(caller, own + 1);
        Some(LeftWrite(caller))
    }
}

impl Drop for LeftWrite {
    fn drop(&mut self) {
        let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = left.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                left.remove(&self.0);
            }
        }
    }
}

/// The writes that run in tasks of their own, for [`keyed_writes_done`].
static KEYED_WRITES: std::sync::LazyLock<tokio::sync::watch::Sender<usize>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::Sender::new(0));

/// Counts one write in [`KEYED_WRITES`] while it lives.
struct KeyedWrite;

impl KeyedWrite {
    fn start() -> Self {
        KEYED_WRITES.send_modify(|n| *n += 1);
        KeyedWrite
    }
}

impl Drop for KeyedWrite {
    fn drop(&mut self) {
        KEYED_WRITES.send_modify(|n| *n -= 1);
    }
}

/// Resolves when no write with an idempotency key runs. The server waits for it at shutdown,
/// within its grace time: a write whose client went away has no connection that the drain sees.
pub async fn keyed_writes_done() {
    let _ = KEYED_WRITES.subscribe().wait_for(|n| *n == 0).await;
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
///
/// So do all other writes that need no sign-in (`security: []` in the contract; a test compares
/// this list with it). The layer authenticates before the handler, so an ended session in the
/// browser would refuse a share link that anybody may open (card IDEMP-1, WEB-3).
fn outside_idempotency(path: &str) -> bool {
    path.starts_with("/v1/platform/")
        || path.starts_with("/v1/issue-receipts/")
        || path.starts_with("/v1/public/")
        || matches!(
            path,
            "/v1/share-links/resolve"
                | "/v1/invitations/preview"
                | "/v1/oauth/register"
                | "/v1/oauth/token"
        )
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
/// - The request runs in a task of its own from the claim of the key to the stored answer. When
///   the client goes away, or the server's request timeout ends the wait, the write still ends
///   and stores its answer, so a retry gets that answer and writes nothing twice. The time and the
///   number of such writes are limited ([`after_client_left`], [`LEFT_WRITES_PER_CALLER`]).
/// - A server error and a handler that panics give the key up. So does an answer marked
///   [`NothingWritten`]. But when the write is known to be committed
///   (`ruum_core::identity::idempotency::write_committed`), the key stays taken and a retry gets
///   `409 conflict`.
/// - `computeAppPseudonym` and `setAppSecret` run without the replay guard
///   ([`keeps_no_request_hash`]).
pub async fn idempotency(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::body::HttpBody as _;
    use ruum_core::identity::idempotency::{KeyRef, check_key, request_hash};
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
    let left_for = after_client_left(parts.uri.path());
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
    let caller = key_ref.actor;
    let store = state.services.idempotency.clone();
    let req = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    // `here` lives as long as somebody waits for the answer.
    let (here, gone) = tokio::sync::oneshot::channel::<()>();
    let running = KeyedWrite::start();
    let work = async move {
        let _running = running;
        let client_left = async move {
            let _ = gone.await;
            // Held until the write ends (then this future is dropped).
            let Some(_left) = LeftWrite::take(caller) else {
                return "too many writes go on without their clients";
            };
            tokio::time::sleep(left_for).await;
            "it ran long after its client went away"
        };
        tokio::select! {
            res = run_claimed(store, key_ref, hash, req, next) => res,
            why = client_left => {
                tracing::warn!(why, "stopped a write whose client went away; its key stays taken");
                render(ApiError::new(ErrorCode::Unavailable, "the request took too long"))
            }
        }
    };
    // The task keeps the client (audit entries) and the freshness floor of the request.
    let work = with_client(current_client(), ruum_core::authz::in_current_request(work));
    let answer = tokio::spawn(crate::error::detached(work)).await;
    drop(here);
    answer.unwrap_or_else(|_| {
        crate::error::HttpError(Error::Internal("the request was stopped".into())).into_response()
    })
}

/// Claims `key`, runs the request and stores its answer; or gives the stored answer.
async fn run_claimed(
    store: std::sync::Arc<dyn ruum_core::identity::idempotency::IdempotencyStore>,
    key: ruum_core::identity::idempotency::KeyRef,
    hash: [u8; 32],
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use ruum_core::identity::idempotency::{Begin, CommitMark, StoredResponse, replayable};
    // Copies: a borrow of the request over an `await` would make this future not `Send` (the
    // body is not `Sync`), and it runs in a spawned task.
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match store.begin(&key, method.as_str(), &path, hash).await {
        Ok(Begin::Replay(stored)) => {
            let stored = replayable(&path, stored);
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
    let commit = CommitMark::default();
    let _guard = EndOnPanic {
        store: store.clone(),
        key: key.clone(),
        commit: commit.clone(),
    };
    let res = commit.watch(next.run(req)).await;
    let (rparts, rbody) = res.into_parts();
    let rbytes = match axum::body::to_bytes(rbody, usize::MAX).await {
        Ok(b) => b,
        Err(_) => {
            // A success that lost its body has written.
            let committed = commit.is_set() || rparts.status.is_success();
            end_failed(&*store, &key, committed, 500).await;
            return crate::error::HttpError(Error::Internal("the response failed".into()))
                .into_response();
        }
    };
    let nothing_written = rparts.extensions.get::<NothingWritten>().is_some();
    // `nothing_written` also marks each refusal of `queryDatabase`; a known commit wins over it.
    let failed_late = commit.is_set() && !rparts.status.is_success();
    // "Try again later" (a busy tree, a limit) is no answer to keep: the client comes back with the
    // same key, and its retry must run (backlog T-421).
    let try_again = rparts.status == axum::http::StatusCode::TOO_MANY_REQUESTS
        || (rparts.status.is_client_error() && rparts.headers.contains_key(header::RETRY_AFTER));
    if rparts.status.is_server_error() || nothing_written || failed_late || try_again {
        end_failed(&*store, &key, commit.is_set(), rparts.status.as_u16()).await;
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
        if let Err(e) = store.finish(&key, &stored).await {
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

    /// A release outlives its request, so its key waits longer for the answer (Kimi's review of the
    /// integrated tip of run 47).
    #[test]
    fn a_release_keeps_its_key_longer_after_its_client_left() {
        let id = "0190b6c4-5f3e-7cc1-9a4b-1f2e3d4c5b6a";
        for release in [
            format!("/v1/apps/{id}/deployments/{id}/publish"),
            format!("/v1/nodes/{id}/versions/{id}/restore"),
        ] {
            assert_eq!(after_client_left(&release), AFTER_CLIENT_LEFT_RELEASE);
        }
        for other in [
            format!("/v1/nodes/{id}/restore"),
            format!("/v1/nodes/{id}"),
            format!("/v1/databases/{id}/restore"),
        ] {
            assert_eq!(after_client_left(&other), AFTER_CLIENT_LEFT, "{other}");
        }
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

    /// The writes of the contract that need no sign-in (`security: []`), by a line scanner.
    fn writes_without_sign_in() -> Vec<String> {
        const OPENAPI: &str = include_str!("../../../contracts/openapi.yaml");
        let (mut path, mut method) = (String::new(), "");
        let mut found = Vec::new();
        for line in OPENAPI.lines() {
            if let Some(p) = line.strip_prefix("  /") {
                path = format!("/{}", p.trim_end_matches(':'));
            } else if let Some(m) = line
                .strip_prefix("    ")
                .and_then(|l| l.strip_suffix(':'))
                .filter(|m| ["get", "put", "post", "patch", "delete"].contains(m))
            {
                method = m;
            } else if line == "      security: []" && method != "get" {
                found.push(path.clone());
            }
        }
        found
    }

    /// Card IDEMP-1 (WEB-3): every write without sign-in runs outside the layer, so an ended
    /// session never refuses it. A new public operation fails here until it is listed.
    #[test]
    fn writes_without_sign_in_are_outside_idempotency() {
        let paths = writes_without_sign_in();
        assert!(
            paths.iter().any(|p| p == "/v1/share-links/resolve") && paths.len() >= 7,
            "the scanner missed operations: {paths:?}"
        );
        for p in paths {
            assert!(outside_idempotency(&p), "{p}");
        }
        assert!(!outside_idempotency("/v1/oauth/consent"));
        assert!(!outside_idempotency("/v1/share-links"));
    }

    /// Card IDEMP-1 (WEB-4): the client goes away after the write is committed and before the
    /// answer is stored. The write ends and stores its answer; the retry with the same key gets
    /// that answer, and the handler wrote once.
    #[tokio::test]
    async fn a_client_that_goes_away_does_not_give_its_key_up() {
        use crate::routes::auth::tests::{app, call, sign_in};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Semaphore;

        let (full, oidc, state) = app();
        let (session, csrf) = sign_in(&full, &oidc, "gone@example.test").await;
        let cookies = format!("ruum_session={session}; ruum_csrf={csrf}");
        let writes = Arc::new(AtomicUsize::new(0));
        let (committed, release) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let handler = {
            let (writes, committed, release) = (writes.clone(), committed.clone(), release.clone());
            move || async move {
                let n = writes.fetch_add(1, Ordering::SeqCst) + 1;
                committed.add_permits(1);
                release.acquire().await.unwrap().forget();
                (
                    axum::http::StatusCode::CREATED,
                    axum::Json(serde_json::json!({ "write": n })),
                )
            }
        };
        let things: axum::Router = axum::Router::new()
            .route("/v1/things", axum::routing::post(handler))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                idempotency,
            ))
            .with_state(state);
        let send = || {
            let (things, cookies, csrf) = (things.clone(), cookies.clone(), csrf.clone());
            async move {
                call(
                    &things,
                    Method::POST,
                    "/v1/things",
                    &[
                        ("cookie", cookies.as_str()),
                        ("ruum-csrf", csrf.as_str()),
                        ("idempotency-key", "gone-key-0001"),
                    ],
                    Some(serde_json::json!({ "name": "x" })),
                )
                .await
            }
        };
        let first = tokio::spawn(send());
        committed.acquire().await.unwrap().forget();
        // The connection breaks: the future of the request is dropped.
        first.abort();
        assert!(first.await.is_err(), "the request was dropped");
        // While the write still runs, a retry does not run it again.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let retry = tokio::time::timeout(std::time::Duration::from_secs(5), send())
            .await
            .expect("the retry does not run the handler");
        assert_eq!(retry.status.as_u16(), 409, "{}", retry.body);
        release.add_permits(10);
        let mut answer = send().await;
        for _ in 0..500 {
            if answer.status.as_u16() != 409 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            answer = send().await;
        }
        assert_eq!(answer.status.as_u16(), 201, "{}", answer.body);
        assert_eq!(answer.headers["idempotent-replayed"], "true");
        assert_eq!(answer.body["write"], 1);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
    }

    /// One caller cannot leave more than [`LEFT_WRITES_PER_CALLER`] writes behind: the one over
    /// the limit stops when its client goes away, and its key stays taken; the others end.
    #[tokio::test]
    async fn a_caller_leaves_a_limited_number_of_writes_behind() {
        use crate::routes::auth::tests::{app, call, sign_in};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Semaphore;

        /// Counts a handler that was stopped before its end.
        struct Stopped(Arc<AtomicUsize>, bool);
        impl Drop for Stopped {
            fn drop(&mut self) {
                if !self.1 {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        let (full, oidc, state) = app();
        let (session, csrf) = sign_in(&full, &oidc, "many@example.test").await;
        let cookies = format!("ruum_session={session}; ruum_csrf={csrf}");
        let (stopped, ended) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (started, release) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let handler = {
            let (stopped, ended) = (stopped.clone(), ended.clone());
            let (started, release) = (started.clone(), release.clone());
            move || async move {
                let mut guard = Stopped(stopped, false);
                started.add_permits(1);
                release.acquire().await.unwrap().forget();
                guard.1 = true;
                ended.fetch_add(1, Ordering::SeqCst);
                "done"
            }
        };
        let things: axum::Router = axum::Router::new()
            .route("/v1/things", axum::routing::post(handler))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                idempotency,
            ))
            .with_state(state);
        let send = |i: usize| {
            let (things, cookies, csrf) = (things.clone(), cookies.clone(), csrf.clone());
            async move {
                let key = format!("many-key-{i:04}");
                let headers = [
                    ("cookie", cookies.as_str()),
                    ("ruum-csrf", csrf.as_str()),
                    ("idempotency-key", key.as_str()),
                ];
                call(&things, Method::POST, "/v1/things", &headers, None).await
            }
        };
        let all = LEFT_WRITES_PER_CALLER + 1;
        let clients: Vec<_> = (0..all).map(|i| tokio::spawn(send(i))).collect();
        started.acquire_many(all as u32).await.unwrap().forget();
        assert_eq!(stopped.load(Ordering::SeqCst), 0);
        for c in &clients {
            c.abort();
        }
        let until = |n: Arc<AtomicUsize>, want: usize| async move {
            for _ in 0..500 {
                if n.load(Ordering::SeqCst) == want {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("{} and not {want}", n.load(Ordering::SeqCst));
        };
        until(stopped.clone(), 1).await;
        release.add_permits(all);
        until(ended.clone(), LEFT_WRITES_PER_CALLER).await;
        assert_eq!(stopped.load(Ordering::SeqCst), 1);
        // No key is free: every retry gets the stored answer or `409`.
        for i in 0..all {
            send(i).await;
        }
        assert_eq!(ended.load(Ordering::SeqCst), LEFT_WRITES_PER_CALLER);
    }

    /// A handler that panics, and an answer marked [`NothingWritten`], give the key up: the
    /// retry runs again.
    #[tokio::test]
    async fn a_panic_and_nothing_written_give_the_key_up() {
        use crate::routes::auth::tests::{app, call, sign_in};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        crate::error::install_panic_hook();
        let (full, oidc, state) = app();
        let (session, csrf) = sign_in(&full, &oidc, "again@example.test").await;
        let cookies = format!("ruum_session={session}; ruum_csrf={csrf}");
        let runs = Arc::new(AtomicUsize::new(0));
        let handler = {
            let runs = runs.clone();
            move || async move {
                if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("the first run fails");
                }
                (axum::Extension(NothingWritten), "read").into_response()
            }
        };
        let things: axum::Router = axum::Router::new()
            .route("/v1/things", axum::routing::post(handler))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                idempotency,
            ))
            .with_state(state);
        let headers = [
            ("cookie", cookies.as_str()),
            ("ruum-csrf", csrf.as_str()),
            ("idempotency-key", "again-key-0001"),
        ];
        let first = call(&things, Method::POST, "/v1/things", &headers, None).await;
        assert_eq!(first.status.as_u16(), 500);
        // The key is given up in a task of its own.
        let mut second = call(&things, Method::POST, "/v1/things", &headers, None).await;
        for _ in 0..500 {
            if second.status.as_u16() != 409 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            second = call(&things, Method::POST, "/v1/things", &headers, None).await;
        }
        assert_eq!(second.status.as_u16(), 200);
        let third = call(&things, Method::POST, "/v1/things", &headers, None).await;
        assert_eq!(third.status.as_u16(), 200);
        assert!(third.headers.get("idempotent-replayed").is_none());
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    /// A refusal with a time to wait (a busy tree, a limit) gives the key up: the retry runs. When
    /// the write is known to be committed, the key stays taken.
    #[tokio::test]
    async fn an_answer_to_try_again_gives_the_key_up() {
        use crate::routes::auth::tests::{app, call, sign_in};
        use axum::http::StatusCode;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (full, oidc, state) = app();
        let (session, csrf) = sign_in(&full, &oidc, "busy@example.test").await;
        let cookies = format!("ruum_session={session}; ruum_csrf={csrf}");
        for (name, status, wait, commits, want) in [
            ("busy", StatusCode::CONFLICT, true, false, 200),
            ("limit", StatusCode::TOO_MANY_REQUESTS, false, false, 200),
            ("refused", StatusCode::CONFLICT, false, false, 409),
            ("committed", StatusCode::CONFLICT, true, true, 409),
        ] {
            let runs = Arc::new(AtomicUsize::new(0));
            let handler = {
                let runs = runs.clone();
                move || async move {
                    if runs.fetch_add(1, Ordering::SeqCst) > 0 {
                        return "done".into_response();
                    }
                    if commits {
                        ruum_core::identity::idempotency::write_committed();
                    }
                    let mut res = status.into_response();
                    if wait {
                        res.headers_mut()
                            .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
                    }
                    res
                }
            };
            let things: axum::Router = axum::Router::new()
                .route("/v1/things", axum::routing::post(handler))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    idempotency,
                ))
                .with_state(state.clone());
            let key = format!("try-again-{name}");
            let headers = [
                ("cookie", cookies.as_str()),
                ("ruum-csrf", csrf.as_str()),
                ("idempotency-key", key.as_str()),
            ];
            let first = call(&things, Method::POST, "/v1/things", &headers, None).await;
            assert_eq!(first.status, status, "{name}");
            let retry = call(&things, Method::POST, "/v1/things", &headers, None).await;
            assert_eq!(retry.status.as_u16(), want, "{name}: {}", retry.body);
            let ran = if want == 200 { 2 } else { 1 };
            assert_eq!(runs.load(Ordering::SeqCst), ran, "{name}");
        }
    }

    /// A server error and a panic after a known commit keep the key: the retry gets `409` and
    /// the handler does not write a second time.
    #[tokio::test]
    async fn a_failure_after_the_commit_keeps_the_key() {
        use crate::routes::auth::tests::{app, call, sign_in};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        crate::error::install_panic_hook();
        let (full, oidc, state) = app();
        let (session, csrf) = sign_in(&full, &oidc, "late@example.test").await;
        let cookies = format!("ruum_session={session}; ruum_csrf={csrf}");
        for panics in [false, true] {
            let writes = Arc::new(AtomicUsize::new(0));
            let handler = {
                let writes = writes.clone();
                move || async move {
                    writes.fetch_add(1, Ordering::SeqCst);
                    ruum_core::identity::idempotency::write_committed();
                    if panics {
                        panic!("after the commit");
                    }
                    // The mark of `queryDatabase` on a failure does not free the key.
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Extension(NothingWritten),
                    )
                        .into_response()
                }
            };
            let things: axum::Router = axum::Router::new()
                .route("/v1/things", axum::routing::post(handler))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    idempotency,
                ))
                .with_state(state.clone());
            let key = format!("late-key-{panics}");
            let headers = [
                ("cookie", cookies.as_str()),
                ("ruum-csrf", csrf.as_str()),
                ("idempotency-key", key.as_str()),
            ];
            let first = call(&things, Method::POST, "/v1/things", &headers, None).await;
            assert_eq!(first.status.as_u16(), 500);
            // After a panic the key is ended in a task of its own; until then it is "running".
            for _ in 0..500 {
                let retry = call(&things, Method::POST, "/v1/things", &headers, None).await;
                assert_eq!(retry.status.as_u16(), 409, "{}", retry.body);
                if retry.headers.contains_key("idempotent-replayed") {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let retry = call(&things, Method::POST, "/v1/things", &headers, None).await;
            assert_eq!(retry.headers["idempotent-replayed"], "true");
            assert_eq!(writes.load(Ordering::SeqCst), 1);
        }
    }

    /// The server waits at its shutdown for a write whose client went away (card IDEMP-1, WEB-4).
    #[tokio::test]
    async fn the_shutdown_waits_for_a_write_without_its_client() {
        use crate::routes::auth::tests::{app, call, sign_in};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use tokio::sync::Semaphore;

        let (full, oidc, state) = app();
        let (session, csrf) = sign_in(&full, &oidc, "drain@example.test").await;
        let cookies = format!("ruum_session={session}; ruum_csrf={csrf}");
        let (started, release) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let ended = Arc::new(AtomicBool::new(false));
        let handler = {
            let (started, release, ended) = (started.clone(), release.clone(), ended.clone());
            move || async move {
                started.add_permits(1);
                release.acquire().await.unwrap().forget();
                ended.store(true, Ordering::SeqCst);
                "done"
            }
        };
        let things: axum::Router = axum::Router::new()
            .route("/v1/things", axum::routing::post(handler))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                idempotency,
            ))
            .with_state(state);
        let client = tokio::spawn(async move {
            let headers = [
                ("cookie", cookies.as_str()),
                ("ruum-csrf", csrf.as_str()),
                ("idempotency-key", "drain-key-0001"),
            ];
            call(&things, Method::POST, "/v1/things", &headers, None).await
        });
        started.acquire().await.unwrap().forget();
        client.abort();
        assert!(client.await.is_err(), "the client went away");
        let early = tokio::time::timeout(Duration::from_millis(200), keyed_writes_done()).await;
        assert!(early.is_err(), "the write still runs");
        release.add_permits(1);
        // The count is of the whole process: keyed writes of other tests may still run.
        tokio::time::timeout(Duration::from_secs(60), keyed_writes_done())
            .await
            .expect("the write has ended");
        assert!(ended.load(Ordering::SeqCst));
    }

    /// Every operation that is one write says so after its commit, so a failure between the
    /// commit and the answer keeps its key (card IDEMP-1, Kimi review). Operations that write
    /// nothing do not.
    #[tokio::test]
    async fn single_writes_say_that_they_are_committed() {
        use crate::routes::auth::tests::{Res, call, sign_in};
        use ruum_core::identity::idempotency::CommitMark;
        use serde_json::{Value, json};
        use std::sync::Arc;

        let mut s = ruum_core::Services::in_memory();
        let oidc = Arc::new(ruum_core::identity::memory::MemoryOidcClient::default());
        s.oidc = oidc.clone();
        // `createIssue` needs a template.
        let gallery = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../gallery");
        let gallery = ruum_core::templates::DirTemplateSource::load(
            &gallery,
            &ruum_core::templates::LoadOptions::default(),
        );
        s.templates = Arc::new(ruum_core::templates::TemplateService::new(Arc::new(
            gallery.unwrap_or_else(|e| panic!("the gallery loads: {e}")),
        )));
        let app = crate::router(AppState::new(s, crate::ApiConfig::default()));
        let (session, csrf) = sign_in(&app, &oidc, "single@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let base = [("cookie", cookie.as_str()), ("ruum-csrf", csrf.as_str())];
        let mark = CommitMark::default();
        let team = mark
            .watch(call(
                &app,
                Method::POST,
                "/v1/tenants",
                &base,
                Some(json!({ "name": "Garden" })),
            ))
            .await;
        assert_eq!(team.status.as_u16(), 201, "{}", team.body);
        assert!(mark.is_set(), "createTenant");
        let tid = team.body["id"].as_str().unwrap().to_string();
        let root = team.body["root_node_id"].as_str().unwrap().to_string();
        let headers = [base[0], base[1], ("ruum-tenant", tid.as_str())];
        let run = async |method: Method, uri: String, body: Option<Value>, writes: bool| -> Res {
            let mark = CommitMark::default();
            let r = mark
                .watch(call(&app, method.clone(), &uri, &headers, body))
                .await;
            assert!(r.status.is_success(), "{method} {uri}: {}", r.body);
            assert_eq!(mark.is_set(), writes, "{method} {uri}");
            r
        };
        let (post, patch) = (Method::POST, Method::PATCH);
        let new =
            |kind: &str, name: &str| Some(json!({ "parent_id": root, "kind": kind, "name": name }));
        let folder = run(post.clone(), "/v1/nodes".into(), new("folder", "A"), true).await;
        let a = folder.body["node"]["id"].as_str().unwrap().to_string();
        let file = run(post.clone(), "/v1/nodes".into(), new("file", "b.txt"), true).await;
        let b = file.body["node"]["id"].as_str().unwrap().to_string();
        run(Method::GET, format!("/v1/nodes/{a}"), None, false).await;
        let name = Some(json!({ "name": "A2" }));
        run(post.clone(), format!("/v1/nodes/{a}/rename"), name, true).await;
        let into = Some(json!({ "parent_id": a }));
        run(post.clone(), format!("/v1/nodes/{b}/move"), into, true).await;
        let to_root = Some(json!({ "parent_id": root }));
        run(post.clone(), format!("/v1/nodes/{b}/copy"), to_root, true).await;
        let text = Some(json!("content"));
        run(Method::PUT, format!("/v1/nodes/{b}/content"), text, true).await;
        let sharing = Some(json!({ "editors_can_share": false }));
        run(
            patch.clone(),
            format!("/v1/nodes/{a}/sharing"),
            sharing,
            true,
        )
        .await;
        let grant = Some(json!({
            "grantee": { "type": "email", "email": "guest@example.test" },
            "role": "view",
            "notify": false,
        }));
        let grant = run(post.clone(), format!("/v1/nodes/{a}/grants"), grant, true).await;
        let g = grant.body["grant"]["id"].as_str().unwrap().to_string();
        let role = Some(json!({ "role": "edit" }));
        run(
            patch.clone(),
            format!("/v1/nodes/{a}/grants/{g}"),
            role,
            true,
        )
        .await;
        run(post.clone(), format!("/v1/nodes/{b}/trash"), None, true).await;
        run(post.clone(), format!("/v1/nodes/{b}/restore"), None, true).await;
        let issue = Some(json!({
            "parent_id": root, "title": "Weeds", "template_id": "gallery:issue-bug",
            "fields": { "steps": "look", "actual": "weeds" },
        }));
        run(post.clone(), "/v1/issues".into(), issue, true).await;
        let database = Some(json!({
            "parent_id": root,
            "name": "plants",
            "manifest": { "engine": "sqlite", "version": "3", "plan": "shared-small" },
        }));
        run(post.clone(), "/v1/databases".into(), database, true).await;
        // An empty file; only the last step of an upload writes it.
        let params = ruum_core::blobs::chunking_for(0, None);
        let upload = Some(json!({
            "target": "new_file",
            "parent_id": root,
            "name": "empty.txt",
            "chunking": params.id.to_string(),
            "size": 0,
            "content_hash": ruum_core::blobs::Hash::of(b""),
            "chunks": [],
        }));
        let upload = run(post.clone(), "/v1/uploads".into(), upload, false).await;
        let up = upload.body["id"].as_str().unwrap().to_string();
        run(
            post.clone(),
            format!("/v1/uploads/{up}/complete"),
            None,
            true,
        )
        .await;
        let renamed = Some(json!({ "name": "Garden 2" }));
        run(patch, format!("/v1/tenants/{tid}"), renamed, true).await;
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

    #[test]
    fn cookie_ignores_non_ascii_sibling_cookies() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_bytes(b"other=caf\xe9; ruum_session=abc123; ruum_csrf=tok9")
                .unwrap(),
        );
        assert_eq!(cookie(&h, "ruum_session"), Some("abc123".to_string()));
        assert_eq!(cookie(&h, "ruum_csrf"), Some("tok9".to_string()));
        assert_eq!(cookie(&h, "other"), None);

        let mut h2 = HeaderMap::new();
        h2.append(
            header::COOKIE,
            HeaderValue::from_bytes(b"caf\xe9=1; ruum_session = ok ").unwrap(),
        );
        assert_eq!(cookie(&h2, "ruum_session"), Some("ok".to_string()));
    }
}
