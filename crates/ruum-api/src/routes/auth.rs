//! Routes of the `auth` area: sign-in through Zitadel (OIDC code flow with PKCE), sessions, the
//! signed-in principal and WebDAV app passwords. See `docs/STEP1.md` for the owner of this file.

use crate::auth::{
    JsonBody, Principal, QueryParams, RequestContext, cookie, current_client, refuse_share_link,
    require_user,
};
use crate::error::{ApiResult, HttpError};
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::header::{LOCATION, SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use ruum_core::audit::events;
use ruum_core::identity::page_language::PageLanguage;
use ruum_core::identity::{
    CSRF_COOKIE, LINK_FLOW_SECONDS, LOGIN_COOKIE, LOGIN_COOKIE_PREFIX, LOGIN_SECONDS,
    LinkIdentityOutcome, LoginStart, NewIdentityLinkFlow, SESSION_COOKIE, SESSION_DAYS,
    fresh_sign_in_required, is_fresh_sign_in, secret,
};
use ruum_core::{ApiError, AppPasswordId, Error, ErrorCode, PrincipalKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

mod sign_in_page;

use sign_in_page::Problem;

/// The most sign-in flows that one browser keeps at a time. The login route clears the oldest
/// flow cookies above this number, so a browser does not collect them.
const LOGIN_FLOWS_MAX: usize = 5;
/// The most bytes of a sign-in flow cookie, name and value together. Browsers drop a cookie above
/// 4,096 bytes without a word, and the sign-in then fails at the callback, each time (card MAIL-1,
/// AUTH-11).
const LOGIN_COOKIE_MAX: usize = 4000;
/// How long the browser keeps a sign-in flow cookie. The seal ends after [`LOGIN_SECONDS`], so it signs
/// nobody in after that; it only tells the page of the late callback where the person was going
/// ([`read_login_flow`], backlog T-562). Provisional, not measured.
const LOGIN_KEEP_SECONDS: i64 = 4 * 3600;
/// How long the browser keeps a link flow cookie: a little longer than the flow, for the page of a late
/// callback. The browser does not send these cookies to `startIdentityLink` (their path is
/// [`LOGIN_COOKIE_PATH`]), so that route cannot clear old ones as the login route does. A short life and
/// the limit of link starts per person keep them few.
const LINK_KEEP_SECONDS: i64 = LINK_FLOW_SECONDS + 300;
/// The longest `return_to` of a link flow, in bytes: it is a page of the account, and it goes into
/// a cookie that each start leaves for [`LINK_KEEP_SECONDS`].
const LINK_RETURN_TO_MAX: usize = 512;
/// The path of the sign-in state cookies.
const LOGIN_COOKIE_PATH: &str = "/v1/auth";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/auth/login", get(login_start))
        .route("/v1/auth/callback", get(login_callback))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/me", get(get_me))
        .route("/v1/me/preferences", patch(update_my_preferences))
        .route("/v1/me/identities", get(list_my_identities))
        .route("/v1/me/identities/link", post(start_identity_link))
        .route(
            "/v1/me/identities/{identity_id}",
            delete(remove_my_identity),
        )
        .route("/v1/me/sessions", get(list_my_sessions))
        .route("/v1/me/sessions/{session_id}", delete(end_session))
        .route(
            "/v1/me/app-passwords",
            get(list_app_passwords).post(create_app_password),
        )
        .route(
            "/v1/me/app-passwords/{app_password_id}",
            delete(revoke_app_password),
        )
}

/// A `Set-Cookie` value. `Secure` when the public URL is `https`.
fn set_cookie(
    state: &AppState,
    name: &str,
    value: &str,
    path: &str,
    max_age: i64,
    http_only: bool,
) -> String {
    let mut c = format!("{name}={value}; Path={path}; Max-Age={max_age}; SameSite=Lax");
    if http_only {
        c.push_str("; HttpOnly");
    }
    if state.config.public_url.starts_with("https://") {
        c.push_str("; Secure");
    }
    c
}

fn bad_request(message: &str, hint: &str) -> HttpError {
    HttpError(Error::Api(
        ApiError::new(ErrorCode::BadRequest, message).with_hint(hint),
    ))
}

fn redirect(location: &str, cookies: &[String]) -> ApiResult<Response> {
    let mut res = StatusCode::FOUND.into_response();
    res.headers_mut().insert(
        LOCATION,
        HeaderValue::from_str(location).map_err(|_| bad_request("bad redirect", "start again"))?,
    );
    for c in cookies {
        if let Ok(v) = HeaderValue::from_str(c) {
            res.headers_mut().append(SET_COOKIE, v);
        }
    }
    Ok(res)
}

/// Whether `return_to` is a relative path of the web UI (`^/[^/\\]`, or exactly `/`).
fn valid_return_to(r: &str) -> bool {
    r == "/"
        || (r.starts_with('/')
            && r.chars().nth(1).is_some_and(|c| c != '/' && c != '\\')
            && !r.chars().any(|c| c.is_control()))
}

/// Extra fields on [`LoginFlow`] when the OIDC flow is linking an extra identity to an already
/// signed-in account (card A-34). Absent for ordinary sign-in flows.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct LinkTarget {
    pub user_id: ruum_core::UserId,
    pub session_id: Uuid,
    /// The provider that the person picked, for the page of a refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idp: Option<Idp>,
}

/// The `idp` values of the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Idp {
    Google,
    Microsoft,
    Passkey,
}

impl Idp {
    fn parse(idp: &str) -> Option<Idp> {
        match idp {
            "google" => Some(Idp::Google),
            "microsoft" => Some(Idp::Microsoft),
            "passkey" => Some(Idp::Passkey),
            _ => None,
        }
    }
}

/// The purpose of the seal of a sign-in flow.
const SIGN_IN_PURPOSE: &str = "login";
/// The purpose of the seal of a link flow. The two flows share the callback and the form of the
/// cookie name, but never the seal: a server of the previous release cannot open a link flow, so it
/// refuses the callback and signs nobody in with the new identity.
const LINK_PURPOSE: &str = "identity_link";

/// The sealed content of a sign-in (or identity-link) flow cookie: the start of the login and
/// when it began.
#[derive(Serialize, Deserialize)]
struct LoginFlow {
    #[serde(flatten)]
    start: LoginStart,
    /// Unix time in milliseconds. It orders the flows for [`LOGIN_FLOWS_MAX`].
    #[serde(default)]
    issued_ms: i64,
    /// The language that the sign-in was started with, for the page of a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<PageLanguage>,
    /// Present only when this flow is linking an extra identity to an existing signed-in session
    /// (card A-34).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<LinkTarget>,
}

/// Seals a flow for its cookie, a link flow with a purpose of its own. `None` when the cookie would be longer than
/// [`LOGIN_COOKIE_MAX`]: only a very long `return_to` makes it so.
fn seal_login_flow(state: &AppState, name: &str, flow: &LoginFlow) -> ApiResult<Option<String>> {
    let (purpose, seconds) = match flow.link {
        Some(_) => (LINK_PURPOSE, LINK_FLOW_SECONDS),
        None => (SIGN_IN_PURPOSE, LOGIN_SECONDS),
    };
    let sealed = state.services.tokens.seal(
        purpose,
        &serde_json::to_value(flow).map_err(|e| Error::Internal(e.to_string()))?,
        seconds,
    )?;
    Ok((name.len() + 1 + sealed.len() <= LOGIN_COOKIE_MAX).then_some(sealed))
}

/// Whether a sign-in can come back to `return_to`: its flow cookie fits a browser. The OAuth
/// authorization route asks before it sends the person to the sign-in (card MAIL-1, AUTH-11).
pub(crate) fn sign_in_can_return_to(state: &AppState, return_to: &str) -> ApiResult<bool> {
    // The random values of a flow have 43 characters each.
    let random = "x".repeat(43);
    let flow = LoginFlow {
        start: LoginStart {
            authorize_url: String::new(),
            state: random.clone(),
            nonce: random.clone(),
            pkce_verifier: random.clone(),
            return_to: return_to.to_string(),
        },
        issued_ms: i64::MAX,
        language: Some(PageLanguage::Et),
        link: None,
    };
    Ok(seal_login_flow(state, &login_cookie_name(&random), &flow)?.is_some())
}

/// The name of the cookie of the sign-in flow with this `state`: the prefix and 16 hex of SHA-256
/// over a fixed label and the state. The callback finds its own flow by the `state` parameter,
/// so a second sign-in in another tab does not replace the first one's state (backlog A-30).
fn login_cookie_name(state: &str) -> String {
    use std::fmt::Write as _;
    let digest = secret::sha256(&format!("ruum-login-flow\0{state}"));
    let mut name = String::from(LOGIN_COOKIE_PREFIX);
    for b in &digest[..8] {
        let _ = write!(name, "{b:02x}");
    }
    name
}

/// Whether `name` has the form of a sign-in flow cookie name.
fn is_login_cookie_name(name: &str) -> bool {
    name.strip_prefix(LOGIN_COOKIE_PREFIX)
        .is_some_and(|k| k.len() == 16 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The cookies of the request, as name and value, in the order the browser sent them.
fn request_cookies(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// Opens a sealed flow. `None` when the seal is not valid or has expired.
fn open_login_flow(state: &AppState, sealed: &str) -> Option<LoginFlow> {
    unseal_flow(state, sealed, 0)
}

/// The same for a flow that may have ended: only for the way back and to count the cookies. Never sign
/// somebody in with it.
fn read_login_flow(state: &AppState, sealed: &str) -> Option<LoginFlow> {
    unseal_flow(state, sealed, LOGIN_KEEP_SECONDS - LOGIN_SECONDS)
}

/// The purpose of the seal says what a flow does: a sign-in flow never carries a link target, and a
/// link flow always does.
fn unseal_flow(state: &AppState, sealed: &str, late: i64) -> Option<LoginFlow> {
    let open = |purpose: &str| -> Option<LoginFlow> {
        let value = state
            .services
            .tokens
            .open_late(purpose, sealed, late)
            .ok()?;
        serde_json::from_value(value).ok()
    };
    open(SIGN_IN_PURPOSE)
        .filter(|flow| flow.link.is_none())
        .or_else(|| open(LINK_PURPOSE).filter(|flow| flow.link.is_some()))
}

/// The `Set-Cookie` values that clear sign-in cookies before a new flow starts: the legacy
/// `ruum_login` cookie, flow cookies that are not valid, have expired or carry the state of
/// another name, and the oldest valid flows, so that with the new flow at most
/// [`LOGIN_FLOWS_MAX`] remain.
fn login_cookies_to_clear(state: &AppState, headers: &HeaderMap) -> Vec<String> {
    let mut clear: Vec<String> = Vec::new();
    let mut live: Vec<(i64, String)> = Vec::new();
    for (name, value) in request_cookies(headers) {
        if clear.contains(&name) || live.iter().any(|(_, n)| *n == name) {
            continue;
        }
        if name == LOGIN_COOKIE {
            clear.push(name);
        } else if is_login_cookie_name(&name) {
            match read_login_flow(state, &value) {
                Some(flow) if login_cookie_name(&flow.start.state) == name => {
                    live.push((flow.issued_ms, name));
                }
                _ => clear.push(name),
            }
        }
    }
    live.sort();
    let excess = live.len().saturating_sub(LOGIN_FLOWS_MAX - 1);
    clear.extend(live.into_iter().take(excess).map(|(_, name)| name));
    clear
        .iter()
        .map(|name| set_cookie(state, name, "", LOGIN_COOKIE_PATH, 0, true))
        .collect()
}

#[derive(Deserialize)]
pub struct LoginQuery {
    return_to: Option<String>,
    idp: Option<String>,
    /// The language of the identity provider's pages and of the page of a failure: `en` or `et`.
    ui_locales: Option<String>,
    /// The app audience of the code flow of an app origin (card G-1a): the tenant, the app node,
    /// the deployment that the host resolves to, and the gateway's state.
    app_tenant: Option<String>,
    app_id: Option<String>,
    app_deployment: Option<String>,
    app_state: Option<String>,
    /// Optional custom domain host of a live app origin (card W-5). Validated against the
    /// tenant's active `app_domains` rows before redirecting; never allowed for previews.
    app_host: Option<String>,
}

impl LoginQuery {
    fn is_app(&self) -> bool {
        self.app_tenant.is_some()
            || self.app_id.is_some()
            || self.app_deployment.is_some()
            || self.app_state.is_some()
            || self.app_host.is_some()
    }
}

/// The refusal of an app sign-in that does not fit: the same answer for every reason, so it
/// tells nothing about which app, tenant or deployment exists.
fn app_login_refused() -> HttpError {
    bad_request(
        "the sign-in for this app is not valid",
        "open the app again to start a new sign-in",
    )
}

/// The app branch of `loginStart` (card G-1a; `contracts/apps/gateway.openapi.yaml`, "Sign-in on
/// an app origin"). A signed-in user (the session cookie only, never a bearer token) gets a
/// one-time code for the app origin, bound to the user, the platform session, the app node, the
/// environment, the deployment of a preview and the gateway's state, valid 60 seconds and usable
/// once (`identity::app_sign_in`). The platform checks that the app and the deployment exist and
/// serve (the live deployment, or a ready preview), builds the host from its own records, and
/// sends the browser only to `https://<that host>/.ruum/v1/auth/callback` ([`app_code_page`]). Without a session it runs the
/// normal sign-in first and comes back here (`return_to` is this request).
async fn app_login(state: &AppState, headers: &HeaderMap, q: LoginQuery) -> ApiResult<Response> {
    use ruum_core::apps::store::{DeploymentState, Environment};
    use ruum_core::identity::app_sign_in::{AppBinding, AppEnv, NewAppCode, valid_state};
    let parse = |v: &Option<String>| v.as_deref().and_then(|s| Uuid::parse_str(s).ok());
    let (Some(tenant), Some(app_id), Some(deployment), Some(app_state)) = (
        parse(&q.app_tenant),
        parse(&q.app_id),
        parse(&q.app_deployment),
        q.app_state.clone().filter(|s| valid_state(s)),
    ) else {
        return Err(app_login_refused());
    };
    if q.return_to.is_some() || q.idp.is_some() {
        return Err(bad_request(
            "an app sign-in takes no return_to or idp",
            "the app origin chooses where to go after the sign-in",
        ));
    }
    let session = match crate::auth::cookie(headers, SESSION_COOKIE).filter(|s| !s.is_empty()) {
        Some(secret) => {
            match ruum_core::identity::auth::authenticate_session(&state.services, &secret).await {
                Ok(who) => Some(who),
                Err(Error::Api(_)) => None,
                // Nobody knows whether the person is signed in: no new sign-in for that.
                Err(e) => return Err(HttpError(e)),
            }
        }
        None => None,
    };
    let Some(who) = session else {
        // Sign in to the platform first, then come back to this request.
        let query = serde_urlencoded_query(&q);
        let return_to = format!("/v1/auth/login?{query}");
        let normal = LoginQuery {
            return_to: Some(return_to),
            idp: None,
            ui_locales: q.ui_locales,
            app_tenant: None,
            app_id: None,
            app_deployment: None,
            app_state: None,
            app_host: None,
        };
        return start_platform_login(state, headers, normal).await;
    };
    let (Some(user), Some(platform_session)) = (who.user(), who.session_id) else {
        return Err(app_login_refused());
    };
    let tenant = ruum_core::TenantId(tenant);
    let node = ruum_core::NodeId(app_id);
    let store = state.services.apps.store();
    let Some(settings) = store.tenant_settings(tenant).await? else {
        return Err(app_login_refused());
    };
    let Some(app) = store.get_app(tenant, node).await? else {
        return Err(app_login_refused());
    };
    if crate::internal::gateway::app_in_trash(state, tenant, node).await? {
        return Err(app_login_refused());
    }
    let Some(dep) = store.get_deployment(tenant, node, deployment).await? else {
        return Err(app_login_refused());
    };
    let now = ruum_core::now();
    let (env, label) = if dep.environment == Environment::Live
        && dep.state == DeploymentState::Live
        && app.live_deployment_id == Some(dep.id)
    {
        (AppEnv::Live, app.slug.clone())
    } else if dep.environment == Environment::Preview
        && dep.state == DeploymentState::Ready
        && dep.expires_at.is_none_or(|t| t > now)
    {
        (AppEnv::Preview, format!("{}--{}", dep.short_id, app.slug))
    } else {
        return Err(app_login_refused());
    };
    let host = if let Some(raw_custom) = q.app_host.as_deref() {
        // Custom domains serve live deployments only, never previews (card W-5).
        if env != AppEnv::Live {
            return Err(app_login_refused());
        }
        let custom = raw_custom.trim().trim_end_matches('.').to_ascii_lowercase();
        if !ruum_core::apps::domains::is_valid_ascii_host(&custom) {
            return Err(app_login_refused());
        }
        if !state
            .services
            .apps
            .is_active_custom_domain(tenant, node, &custom)
            .await?
        {
            return Err(app_login_refused());
        }
        custom
    } else {
        let apps_domain = state
            .services
            .apps
            .deps()
            .config
            .apps_domain
            .trim_matches('.')
            .to_ascii_lowercase();
        format!("{label}.{}.{apps_domain}", settings.slug)
    };
    let code = state
        .services
        .identity
        .create_app_code(NewAppCode {
            binding: AppBinding::of(tenant, node, env, dep.id),
            user,
            platform_session,
            state: app_state.clone(),
        })
        .await
        .map_err(|e| match e {
            Error::Api(_) => app_login_refused(),
            other => HttpError(other),
        })?;
    app_code_page(&host, &code, &app_state)
}

/// The page that sends the browser to the app origin with the code: a form that submits itself, so
/// the code is in the body of a request and **never in an address** (card GATEWAY-3). App code runs on
/// that origin and can read its addresses: of a window that it opened, and in the history of its
/// own window, also when the request failed. `host`, `code` and `state` are letters, digits and
/// `-_.` only.
fn app_code_page(host: &str, code: &str, state: &str) -> ApiResult<Response> {
    let nonce = ruum_core::identity::secret::random_secret("");
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Ruum</title>\
         <form method=\"post\" action=\"https://{host}/.ruum/v1/auth/callback\">\
         <input type=\"hidden\" name=\"code\" value=\"{code}\">\
         <input type=\"hidden\" name=\"state\" value=\"{state}\">\
         <noscript><button>Continue</button></noscript></form>\
         <script nonce=\"{nonce}\">document.forms[0].submit()</script></html>"
    );
    // No `form-action`: Chromium applies it to the redirects after the form too, and those go
    // wherever the person was going.
    let csp = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; base-uri 'none'; frame-ancestors 'none'"
    );
    let mut res = axum::response::Html(page).into_response();
    let headers = res.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&csp).map_err(|e| Error::Internal(e.to_string()))?,
    );
    for (name, value) in [
        (axum::http::header::REFERRER_POLICY, "no-referrer"),
        (axum::http::header::CACHE_CONTROL, "no-store"),
        (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    Ok(res)
}

/// The query string of a login request (for the `return_to` of an app sign-in).
fn serde_urlencoded_query(q: &LoginQuery) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in [
        ("app_tenant", &q.app_tenant),
        ("app_id", &q.app_id),
        ("app_deployment", &q.app_deployment),
        ("app_state", &q.app_state),
        ("app_host", &q.app_host),
    ] {
        if let Some(v) = v {
            s.append_pair(k, v);
        }
    }
    s.finish()
}

/// Start OIDC sign-in. `GET /v1/auth/login` (operationId `loginStart`).
///
/// Each flow gets its own state cookie (`ruum_login_<hash of the state>`), so sign-ins in
/// parallel tabs do not replace each other. The route also clears stale flow cookies and the
/// oldest ones above [`LOGIN_FLOWS_MAX`].
pub async fn login_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    QueryParams(q): QueryParams<LoginQuery>,
) -> ApiResult<Response> {
    login_language(q.ui_locales.as_deref())?;
    if q.is_app() {
        return app_login(&state, &headers, q).await;
    }
    start_platform_login(&state, &headers, q).await
}

/// The language that a sign-in asks for in `ui_locales`: only the two of the contract.
fn login_language(tag: Option<&str>) -> ApiResult<Option<PageLanguage>> {
    match tag {
        None => Ok(None),
        Some("en") => Ok(Some(PageLanguage::En)),
        Some("et") => Ok(Some(PageLanguage::Et)),
        Some(_) => Err(bad_request(
            "ui_locales must be en or et",
            "leave ui_locales out to follow the browser",
        )),
    }
}

/// The sign-in to the platform (the OIDC flow), without the app branch.
async fn start_platform_login(
    state: &AppState,
    headers: &HeaderMap,
    q: LoginQuery,
) -> ApiResult<Response> {
    let return_to = q.return_to.unwrap_or_else(|| "/".into());
    if !valid_return_to(&return_to) {
        return Err(bad_request(
            "return_to must be a relative path of the web UI",
            "use a path such as /files",
        ));
    }
    if let Some(idp) = &q.idp
        && !matches!(idp.as_str(), "google" | "microsoft" | "passkey")
    {
        return Err(bad_request(
            "idp must be google, microsoft or passkey",
            "leave idp out to choose at the identity provider",
        ));
    }
    let language = login_language(q.ui_locales.as_deref())?;
    let started = state
        .services
        .oidc
        .start_login(Some(return_to.clone()), q.idp, language)
        .await;
    let mut start = match started {
        Ok(start) => start,
        // The provider cannot be asked: a person gets a page that tries again (backlog T-562).
        Err(e) if e.http_status() >= 500 && sign_in_page::wants_page(headers) => {
            return Ok(sign_in_page::page(
                state,
                headers,
                HttpError(e).into_response(),
                Problem::Failed,
                language,
                Some(&return_to),
            ));
        }
        Err(e) => return Err(e.into()),
    };
    // The callback does not read the URL, and it takes about 500 bytes of the cookie.
    let authorize_url = std::mem::take(&mut start.authorize_url);
    let flow = LoginFlow {
        start,
        issued_ms: i64::try_from(ruum_core::now().unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
        language,
        link: None,
    };
    let name = login_cookie_name(&flow.start.state);
    let Some(sealed) = seal_login_flow(state, &name, &flow)? else {
        let error = bad_request(
            "the address to return to after the sign-in is too long",
            "sign in first at /v1/auth/login, then open the link again",
        );
        if !sign_in_page::wants_page(headers) {
            return Err(error);
        }
        return Ok(sign_in_page::page(
            state,
            headers,
            error.into_response(),
            Problem::ReturnToTooLong,
            language,
            None,
        ));
    };
    let mut cookies = login_cookies_to_clear(state, headers);
    cookies.push(set_cookie(
        state,
        &name,
        &sealed,
        LOGIN_COOKIE_PATH,
        LOGIN_KEEP_SECONDS,
        true,
    ));
    redirect(&authorize_url, &cookies)
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// A sign-in that failed before a known user was found (bad state, bad code, an error of the
/// identity provider). It goes to no tenant: a row there would let anyone write into a victim's
/// log (decision 0003-4). It is a `tracing` security event with a short reason code.
fn login_refused(reason: &'static str, problem: Problem, error: HttpError) -> CallbackError {
    tracing::warn!(target: "ruum::security", event = "auth.login_failed", reason, "a sign-in failed");
    CallbackError { problem, error }
}

/// The reason code and the page of a code that gave no login. A provider that did not answer did not
/// judge the code: that is no refusal (backlog T-561), and the sign-in itself may be fine.
fn code_failure(e: &Error) -> (&'static str, Problem) {
    if e.http_status() >= 500 {
        ("provider_unavailable", Problem::Failed)
    } else {
        ("code_refused", Problem::Expired)
    }
}

/// Why a callback failed: the answer, and what the page says to a person in a browser.
struct CallbackError {
    problem: Problem,
    error: HttpError,
}

impl<E: Into<HttpError>> From<E> for CallbackError {
    fn from(e: E) -> Self {
        CallbackError {
            problem: Problem::Failed,
            error: e.into(),
        }
    }
}

/// Appends `key=val` to a relative path while preserving any existing query string or fragment.
fn append_query_param(path: &str, key: &str, val: &str) -> String {
    let (base, frag) = match path.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (path, None),
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    match frag {
        Some(f) => format!("{base}{sep}{key}={val}#{f}"),
        None => format!("{base}{sep}{key}={val}"),
    }
}

/// The page of a failed callback. The flow of this callback, when the browser still has it, says
/// where to go after the next sign-in and in which language.
async fn callback_page(
    state: &AppState,
    headers: &HeaderMap,
    failed: CallbackError,
    flow: Option<LoginFlow>,
) -> Response {
    let answer = failed.error.into_response();
    let is_link = flow.as_ref().is_some_and(|f| f.link.is_some());
    let problem = match (failed.problem, is_link) {
        (Problem::Expired, true) => Problem::LinkExpired,
        (Problem::Cancelled, true) => Problem::LinkCancelled,
        (Problem::Failed, true) => Problem::LinkFailed,
        (Problem::NotInvited, true) => Problem::LinkNotInvited,
        (Problem::Expired, false) => {
            match cookie(headers, SESSION_COOKIE).filter(|s| !s.is_empty()) {
                Some(secret)
                    if ruum_core::identity::auth::authenticate_session(
                        &state.services,
                        &secret,
                    )
                    .await
                    .is_ok() =>
                {
                    Problem::SignedInAlready
                }
                _ => Problem::Expired,
            }
        }
        (other, _) => other,
    };
    let asked = flow.as_ref().and_then(|f| f.language);
    let return_to = flow.map(|f| f.start.return_to);
    sign_in_page::page(state, headers, answer, problem, asked, return_to.as_deref())
}

/// OIDC callback. `GET /v1/auth/callback` (operationId `loginCallback`).
///
/// The callback reads only the state cookie of its own flow, named by the `state` parameter
/// ([`login_cookie_name`]). Success or refusal ends the flow: the response clears that cookie,
/// and the legacy `ruum_login` cookie, when the request carries them. Other flows' cookies stay.
///
/// A sign-in writes `auth.login` (IP, user agent, the `sessions.id` of the new session) in the
/// user's home tenant, and nowhere else (decision 0003-4); other tenants get their row at the
/// first use of the session there ([`crate::auth::note_session_use`]). The write is
/// synchronous: when it fails, the new session ends and the sign-in fails (design 15).
pub async fn login_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<QueryParams<CallbackQuery>, Response>,
) -> Response {
    let q = match query {
        Ok(QueryParams(q)) => q,
        // The query names no flow, so there is no flow cookie to read or to clear.
        Err(answer) if sign_in_page::wants_page(&headers) => {
            return sign_in_page::page(&state, &headers, answer, Problem::Failed, None, None);
        }
        Err(answer) => return answer,
    };
    let flow_cookie = q
        .state
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(login_cookie_name);
    let state_param = q.state.clone().unwrap_or_default();
    let mut res = match finish_callback(&state, &headers, q, flow_cookie.as_deref()).await {
        Ok(res) => res,
        Err(failed) if sign_in_page::wants_page(&headers) => {
            let flow = flow_cookie
                .as_deref()
                .and_then(|name| cookie(&headers, name))
                .and_then(|sealed| read_login_flow(&state, &sealed))
                .filter(|f| {
                    secret::constant_time_eq(state_param.as_bytes(), f.start.state.as_bytes())
                });
            callback_page(&state, &headers, failed, flow).await
        }
        Err(failed) => failed.error.into_response(),
    };
    let sent = request_cookies(&headers);
    for name in flow_cookie.iter().map(String::as_str).chain([LOGIN_COOKIE]) {
        if sent.iter().any(|(n, _)| n == name)
            && let Ok(v) =
                HeaderValue::from_str(&set_cookie(&state, name, "", LOGIN_COOKIE_PATH, 0, true))
        {
            res.headers_mut().append(SET_COOKIE, v);
        }
    }
    res
}

/// The allow-list of a closed server (staging, review 1 B-5): an address that is not on it gets no
/// user, no personal tenant and no session. An identity that could not sign in is not linked either
/// (card A-34): the person could take it for a way in and remove the one that works.
fn check_invited(
    state: &AppState,
    login: &ruum_core::identity::VerifiedLogin,
) -> Result<(), CallbackError> {
    match &state.config.signup {
        Some(list) if !list.allows(login.email.as_deref(), login.email_verified) => {
            Err(login_refused(
                "email_not_allowed",
                Problem::NotInvited,
                HttpError(Error::Api(
                    ApiError::new(
                        ErrorCode::Unauthenticated,
                        "this server is open only to invited addresses, and yours is not one of them",
                    )
                    .with_hint("ask the operator to add your address to the allow-list"),
                )),
            ))
        }
        _ => Ok(()),
    }
}

/// The callback without the clearing of the flow cookie. `flow_cookie` is the name of the state
/// cookie of the flow that the `state` parameter names.
async fn finish_callback(
    state: &AppState,
    headers: &HeaderMap,
    q: CallbackQuery,
    flow_cookie: Option<&str>,
) -> Result<Response, CallbackError> {
    if let Some(e) = q.error {
        return Err(login_refused(
            "provider_error",
            match e.as_str() {
                "access_denied" => Problem::Cancelled,
                _ => Problem::Failed,
            },
            HttpError(Error::Api(
                ApiError::new(
                    ErrorCode::Unauthenticated,
                    format!("the identity provider refused the sign-in: {e}"),
                )
                .with_hint("start the sign-in again at /v1/auth/login"),
            )),
        ));
    }
    // No state parameter, or no cookie for the flow it names (a sign-in that ran out of time,
    // was finished already, began in another browser, or a state that was changed on the way).
    let sealed = flow_cookie
        .and_then(|name| cookie(headers, name))
        .ok_or_else(|| {
            login_refused(
                "state_missing",
                Problem::Expired,
                bad_request(
                    "the sign-in state cookie is missing",
                    "start the sign-in again at /v1/auth/login",
                ),
            )
        })?;
    let flow = open_login_flow(state, &sealed).ok_or_else(|| {
        login_refused(
            "state_invalid",
            Problem::Expired,
            bad_request(
                "the sign-in state is not valid or has expired",
                "start the sign-in again at /v1/auth/login",
            ),
        )
    })?;
    let start = flow.start;
    let state_param = q.state.unwrap_or_default();
    if !secret::constant_time_eq(state_param.as_bytes(), start.state.as_bytes()) {
        return Err(login_refused(
            "state_mismatch",
            Problem::Expired,
            bad_request(
                "the sign-in state does not match",
                "start the sign-in again at /v1/auth/login",
            ),
        ));
    }
    let code = q.code.filter(|c| !c.is_empty()).ok_or_else(|| {
        login_refused(
            "code_missing",
            Problem::Failed,
            bad_request("the code is missing", "start the sign-in again"),
        )
    })?;
    if let Some(target) = flow.link {
        return finish_link_callback(state, headers, start, &code, target).await;
    }
    let login = state
        .services
        .oidc
        .finish_login(&code, &start)
        .await
        .map_err(|e| {
            let (reason, problem) = code_failure(&e);
            login_refused(reason, problem, HttpError(e))
        })?;
    // The check runs before the upsert, so nothing is written for a refused address.
    check_invited(state, &login)?;
    let user = state.services.identity.upsert_from_login(&login).await?;
    let user_agent = headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // The session keeps the identity of this sign-in: the platform admin check reads it (card
    // ADMIN-1), never the other identities of the account.
    let (session, session_secret) = state
        .services
        .identity
        .create_session_signed_in(user.id, user_agent, &login.issuer, &login.subject)
        .await?;
    // The person can remove this identity while the sign-in runs. The removal ends the sessions
    // that it finds; one that started without the identity ends here (card A-34).
    let identity = state.services.identity.session_identity(session.id).await?;
    if identity.is_none() {
        // Not found: the removal ended it.
        let _ = state
            .services
            .identity
            .end_session(user.id, session.id)
            .await;
        return Err(login_refused(
            "identity_removed",
            Problem::Expired,
            HttpError(ruum_core::identity::unauthenticated(
                "this way to sign in was removed",
                "sign in again",
            )),
        ));
    }
    if let Err(e) = events::sign_in(
        state.services.audit.as_ref(),
        user.home_tenant_id,
        user.id,
        "oidc",
        Some(session.id),
        &current_client(),
    )
    .await
    {
        // Fail closed: no audit row, no session.
        if let Err(end) = state
            .services
            .identity
            .end_session(user.id, session.id)
            .await
        {
            tracing::warn!(error = %end, "could not end the session of a failed sign-in");
        }
        return Err(e.into());
    }
    // Every sign-in binds the email grants of the user's verified email (decision 0003-2
    // (b)). A failure does not fail the sign-in; the grants stay email grants.
    if let Err(e) = state
        .services
        .identity
        .bind_email_grants(user.id, session.id, true)
        .await
    {
        tracing::warn!(error = %e, user = %user.id, "could not bind email grants");
    }
    // Bound to the session (decision 0002-3): the check recomputes it from the session cookie.
    let csrf = ruum_core::identity::csrf_token(&session_secret);
    let max_age = SESSION_DAYS * 24 * 3600;
    let return_to = if valid_return_to(&start.return_to) {
        start.return_to
    } else {
        "/".into()
    };
    let done = redirect(
        &return_to,
        &[
            set_cookie(state, SESSION_COOKIE, &session_secret, "/", max_age, true),
            set_cookie(state, CSRF_COOKIE, &csrf, "/", max_age, false),
        ],
    )?;
    Ok(done)
}

/// Completes the link-mode branch of `GET /v1/auth/callback` (card A-34, design 4.2.1).
///
/// Protects against:
/// 1. A link started by somebody else: requires a live `ruum_session` cookie belonging to the
///    exact `(user_id, session_id)` sealed in the flow cookie and stored in `identity_link_flows`.
/// 2. A session that ended meanwhile: checked via `authenticate_session`, checked when spending
///    the server-side flow, and re-checked `for share` inside `link_identity`.
/// 3. Callback replay across replicas or concurrent requests: `consume_identity_link_flow` spends
///    the flow row atomically before the OIDC code is exchanged.
/// 4. Taking another account's identity or trusting an unverified email: enforced inside
///    `link_identity`.
/// 5. An identity that this server would not let in: the allow-list, as for a sign-in.
async fn finish_link_callback(
    state: &AppState,
    headers: &HeaderMap,
    start: LoginStart,
    code: &str,
    target: LinkTarget,
) -> Result<Response, CallbackError> {
    let session_secret = cookie(headers, SESSION_COOKIE)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            login_refused(
                "link_session_ended",
                Problem::LinkSessionEnded,
                HttpError(ruum_core::identity::unauthenticated(
                    "your session has ended",
                    "sign in again and try from your account page",
                )),
            )
        })?;
    let who = ruum_core::identity::auth::authenticate_session(&state.services, &session_secret)
        .await
        .map_err(|e| {
            login_refused(
                "link_session_ended",
                Problem::LinkSessionEnded,
                HttpError(e),
            )
        })?;
    if who.user() != Some(target.user_id) || who.session_id != Some(target.session_id) {
        return Err(login_refused(
            "link_session_mismatch",
            Problem::LinkExpired,
            HttpError(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "this link request belongs to another session",
                )
                .with_hint("start again from your account page"),
            )),
        ));
    }
    let spent = state
        .services
        .identity
        .consume_identity_link_flow(target.user_id, target.session_id, &start.state)
        .await
        .map_err(|e| CallbackError {
            problem: Problem::LinkFailed,
            error: HttpError(e),
        })?;
    if !spent {
        return Err(login_refused(
            "link_flow_used",
            Problem::LinkExpired,
            bad_request(
                "this link request has expired or was already used",
                "start again from your account page",
            ),
        ));
    }
    let login = state
        .services
        .oidc
        .finish_login(code, &start)
        .await
        .map_err(|e| {
            let (reason, problem) = code_failure(&e);
            let problem = match problem {
                Problem::Expired => Problem::LinkExpired,
                _ => Problem::LinkFailed,
            };
            login_refused(reason, problem, HttpError(e))
        })?;
    check_invited(state, &login)?;
    let outcome = state
        .services
        .identity
        .link_identity(target.user_id, target.session_id, &login, &current_client())
        .await
        .map_err(|e| {
            let api = e.to_api();
            match api.code {
                ErrorCode::Conflict => login_refused(
                    "link_already_taken",
                    Problem::LinkAlreadyTaken(target.idp),
                    HttpError(e),
                ),
                ErrorCode::Unauthenticated => login_refused(
                    "link_session_ended",
                    Problem::LinkSessionEnded,
                    HttpError(e),
                ),
                _ => CallbackError {
                    problem: Problem::LinkFailed,
                    error: HttpError(e),
                },
            }
        })?;
    let status_param = match outcome {
        LinkIdentityOutcome::Linked(_) => "added",
        LinkIdentityOutcome::AlreadyMine(_) => "already_linked",
    };
    let return_to = if valid_return_to(&start.return_to) {
        start.return_to
    } else {
        "/account".into()
    };
    let destination = append_query_param(&return_to, "linked", status_param);
    Ok(redirect(&destination, &[])?)
}

/// Sign out. `POST /v1/auth/logout` (operationId `logout`).
pub async fn logout(
    State(state): State<AppState>,
    Principal(who): Principal,
) -> ApiResult<Response> {
    refuse_share_link(&who)?;
    if let (Some(session), Some(user)) = (who.session_id, who.user()) {
        // `auth.logout` in the home tenant first: a failed write fails the sign-out (design 15).
        let home = state.services.identity.get_user(user).await?.home_tenant_id;
        events::sign_out(state.services.audit.as_ref(), home, user, &current_client()).await?;
        state.services.identity.end_session(user, session).await?;
    }
    let logout_url = state.services.oidc.logout_url(None).await?;
    let mut res = Json(json!({ "logout_url": logout_url })).into_response();
    for c in [
        set_cookie(&state, SESSION_COOKIE, "", "/", 0, true),
        set_cookie(&state, CSRF_COOKIE, "", "/", 0, false),
    ] {
        if let Ok(v) = HeaderValue::from_str(&c) {
            res.headers_mut().append(SET_COOKIE, v);
        }
    }
    Ok(res)
}

/// Binds the pending email grants of a web session's user (decision 0003-2 (b)): only for a
/// user signed in with the session cookie, never for agent tokens, app passwords, share-link
/// tokens or bearer tokens. `force` skips the 60-second throttle. A failure is logged; the
/// request goes on (the grants stay email grants).
pub(crate) async fn bind_for_session(
    state: &AppState,
    who: &ruum_core::identity::Authenticated,
    force: bool,
) {
    let (Some(session), PrincipalKind::User, None) =
        (who.session_id, who.actor.actor.kind, who.bound_tenant)
    else {
        return;
    };
    let user = ruum_core::UserId(who.actor.actor.id.0);
    if let Err(e) = state
        .services
        .identity
        .bind_email_grants(user, session, force)
        .await
    {
        tracing::warn!(error = %e, %user, "could not bind email grants");
    }
}

/// The cookies of the web session of this request with the time that the session has now. The
/// server moves the end of a session at each use, but the browser drops the cookies at the time
/// they were set with: without this, a person who uses Ruum every day is signed out 30 days
/// after the sign-in (card MAIL-1, AUTH-6). Empty for a request without the session cookie.
async fn renewed_cookies(
    state: &AppState,
    headers: &HeaderMap,
    who: &ruum_core::identity::Authenticated,
) -> ApiResult<Vec<String>> {
    let (Some(id), Some(user)) = (who.session_id, who.user()) else {
        return Ok(Vec::new());
    };
    let Some(secret) = cookie(headers, SESSION_COOKIE).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let sessions = state.services.identity.sessions_of(user).await?;
    let Some(session) = sessions.into_iter().find(|s| s.id == id) else {
        return Ok(Vec::new());
    };
    let max_age = (session.expires_at - ruum_core::now()).whole_seconds();
    if max_age <= 0 {
        return Ok(Vec::new());
    }
    let csrf = ruum_core::identity::csrf_token(&secret);
    Ok(vec![
        set_cookie(state, SESSION_COOKIE, &secret, "/", max_age, true),
        set_cookie(state, CSRF_COOKIE, &csrf, "/", max_age, false),
    ])
}

/// The signed-in principal. `GET /v1/me` (operationId `getMe`). The web UI calls it when it
/// opens, so this answer also renews the session cookies ([`renewed_cookies`]).
pub async fn get_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Principal(who): Principal,
) -> ApiResult<Response> {
    refuse_share_link(&who)?;
    let user_id = who.user().ok_or_else(Error::user_required)?;
    bind_for_session(&state, &who, false).await;
    let user = state.services.identity.get_user(user_id).await?;
    let agent = match (who.actor.actor.kind, who.bound_tenant) {
        (PrincipalKind::Agent, Some(t)) => Some(
            state
                .services
                .agents
                .authenticate(t, ruum_core::AgentId(who.actor.actor.id.0))
                .await?,
        ),
        _ => None,
    };
    let mut me = json!({
        "actor": who.actor.actor,
        "on_behalf_of": who.actor.on_behalf_of,
        "user": user,
        "agent": agent,
        "bound_tenant_id": who.bound_tenant,
    });
    // The preferences are the user's own: an agent does not get them.
    if let Ok(uid) = require_user(&who) {
        me["preferences"] = json!(state.services.identity.preferences_of(uid).await?);
    }
    let cookies = renewed_cookies(&state, &headers, &who).await?;
    let mut res = Json(me).into_response();
    if !cookies.is_empty() {
        // An answer with a session cookie stays out of every cache.
        res.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
    }
    for c in &cookies {
        if let Ok(v) = HeaderValue::from_str(c) {
            res.headers_mut().append(SET_COOKIE, v);
        }
    }
    Ok(res)
}

/// A field that may be absent (`None`), `null` (`Some(None)`) or a value.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePreferences {
    #[serde(default, deserialize_with = "present")]
    locale: Option<Option<String>>,
}

/// Change the preferences of the signed-in user. `PATCH /v1/me/preferences` (operationId
/// `updateMyPreferences`). Users only.
pub async fn update_my_preferences(
    State(state): State<AppState>,
    Principal(who): Principal,
    JsonBody(body): JsonBody<UpdatePreferences>,
) -> ApiResult<Json<Value>> {
    let user = require_user(&who)?;
    let identity = &state.services.identity;
    let prefs = match body.locale {
        Some(locale) => {
            ruum_core::identity::check_locale(locale.as_deref())?;
            identity.set_locale(user, locale).await?
        }
        None => identity.preferences_of(user).await?,
    };
    Ok(Json(json!(prefs)))
}

/// Linked identities of the signed-in user. `GET /v1/me/identities` (operationId `listMyIdentities`).
pub async fn list_my_identities(
    State(state): State<AppState>,
    Principal(who): Principal,
) -> ApiResult<Json<Value>> {
    let user = require_user(&who)?;
    let identities = state.services.identity.identities_of(user).await?;
    // Two identities can have the same address: this tells the person which one is in use here.
    let current = match who.session_id {
        Some(session) => {
            let found = state.services.identity.session_identity(session).await?;
            Some(found.map(|(identity, _)| identity.id))
        }
        None => None,
    };
    let items = identities
        .into_iter()
        .map(|identity| ListedIdentity {
            current_session: current.map(|c| c == Some(identity.id)),
            identity,
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({ "items": items })))
}

/// An identity in the answer of `listMyIdentities`.
#[derive(Serialize)]
struct ListedIdentity {
    #[serde(flatten)]
    identity: ruum_core::identity::Identity,
    /// Whether the web session that asks began with this identity. Absent without a web session.
    #[serde(skip_serializing_if = "Option::is_none")]
    current_session: Option<bool>,
}

/// Requires a person's interactive web session (not an agent, share link, bearer token, or app
/// password) for changing sign-in methods (card A-34).
fn require_web_session_user(
    who: &ruum_core::identity::Authenticated,
) -> ApiResult<(ruum_core::UserId, Uuid)> {
    let user = require_user(who)?;
    if who.bound_tenant.is_some() || who.scope.is_some() {
        return Err(HttpError(Error::Api(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "sign in with the web interface to change your ways to sign in",
            )
            .with_hint("web_session_required"),
        )));
    }
    let session = who.session_id.ok_or_else(|| {
        HttpError(Error::Api(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "sign in with the web interface to change your ways to sign in",
            )
            .with_hint("web_session_required"),
        ))
    })?;
    Ok((user, session))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct StartIdentityLinkRequest {
    #[serde(default)]
    idp: Option<String>,
    #[serde(default)]
    return_to: Option<String>,
    #[serde(default)]
    ui_locales: Option<String>,
}

/// Start linking an extra sign-in identity to the signed-in user's account.
/// `POST /v1/me/identities/link` (operationId `startIdentityLink`).
///
/// Requires a live web session created within [`ruum_core::identity::LINK_SIGN_IN_MINUTES`]
/// (10 minutes, design 4.2.1). Sets the flow cookie bound to this user and session and returns
/// `{ "authorize_url": "..." }` with `Cache-Control: no-store`.
pub async fn start_identity_link(
    State(state): State<AppState>,
    Principal(who): Principal,
    JsonBody(body): JsonBody<StartIdentityLinkRequest>,
) -> ApiResult<Response> {
    let (user, session_id) = require_web_session_user(&who)?;
    let back_to = body.return_to.unwrap_or_else(|| "/account".into());
    if !valid_return_to(&back_to) {
        return Err(bad_request(
            "return_to must be a relative path of the web UI",
            "use a path such as /account",
        ));
    }
    if back_to.len() > LINK_RETURN_TO_MAX {
        return Err(bad_request(
            "the address to return to after adding a sign-in method is too long",
            "use a shorter return_to such as /account",
        ));
    }
    let idp = body.idp.as_deref().map(Idp::parse);
    if idp == Some(None) {
        return Err(bad_request(
            "idp must be google, microsoft or passkey",
            "leave idp out to choose at the identity provider",
        ));
    }
    let language = login_language(body.ui_locales.as_deref())?;
    let created_at = state
        .services
        .identity
        .session_created_at(user, session_id)
        .await?
        .ok_or_else(|| {
            HttpError(ruum_core::identity::unauthenticated(
                "your session has ended",
                "sign in again",
            ))
        })?;
    if !is_fresh_sign_in(created_at, ruum_core::now()) {
        return Err(HttpError(fresh_sign_in_required()));
    }
    let mut start = state
        .services
        .oidc
        .start_link(Some(back_to), body.idp, language)
        .await?;
    let authorize_url = std::mem::take(&mut start.authorize_url);
    let state_value = start.state.clone();
    let flow = LoginFlow {
        start,
        issued_ms: i64::try_from(ruum_core::now().unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
        language,
        link: Some(LinkTarget {
            user_id: user,
            session_id,
            idp: idp.flatten(),
        }),
    };
    let name = login_cookie_name(&flow.start.state);
    let Some(sealed) = seal_login_flow(&state, &name, &flow)? else {
        return Err(bad_request(
            "the address to return to after adding a sign-in method is too long",
            "use a shorter return_to such as /account",
        ));
    };
    state
        .services
        .identity
        .create_identity_link_flow(NewIdentityLinkFlow {
            user,
            session: session_id,
            state: state_value,
            ttl_seconds: LINK_FLOW_SECONDS,
        })
        .await?;
    let cookie = set_cookie(
        &state,
        &name,
        &sealed,
        LOGIN_COOKIE_PATH,
        LINK_KEEP_SECONDS,
        true,
    );
    let mut res = Json(json!({ "authorize_url": authorize_url })).into_response();
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(SET_COOKIE, v);
    }
    Ok(res)
}

/// Remove a linked identity from the signed-in user's account.
/// `DELETE /v1/me/identities/{identity_id}` (operationId `removeMyIdentity`).
///
/// Requires a fresh web session (within 10 minutes) and at least one other linked identity
/// remaining.
pub async fn remove_my_identity(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(identity_id): Path<String>,
) -> ApiResult<StatusCode> {
    let (user, session_id) = require_web_session_user(&who)?;
    let id: Uuid = identity_id
        .parse()
        .map_err(|_| HttpError(Error::not_found("identity")))?;
    state
        .services
        .identity
        .remove_identity(user, session_id, id, &current_client())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Web sessions of the signed-in user. `GET /v1/me/sessions` (operationId `listMySessions`).
pub async fn list_my_sessions(
    State(state): State<AppState>,
    Principal(who): Principal,
) -> ApiResult<Json<Value>> {
    let user = require_user(&who)?;
    let sessions = state.services.identity.sessions_of(user).await?;
    let items: Vec<Value> = sessions
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "created_at": rfc3339(s.created_at),
                "expires_at": rfc3339(s.expires_at),
                "last_seen_at": rfc3339(s.last_seen_at),
                "user_agent": s.user_agent,
                "current": who.session_id == Some(s.id),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// End one web session. `DELETE /v1/me/sessions/{session_id}` (operationId `endSession`).
pub async fn end_session(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(session_id): Path<String>,
) -> ApiResult<StatusCode> {
    let user = require_user(&who)?;
    let id: Uuid = session_id
        .parse()
        .map_err(|_| HttpError(Error::not_found("session")))?;
    // Another user's session is `not_found` here, before any audit row.
    state.services.identity.end_session(user, id).await?;
    let home = state.services.identity.get_user(user).await?.home_tenant_id;
    events::sign_out(state.services.audit.as_ref(), home, user, &current_client()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// App passwords of the signed-in user in one tenant. `GET /v1/me/app-passwords` (operationId
/// `listAppPasswords`).
pub async fn list_app_passwords(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
) -> ApiResult<Json<Value>> {
    let items = state.services.identity.list_app_passwords(&ctx).await?;
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
pub struct CreateAppPassword {
    name: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
}

/// Create a WebDAV app password. `POST /v1/me/app-passwords` (operationId `createAppPassword`).
pub async fn create_app_password(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    JsonBody(body): JsonBody<CreateAppPassword>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (pw, secret) = state
        .services
        .identity
        .create_app_password(&ctx, body.name, body.expires_at)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "app_password": pw,
            "secret": secret,
            "dav_url": state.config.dav_url,
        })),
    ))
}

/// Revoke an app password. `DELETE /v1/me/app-passwords/{app_password_id}` (operationId
/// `revokeAppPassword`).
pub async fn revoke_app_password(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    ruum_core::actor::require_user_actor(&ctx)?;
    let id: AppPasswordId = id
        .parse()
        .map_err(|_| HttpError(Error::not_found("app password")))?;
    state
        .services
        .identity
        .revoke_app_password(&ctx, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::{AppState, router};
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use http_body_util::BodyExt;
    use ruum_core::agents::memory::MemoryAgentStore;
    use ruum_core::agents::oauth::MemoryOAuthServer;
    use ruum_core::audit::events::ClientInfo;
    use ruum_core::error::Result as CoreResult;
    use ruum_core::identity::memory::{
        MemoryArea, MemoryDeps, MemoryIdentityStore, MemoryOidcClient,
    };
    use ruum_core::identity::{
        AppPassword, Authenticated, Identity, IdentityStore, Session, User, UserPreferences,
        VerifiedLogin,
    };
    use ruum_core::tenants::memory::MemoryTenantStore;
    use ruum_core::{Context, Services, UserId};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;

    /// An app with the identity area alone (no authz, journal or audit), and the fake provider.
    pub(crate) fn app() -> (axum::Router, Arc<MemoryOidcClient>, AppState) {
        let mut s = Services::in_memory();
        let oidc = Arc::new(MemoryOidcClient::default());
        let area = Arc::new(MemoryArea::new(MemoryDeps {
            tokens: s.tokens.clone(),
            ..MemoryDeps::default()
        }));
        s.identity = Arc::new(MemoryIdentityStore::new(area.clone()));
        s.tenants = Arc::new(MemoryTenantStore::new(area.clone()));
        s.agents = Arc::new(MemoryAgentStore::new(area.clone()));
        s.oauth = Arc::new(MemoryOAuthServer::new(area));
        s.oidc = oidc.clone();
        let state = AppState::new(s, crate::ApiConfig::default());
        (router(state.clone()), oidc, state)
    }

    pub(crate) struct Res {
        pub status: StatusCode,
        pub headers: axum::http::HeaderMap,
        pub body: Value,
    }

    pub(crate) async fn call(
        app: &axum::Router,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Res {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Res {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    fn cookie_value(res: &Res, name: &str) -> String {
        res.headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|c| c.strip_prefix(&format!("{name}=")))
            .map(|c| c.split(';').next().unwrap().to_string())
            .unwrap_or_default()
    }

    /// The sign-in flow cookie that a login response sets, as `name=value` for a `Cookie` header.
    pub(crate) fn login_cookie(res: &Res) -> String {
        res.headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter(|c| {
                c.starts_with(ruum_core::identity::LOGIN_COOKIE_PREFIX) && !c.contains("Max-Age=0")
            })
            .map(|c| c.split(';').next().unwrap().to_string())
            .next()
            .expect("a sign-in flow cookie")
    }

    /// Signs in through the fake provider and returns the session and CSRF cookie values.
    pub(crate) async fn sign_in(
        app: &axum::Router,
        oidc: &MemoryOidcClient,
        email: &str,
    ) -> (String, String) {
        let start = call(
            app,
            Method::GET,
            "/v1/auth/login?return_to=%2Ffiles",
            &[],
            None,
        )
        .await;
        assert_eq!(start.status, StatusCode::FOUND);
        let location = start.headers["location"].to_str().unwrap().to_string();
        let state = url::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let login_cookie = login_cookie(&start);
        oidc.add_login(
            "code-1",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: email.into(),
                email: Some(email.into()),
                email_verified: true,
                name: Some("Mari".into()),
                id_token: None,
            },
        );
        // A wrong state is refused.
        let bad = call(
            app,
            Method::GET,
            "/v1/auth/callback?code=code-1&state=wrong",
            &[("cookie", &login_cookie)],
            None,
        )
        .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        let cb = call(
            app,
            Method::GET,
            &format!("/v1/auth/callback?code=code-1&state={state}"),
            &[("cookie", &login_cookie)],
            None,
        )
        .await;
        assert_eq!(cb.status, StatusCode::FOUND);
        assert_eq!(cb.headers["location"], "/files");
        let set: Vec<&str> = cb
            .headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert!(set.iter().any(|c| c.starts_with("ruum_session=")
            && c.contains("HttpOnly")
            && c.contains("Secure")));
        (
            cookie_value(&cb, "ruum_session"),
            cookie_value(&cb, "ruum_csrf"),
        )
    }

    /// A browser's cookie jar for the sign-in tests: it applies `Set-Cookie` headers in order.
    #[derive(Default)]
    struct Jar(std::collections::BTreeMap<String, String>);

    impl Jar {
        fn apply(&mut self, res: &Res) {
            for c in res.headers.get_all("set-cookie").iter() {
                let c = c.to_str().unwrap();
                let (name, value) = c.split(';').next().unwrap().split_once('=').unwrap();
                if c.contains("Max-Age=0") {
                    self.0.remove(name);
                } else {
                    self.0.insert(name.to_string(), value.to_string());
                }
            }
        }

        fn header(&self) -> String {
            self.0
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ")
        }

        fn login_flows(&self) -> Vec<String> {
            self.0
                .keys()
                .filter(|k| k.starts_with("ruum_login_"))
                .cloned()
                .collect()
        }
    }

    /// The names of the cookies that a response clears.
    fn cleared(res: &Res) -> Vec<String> {
        res.headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter(|c| c.contains("Max-Age=0"))
            .map(|c| c.split('=').next().unwrap().to_string())
            .collect()
    }

    /// Starts a sign-in with the cookies of `jar`, applies the response to it and returns the
    /// state of the new flow.
    async fn start_flow(app: &axum::Router, jar: &mut Jar) -> String {
        let cookie = jar.header();
        let headers: Vec<(&str, &str)> = if cookie.is_empty() {
            vec![]
        } else {
            vec![("cookie", &cookie)]
        };
        let start = call(app, Method::GET, "/v1/auth/login", &headers, None).await;
        assert_eq!(start.status, StatusCode::FOUND);
        let set: Vec<&str> = start
            .headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        let flow = set
            .iter()
            .find(|c| c.starts_with("ruum_login_") && !c.contains("Max-Age=0"))
            .expect("a flow cookie");
        for attr in [
            "Path=/v1/auth",
            "Max-Age=14400",
            "SameSite=Lax",
            "HttpOnly",
            "Secure",
        ] {
            assert!(flow.contains(attr), "{flow} lacks {attr}");
        }
        jar.apply(&start);
        let location = start.headers["location"].to_str().unwrap().to_string();
        url::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned()
    }

    async fn finish_flow(
        app: &axum::Router,
        oidc: &MemoryOidcClient,
        jar: &mut Jar,
        code: &str,
        state: &str,
    ) -> Res {
        oidc.add_login(
            code,
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: format!("sub-{code}"),
                email: Some(format!("{code}@example.test")),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        let res = call(
            app,
            Method::GET,
            &format!("/v1/auth/callback?code={code}&state={state}"),
            &[("cookie", &jar.header())],
            None,
        )
        .await;
        jar.apply(&res);
        res
    }

    /// Two sign-ins started in two tabs both finish, in either order, and each callback clears
    /// only its own flow cookie (backlog A-30).
    #[tokio::test]
    async fn parallel_sign_ins_finish_in_either_order() {
        let (app, oidc, _) = app();
        for first_wins in [true, false] {
            let mut jar = Jar::default();
            let a = start_flow(&app, &mut jar).await;
            let b = start_flow(&app, &mut jar).await;
            let (name_a, name_b) = (super::login_cookie_name(&a), super::login_cookie_name(&b));
            assert_ne!(name_a, name_b);
            assert_eq!(jar.login_flows().len(), 2);
            let order = if first_wins {
                [(a.as_str(), &name_a), (b.as_str(), &name_b)]
            } else {
                [(b.as_str(), &name_b), (a.as_str(), &name_a)]
            };
            for (i, (st, name)) in order.into_iter().enumerate() {
                let code = format!("par-{first_wins}-{i}");
                let res = finish_flow(&app, &oidc, &mut jar, &code, st).await;
                assert_eq!(res.status, StatusCode::FOUND, "{:?}", res.body);
                assert_eq!(cleared(&res), vec![name.clone()]);
                assert!(!cookie_value(&res, "ruum_session").is_empty());
            }
            assert!(jar.login_flows().is_empty());
        }
    }

    /// A callback whose state names no flow cookie is refused (`state_missing`) and leaves the
    /// cookies of other flows alone; a missing state too.
    #[tokio::test]
    async fn a_callback_with_an_unknown_state_touches_no_other_flow() {
        let (app, oidc, _) = app();
        let mut jar = Jar::default();
        let a = start_flow(&app, &mut jar).await;
        for uri in [
            "/v1/auth/callback?code=x&state=unknown",
            "/v1/auth/callback?code=x",
            "/v1/auth/callback?error=access_denied&state=unknown",
        ] {
            let res = call(&app, Method::GET, uri, &[("cookie", &jar.header())], None).await;
            assert!(res.status.is_client_error(), "{uri}: {}", res.status);
            assert!(cleared(&res).is_empty(), "{uri}");
        }
        let res = finish_flow(&app, &oidc, &mut jar, "unknown-then-ok", &a).await;
        assert_eq!(res.status, StatusCode::FOUND);
    }

    /// A refused callback of a flow (here the provider's error) ends that flow: its cookie is
    /// cleared, the other flow's cookie stays.
    #[tokio::test]
    async fn a_refused_callback_clears_its_flow_cookie_only() {
        let (app, _, _) = app();
        let mut jar = Jar::default();
        let a = start_flow(&app, &mut jar).await;
        let b = start_flow(&app, &mut jar).await;
        let res = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?error=access_denied&state={a}"),
            &[("cookie", &jar.header())],
            None,
        )
        .await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED);
        assert_eq!(cleared(&res), vec![super::login_cookie_name(&a)]);
        jar.apply(&res);
        assert_eq!(jar.login_flows(), vec![super::login_cookie_name(&b)]);
    }

    /// The state cannot pick another flow's cookie in a useful way: a changed state names no
    /// cookie, and a flow's sealed state under the cookie name of another state is refused
    /// (`state_mismatch`) and its code is never used.
    #[tokio::test]
    async fn a_changed_state_cannot_use_another_flows_cookie() {
        let (app, oidc, _) = app();
        let mut jar = Jar::default();
        let a = start_flow(&app, &mut jar).await;
        let b = start_flow(&app, &mut jar).await;
        let (name_a, name_b) = (super::login_cookie_name(&a), super::login_cookie_name(&b));
        let sealed_b = jar.0[&name_b].clone();
        oidc.add_login(
            "swap",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "swap".into(),
                email: Some("swap@example.test".into()),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        // B's sealed state, stored under A's name, with A's state.
        let res = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=swap&state={a}"),
            &[("cookie", &format!("{name_a}={sealed_b}"))],
            None,
        )
        .await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
        assert_eq!(cookie_value(&res, "ruum_session"), "");
        // A changed state of B names no cookie.
        let changed = format!("{b}x");
        let res = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=swap&state={changed}"),
            &[("cookie", &jar.header())],
            None,
        )
        .await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
        assert!(cleared(&res).is_empty());
        // The code was not spent: B still finishes with it.
        let res = finish_flow(&app, &oidc, &mut jar, "swap", &b).await;
        assert_eq!(res.status, StatusCode::FOUND, "{:?}", res.body);
    }

    /// The login route keeps at most five flows: it clears the oldest flow cookies, flow
    /// cookies that do not open, and the legacy `ruum_login` cookie.
    #[tokio::test]
    async fn the_login_route_caps_the_sign_in_flows() {
        let (app, oidc, _) = app();
        let mut jar = Jar::default();
        jar.0.insert("ruum_login".into(), "legacy".into());
        jar.0
            .insert("ruum_login_00000000000000ff".into(), "not-sealed".into());
        let mut states = Vec::new();
        for _ in 0..7 {
            states.push(start_flow(&app, &mut jar).await);
            // Distinct issue times (milliseconds).
            tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        }
        assert!(!jar.0.contains_key("ruum_login"));
        let mut kept: Vec<String> = states[2..]
            .iter()
            .map(|s| super::login_cookie_name(s))
            .collect();
        kept.sort();
        assert_eq!(jar.login_flows(), kept);
        // The newest flows still finish; the oldest ones are gone.
        let res = finish_flow(&app, &oidc, &mut jar, "cap-new", &states[6]).await;
        assert_eq!(res.status, StatusCode::FOUND);
        let res = finish_flow(&app, &oidc, &mut jar, "cap-old", &states[0]).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    /// The bytes of the longest cookie that a response sets, name and value.
    fn longest_cookie(res: &Res) -> usize {
        res.headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().len())
            .max()
            .unwrap_or(0)
    }

    /// Card MAIL-1, AUTH-11: every flow cookie that the login route sets fits a browser (4,096
    /// bytes), and a return address that is too long is refused at once, not at the callback.
    #[tokio::test]
    async fn a_flow_cookie_always_fits_a_browser() {
        let (app, _, state) = app();
        let (mut fits, mut refused) = (0, 0);
        for len in [10, 1000, 2000, 2200, 2400, 2600, 3000, 6000] {
            let return_to = format!("/{}", "a".repeat(len));
            let res = call(
                &app,
                Method::GET,
                &format!("/v1/auth/login?return_to=%2F{}", "a".repeat(len)),
                &[],
                None,
            )
            .await;
            let can = super::sign_in_can_return_to(&state, &return_to).unwrap_or(false);
            if res.status == StatusCode::FOUND {
                fits += 1;
                assert!(can, "{len}");
                assert!(
                    longest_cookie(&res) <= 4096,
                    "{len}: {}",
                    longest_cookie(&res)
                );
            } else {
                refused += 1;
                assert!(!can, "{len}");
                assert_eq!(res.status, StatusCode::BAD_REQUEST, "{len}");
                assert_eq!(longest_cookie(&res), 0, "{len}");
            }
        }
        assert!(fits >= 3 && refused >= 2, "{fits} fit, {refused} refused");
    }

    /// Card MAIL-1, AUTH-6: `getMe` sends the session and CSRF cookies again with the time that
    /// the session has now, only to the holder of the session cookie.
    #[tokio::test]
    async fn get_me_renews_the_session_cookies() {
        let (app, oidc, _) = app();
        let (session, csrf) = sign_in(&app, &oidc, "renew@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let me = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        assert_eq!(me.status, StatusCode::OK);
        assert_eq!(cookie_value(&me, "ruum_session"), session);
        assert_eq!(cookie_value(&me, "ruum_csrf"), csrf);
        assert_eq!(me.headers["cache-control"], "no-store");
        for c in me.headers.get_all("set-cookie") {
            let c = c.to_str().unwrap();
            let age: i64 = c
                .split("Max-Age=")
                .nth(1)
                .and_then(|r| r.split(';').next())
                .and_then(|n| n.parse().ok())
                .unwrap();
            let month = super::SESSION_DAYS * 24 * 3600;
            assert!(age <= month && age > month - 600, "{c}");
        }
        let nobody = call(&app, Method::GET, "/v1/me", &[], None).await;
        assert_eq!(nobody.status, StatusCode::UNAUTHORIZED);
        assert!(nobody.headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn sign_in_session_csrf_and_logout() {
        let (app, oidc, _) = app();
        let (session, csrf) = sign_in(&app, &oidc, "mari@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let me = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        assert_eq!(me.status, StatusCode::OK);
        assert_eq!(me.body["user"]["email"], "mari@example.test");
        assert_eq!(me.body["actor"]["kind"], "user");
        let tenants = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(tenants.body["items"][0]["role"], "owner");
        let sessions = call(
            &app,
            Method::GET,
            "/v1/me/sessions",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(sessions.body["items"][0]["current"], true);
        // A write without the CSRF header is refused.
        let no_csrf = call(
            &app,
            Method::POST,
            "/v1/auth/logout",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
        let out = call(
            &app,
            Method::POST,
            "/v1/auth/logout",
            &[("cookie", &cookie), ("ruum-csrf", &csrf)],
            None,
        )
        .await;
        assert_eq!(out.status, StatusCode::OK);
        assert!(out.body["logout_url"].is_string());
        let after = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    }

    /// The language preference (design 12.4): `getMe` returns it, `updateMyPreferences` sets
    /// it, for the caller only.
    #[tokio::test]
    async fn preferences_are_the_users_own() {
        let (app, oidc, _) = app();
        let (session, csrf) = sign_in(&app, &oidc, "mari@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let mine: &[(&str, &str)] = &[("cookie", &cookie), ("ruum-csrf", &csrf)];
        let me = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        assert_eq!(me.body["preferences"], json!({ "locale": null }));
        // A write without the CSRF header is refused.
        let no_csrf = call(
            &app,
            Method::PATCH,
            "/v1/me/preferences",
            &[("cookie", &cookie)],
            Some(json!({ "locale": "et" })),
        )
        .await;
        assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
        let set = call(
            &app,
            Method::PATCH,
            "/v1/me/preferences",
            mine,
            Some(json!({ "locale": "et" })),
        )
        .await;
        assert_eq!(set.status, StatusCode::OK, "{}", set.body);
        assert_eq!(set.body, json!({ "locale": "et" }));
        let me = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        assert_eq!(me.body["preferences"]["locale"], "et");
        // Left out, it stays.
        let keep = call(
            &app,
            Method::PATCH,
            "/v1/me/preferences",
            mine,
            Some(json!({})),
        )
        .await;
        assert_eq!(keep.body["locale"], "et");
        // A tag that is not BCP 47, or an unknown field, is refused and changes nothing.
        for bad in [
            json!({ "locale": "Estonian" }),
            json!({ "locale": "et_EE" }),
        ] {
            let r = call(&app, Method::PATCH, "/v1/me/preferences", mine, Some(bad)).await;
            assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
            assert_eq!(r.body["error"]["code"], "validation_failed");
        }
        let unknown = call(
            &app,
            Method::PATCH,
            "/v1/me/preferences",
            mine,
            Some(json!({ "theme": "dark" })),
        )
        .await;
        assert!(unknown.status.is_client_error(), "{}", unknown.status);
        // Another user does not see or change Mari's preference.
        let (s2, c2) = sign_in(&app, &oidc, "jaan@example.test").await;
        let cookie2 = format!("ruum_session={s2}; ruum_csrf={c2}");
        let other = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie2)], None).await;
        assert_eq!(other.body["preferences"]["locale"], Value::Null);
        let me = call(&app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        assert_eq!(me.body["preferences"]["locale"], "et");
        // `null` clears it.
        let clear = call(
            &app,
            Method::PATCH,
            "/v1/me/preferences",
            mine,
            Some(json!({ "locale": null })),
        )
        .await;
        assert_eq!(clear.body, json!({ "locale": null }));
    }

    /// The CSRF value is bound to the session (decision 0002-3): a header and cookie pair that
    /// match each other but were not issued for this session fail, as after cookie tossing from
    /// a sibling host.
    #[tokio::test]
    async fn the_csrf_value_is_bound_to_the_session() {
        let (app, oidc, _) = app();
        let (session_a, csrf_a) = sign_in(&app, &oidc, "anna@example.test").await;
        let (_session_b, csrf_b) = sign_in(&app, &oidc, "berit@example.test").await;
        assert_ne!(csrf_a, csrf_b);
        let tossed = "attacker-chosen-value".to_string();
        for forged in [&csrf_b, &tossed] {
            let cookie = format!("ruum_session={session_a}; ruum_csrf={forged}");
            let r = call(
                &app,
                Method::POST,
                "/v1/auth/logout",
                &[("cookie", &cookie), ("ruum-csrf", forged)],
                None,
            )
            .await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{forged}");
            assert_eq!(r.body["error"]["code"], "permission_denied");
        }
        // The session still works, and its own value passes, also next to a tossed cookie.
        let cookie = format!("ruum_session={session_a}; ruum_csrf={tossed}");
        let ok = call(
            &app,
            Method::POST,
            "/v1/auth/logout",
            &[("cookie", &cookie), ("ruum-csrf", &csrf_a)],
            None,
        )
        .await;
        assert_eq!(ok.status, StatusCode::OK);
    }

    /// The tenant's freshness token cannot be read (the database is down): the request fails,
    /// it never goes on with a stale authz read (decision 0002-4).
    #[tokio::test]
    async fn a_failed_freshness_lookup_fails_the_request() {
        struct Broken;
        #[async_trait::async_trait]
        impl ruum_core::authz::Freshness for Broken {
            async fn tenant_token(
                &self,
                _: ruum_core::TenantId,
            ) -> ruum_core::Result<Option<ruum_core::authz::ConsistencyToken>> {
                Err(ruum_core::Error::Internal(
                    "the outbox cannot be read".into(),
                ))
            }
        }
        let (_, oidc, state) = app();
        let mut services = state.services.clone();
        services.freshness = Arc::new(Broken);
        let app = router(AppState::new(services, state.config.clone()));
        let (session, _csrf) = sign_in(&app, &oidc, "erik@example.test").await;
        let cookie = format!("ruum_session={session}");
        // Without a tenant there is nothing to read.
        let tenants = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(tenants.status, StatusCode::OK);
        let tenant = tenants.body["items"][0]["tenant"]["id"]
            .as_str()
            .or_else(|| tenants.body["items"][0]["id"].as_str())
            .expect("a tenant id")
            .to_string();
        for path in ["/v1/agents", "/v1/nodes/root", "/v1/trash"] {
            let r = call(
                &app,
                Method::GET,
                path,
                &[("cookie", &cookie), ("ruum-tenant", &tenant)],
                None,
            )
            .await;
            assert_eq!(
                r.status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{path}: {}",
                r.body
            );
        }
    }

    /// A new app password comes with the URL of the WebDAV host to mount (decision 0002-3).
    #[tokio::test]
    async fn a_new_app_password_names_the_dav_host() {
        let (app, oidc, _) = app();
        let (session, csrf) = sign_in(&app, &oidc, "dora@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let tenants = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let tenant = tenants.body["items"][0]["tenant"]["id"]
            .as_str()
            .or_else(|| tenants.body["items"][0]["id"].as_str())
            .expect("a tenant id")
            .to_string();
        let r = call(
            &app,
            Method::POST,
            "/v1/me/app-passwords",
            &[
                ("cookie", &cookie),
                ("ruum-csrf", &csrf),
                ("ruum-tenant", &tenant),
            ],
            Some(serde_json::json!({ "name": "Finder" })),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        assert_eq!(r.body["dav_url"], "https://dav.ruum.localhost/");
    }

    #[tokio::test]
    async fn unauthenticated_calls_point_to_the_resource_metadata() {
        let (app, _, _) = app();
        let r = call(&app, Method::GET, "/v1/me", &[], None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.body["error"]["code"], "unauthenticated");
        assert_eq!(
            r.headers["www-authenticate"],
            "Bearer resource_metadata=\"https://ruum.localhost/.well-known/oauth-protected-resource\""
        );
        let bad = call(
            &app,
            Method::GET,
            "/v1/me",
            &[("authorization", "Bearer nope")],
            None,
        )
        .await;
        assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
        let key = call(
            &app,
            Method::GET,
            "/v1/me",
            &[("authorization", "Bearer ruum_agent_xyz")],
            None,
        )
        .await;
        assert_eq!(key.status, StatusCode::UNAUTHORIZED);
        assert!(
            key.body["error"]["hint"]
                .as_str()
                .unwrap()
                .contains("exchange")
        );
        let jwks = call(&app, Method::GET, "/.well-known/jwks.json", &[], None).await;
        assert_eq!(jwks.body["keys"][0]["kty"], "OKP");
        let meta = call(
            &app,
            Method::GET,
            "/.well-known/oauth-protected-resource",
            &[],
            None,
        )
        .await;
        assert_eq!(meta.body["resource"], "https://ruum.localhost");
    }

    #[tokio::test]
    async fn agents_keys_tokens_and_idempotency_over_http() {
        let (app, oidc, _) = app();
        let (session, csrf) = sign_in(&app, &oidc, "kati@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let me = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let tid = me.body["items"][0]["tenant"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let user_headers = [
            ("cookie", cookie.as_str()),
            ("ruum-csrf", csrf.as_str()),
            ("ruum-tenant", tid.as_str()),
            ("idempotency-key", "register-agent-1"),
        ];
        let body = json!({ "name": "bot", "scope": { "subtree": null, "max_role": "edit" } });
        let a1 = call(
            &app,
            Method::POST,
            "/v1/agents",
            &user_headers,
            Some(body.clone()),
        )
        .await;
        assert_eq!(a1.status, StatusCode::CREATED, "{}", a1.body);
        // The retry gets the first answer; another body with the same key is refused.
        let a2 = call(&app, Method::POST, "/v1/agents", &user_headers, Some(body)).await;
        assert_eq!(a2.status, StatusCode::CREATED);
        assert_eq!(a2.body["id"], a1.body["id"]);
        assert_eq!(a2.headers["idempotent-replayed"], "true");
        let a3 = call(
            &app,
            Method::POST,
            "/v1/agents",
            &user_headers,
            Some(json!({ "name": "other", "scope": { "subtree": null, "max_role": "view" } })),
        )
        .await;
        assert_eq!(a3.status, StatusCode::CONFLICT);
        assert_eq!(a3.body["error"]["code"], "idempotency_key_reused");
        let agent = a1.body["id"].as_str().unwrap().to_string();
        let headers = &user_headers[..3];
        let key = call(
            &app,
            Method::POST,
            &format!("/v1/agents/{agent}/keys"),
            headers,
            Some(json!({})),
        )
        .await;
        assert_eq!(key.status, StatusCode::CREATED);
        let secret = key.body["secret"].as_str().unwrap().to_string();
        // A key made with an Idempotency-Key: the secret is not kept, so the retry gets 409
        // and never sees the secret again.
        let key_headers = [
            headers[0],
            headers[1],
            headers[2],
            ("idempotency-key", "create-key-0001"),
        ];
        let k1 = call(
            &app,
            Method::POST,
            &format!("/v1/agents/{agent}/keys"),
            &key_headers,
            Some(json!({ "name": "ci" })),
        )
        .await;
        assert_eq!(k1.status, StatusCode::CREATED, "{}", k1.body);
        let k1_secret = k1.body["secret"].as_str().unwrap().to_string();
        let k2 = call(
            &app,
            Method::POST,
            &format!("/v1/agents/{agent}/keys"),
            &key_headers,
            Some(json!({ "name": "ci" })),
        )
        .await;
        assert_eq!(k2.status, StatusCode::CONFLICT, "{}", k2.body);
        assert_eq!(k2.body["error"]["code"], "conflict");
        assert!(!k2.body.to_string().contains("ruum_agent_"));
        assert!(!k2.body.to_string().contains(&k1_secret));
        // The key exchange at the token endpoint (form body).
        let form = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange&subject_token={secret}\
             &subject_token_type=urn%3Aruum%3Aparams%3Aoauth%3Atoken-type%3Aapi-key"
        );
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/oauth/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["cache-control"], "no-store");
        let tok: Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let access = tok["access_token"].as_str().unwrap().to_string();
        let bearer = format!("Bearer {access}");
        // The agent is itself in /v1/me, bound to the tenant; it cannot make keys.
        let me = call(
            &app,
            Method::GET,
            "/v1/me",
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(me.body["actor"]["kind"], "agent");
        assert_eq!(me.body["bound_tenant_id"], tid.as_str());
        // The user's preferences are not the agent's to read or set.
        assert!(me.body.get("preferences").is_none(), "{}", me.body);
        let prefs = call(
            &app,
            Method::PATCH,
            "/v1/me/preferences",
            &[("authorization", &bearer)],
            Some(json!({ "locale": "et" })),
        )
        .await;
        assert_eq!(prefs.status, StatusCode::FORBIDDEN);
        assert_eq!(prefs.body["error"]["code"], "user_required");
        let mint = call(
            &app,
            Method::POST,
            &format!("/v1/agents/{agent}/keys"),
            &[("authorization", &bearer)],
            Some(json!({})),
        )
        .await;
        assert_eq!(mint.status, StatusCode::FORBIDDEN);
        assert_eq!(mint.body["error"]["code"], "user_required");
        // The hint names the page of the web UI with the public URL (decision 0003-7, fix 6).
        assert_eq!(
            mint.body["error"]["hint"],
            "ask the user to do this in the Ruum web UI at https://ruum.localhost/agents"
        );
        // Disable: the token stops at once.
        let off = call(
            &app,
            Method::POST,
            &format!("/v1/agents/{agent}/disable"),
            headers,
            None,
        )
        .await;
        assert_eq!(off.status, StatusCode::OK);
        let me = call(
            &app,
            Method::GET,
            "/v1/me",
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(me.status, StatusCode::FORBIDDEN);
        assert_eq!(me.body["error"]["code"], "agent_disabled");
        // A bad grant type is an OAuth error.
        let bad = call(
            &app,
            Method::POST,
            "/v1/oauth/token",
            &[],
            Some(json!({ "grant_type": "password" })),
        )
        .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        assert_eq!(bad.body["error"], "unsupported_grant_type");
    }

    /// Card IDEMP-1 (AUTH-8): the answer of the consent holds the one-time code, so it says
    /// `no-store` and the idempotency table does not keep it; a retry gets `409 conflict`.
    #[tokio::test]
    async fn an_oauth_code_is_never_kept_for_a_retry() {
        let (app, oidc, _) = app();
        let (session, csrf) = sign_in(&app, &oidc, "consent@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let me = [("cookie", cookie.as_str())];
        let tenants = call(&app, Method::GET, "/v1/tenants", &me, None).await;
        let tid = tenants.body["items"][0]["tenant"]["id"].clone();
        let reg = call(
            &app,
            Method::POST,
            "/v1/oauth/register",
            &[],
            Some(json!({ "client_name": "Claude", "redirect_uris": ["http://127.0.0.1:9999/cb"] })),
        )
        .await;
        let client = reg.body["client_id"].as_str().unwrap();
        let start = call(
            &app,
            Method::GET,
            &format!(
                "/v1/oauth/authorize?response_type=code&client_id={client}\
                 &redirect_uri=http%3A%2F%2F127.0.0.1%3A9999%2Fcb\
                 &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256&state=s"
            ),
            &me,
            None,
        )
        .await;
        let location = start.headers["location"].to_str().unwrap();
        let request = url::Url::parse("https://ruum.localhost")
            .unwrap()
            .join(location)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "request")
            .expect("the consent page")
            .1
            .into_owned();
        let body = json!({
            "request": request,
            "approve": true,
            "tenant_id": tid,
            "new_agent": { "name": "mcp", "scope": { "subtree": null, "max_role": "view" } },
        });
        let headers = [
            ("cookie", cookie.as_str()),
            ("ruum-csrf", csrf.as_str()),
            ("idempotency-key", "consent-key-0001"),
        ];
        let uri = "/v1/oauth/consent";
        let first = call(&app, Method::POST, uri, &headers, Some(body.clone())).await;
        assert_eq!(first.status, StatusCode::OK, "{}", first.body);
        assert_eq!(first.headers["cache-control"], "no-store");
        assert!(
            first.body["redirect_to"]
                .as_str()
                .unwrap()
                .contains("code=")
        );
        let retry = call(&app, Method::POST, uri, &headers, Some(body)).await;
        assert_eq!(retry.status, StatusCode::CONFLICT, "{}", retry.body);
        assert_eq!(retry.headers["idempotent-replayed"], "true");
        assert!(!retry.body.to_string().contains("code="));
    }

    #[tokio::test]
    async fn oauth_authorize_redirects_or_shows_400() {
        let (app, _, _) = app();
        let reg = call(
            &app,
            Method::POST,
            "/v1/oauth/register",
            &[],
            Some(json!({ "client_name": "Claude", "redirect_uris": ["http://127.0.0.1:9999/cb"] })),
        )
        .await;
        assert_eq!(reg.status, StatusCode::CREATED);
        let client = reg.body["client_id"].as_str().unwrap();
        let ok = call(
            &app,
            Method::GET,
            &format!(
                "/v1/oauth/authorize?response_type=code&client_id={client}\
                 &redirect_uri=http%3A%2F%2F127.0.0.1%3A9999%2Fcb\
                 &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256&state=s"
            ),
            &[],
            None,
        )
        .await;
        assert_eq!(ok.status, StatusCode::FOUND);
        let loc = ok.headers["location"].to_str().unwrap();
        assert!(
            loc.starts_with("/v1/auth/login?return_to=%2Foauth%2Fconsent%3Frequest%3D"),
            "{loc}"
        );
        let plain = call(
            &app,
            Method::GET,
            &format!(
                "/v1/oauth/authorize?response_type=code&client_id={client}\
                 &redirect_uri=http%3A%2F%2F127.0.0.1%3A9999%2Fcb&code_challenge_method=plain&state=s"
            ),
            &[],
            None,
        )
        .await;
        // A `state` that the sign-in cookie cannot hold: the client hears it (card MAIL-1,
        // AUTH-11). A long one that fits goes to a sign-in that works.
        for (len, fits) in [(1000, true), (4000, false)] {
            let res = call(
                &app,
                Method::GET,
                &format!(
                    "/v1/oauth/authorize?response_type=code&client_id={client}\
                     &redirect_uri=http%3A%2F%2F127.0.0.1%3A9999%2Fcb\
                     &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM\
                     &code_challenge_method=S256&state={}",
                    "s".repeat(len)
                ),
                &[],
                None,
            )
            .await;
            assert_eq!(res.status, StatusCode::FOUND, "{len}");
            let loc = res.headers["location"].to_str().unwrap().to_string();
            if fits {
                assert!(loc.starts_with("/v1/auth/login?"), "{loc}");
                let login = call(&app, Method::GET, &loc, &[], None).await;
                assert_eq!(login.status, StatusCode::FOUND, "{:?}", login.body);
                assert!(longest_cookie(&login) <= 4096);
            } else {
                assert!(loc.starts_with("http://127.0.0.1:9999/cb"), "{loc}");
                assert!(loc.contains("error=invalid_request"), "{loc}");
            }
        }
        assert_eq!(plain.status, StatusCode::FOUND);
        assert!(
            plain.headers["location"]
                .to_str()
                .unwrap()
                .contains("error=invalid_request")
        );
        let unknown = call(
            &app,
            Method::GET,
            "/v1/oauth/authorize?response_type=code&client_id=nope&redirect_uri=http%3A%2F%2Fevil.example%2F",
            &[],
            None,
        )
        .await;
        assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
        let bad = call(
            &app,
            Method::POST,
            "/v1/oauth/register",
            &[],
            Some(json!({ "client_name": "x", "redirect_uris": ["http://evil.example/cb"] })),
        )
        .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        assert_eq!(bad.body["error"], "invalid_redirect_uri");
    }

    /// The audit entries of `tenant`, oldest first.
    async fn audit_of(state: &AppState, tenant: ruum_core::TenantId) -> Vec<Value> {
        let ctx = ruum_core::Context {
            tenant,
            actor: ruum_core::Actor::user(ruum_core::UserId::new()),
            scope: None,
            idempotency_key: None,
        };
        let mut items = state
            .services
            .audit
            .list(&ctx, ruum_core::audit::AuditQuery::default())
            .await
            .unwrap()
            .items;
        items.reverse();
        items.into_iter().map(|e| json!(e)).collect()
    }

    /// Signs in and returns the cookie header, the CSRF value, the user ID and the home tenant.
    async fn signed_in(
        app: &axum::Router,
        oidc: &MemoryOidcClient,
        email: &str,
    ) -> (String, String, ruum_core::UserId, ruum_core::TenantId) {
        let (session, csrf) = sign_in(app, oidc, email).await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let me = call(app, Method::GET, "/v1/me", &[("cookie", &cookie)], None).await;
        let user: ruum_core::UserId = me.body["user"]["id"].as_str().unwrap().parse().unwrap();
        let home: ruum_core::TenantId = me.body["user"]["home_tenant_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        (cookie, csrf, user, home)
    }

    /// Decision 0003-4 (C-14): a sign-in writes `auth.login` in the home tenant only; the first
    /// use of the session in a team tenant (as a member) writes one `auth.login` there with
    /// `via: session_first_use`; later requests write none; a new session writes again; a guest
    /// gets no row in the host tenant; sign-out writes `auth.logout` in the home tenant.
    #[tokio::test]
    async fn sign_ins_are_audited_in_the_home_tenant_and_at_first_use() {
        use ruum_core::tenants::MemberRole;
        let (app, oidc, state) = app();
        let (owner_cookie, _, owner, owner_home) =
            signed_in(&app, &oidc, "owner@example.test").await;
        let team = state
            .services
            .tenants
            .create_team(&ruum_core::Actor::user(owner), "Team".into())
            .await
            .unwrap();
        let owner_ctx = ruum_core::Context {
            tenant: team.id,
            actor: ruum_core::Actor::user(owner),
            scope: None,
            idempotency_key: None,
        };
        let (member_cookie, member_csrf, member, member_home) =
            signed_in(&app, &oidc, "member@example.test").await;
        let (guest_cookie, _, guest, _) = signed_in(&app, &oidc, "guest@example.test").await;
        for (who, email, role) in [
            (member, "member@example.test", MemberRole::Member),
            (guest, "guest@example.test", MemberRole::Guest),
        ] {
            let (_, token) = state
                .services
                .tenants
                .invite(&owner_ctx, email.into(), role, None)
                .await
                .unwrap();
            state
                .services
                .tenants
                .accept_invitation(&ruum_core::Actor::user(who), &token)
                .await
                .unwrap();
        }

        // The sign-in wrote only in the home tenant, with the session row ID.
        let home = audit_of(&state, member_home).await;
        assert_eq!(home.len(), 1, "{home:?}");
        assert_eq!(home[0]["action"], "auth.login");
        assert_eq!(home[0]["actor"]["id"], json!(member));
        assert!(home[0]["data"]["session_id"].is_string());
        assert_eq!(audit_of(&state, owner_home).await.len(), 1);
        let logins = |v: &[Value]| v.iter().filter(|e| e["action"] == "auth.login").count();
        assert_eq!(logins(&audit_of(&state, team.id).await), 0);

        // The first use of the member's session in the team writes one row; the next none.
        let team_id = team.id.to_string();
        for _ in 0..2 {
            let r = call(
                &app,
                Method::GET,
                "/v1/me/app-passwords",
                &[("cookie", &member_cookie), ("ruum-tenant", &team_id)],
                None,
            )
            .await;
            assert_eq!(r.status, StatusCode::OK);
        }
        let r = call(
            &app,
            Method::GET,
            &format!("/v1/tenants/{team_id}"),
            &[("cookie", &member_cookie), ("user-agent", "Firefox")],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        let rows = audit_of(&state, team.id).await;
        let first: Vec<&Value> = rows
            .iter()
            .filter(|e| e["action"] == "auth.login")
            .collect();
        assert_eq!(first.len(), 1, "{rows:?}");
        assert_eq!(first[0]["actor"]["id"], json!(member));
        assert_eq!(first[0]["data"]["via"], "session_first_use");
        assert_eq!(
            first[0]["data"]["session_id"],
            home[0]["data"]["session_id"]
        );

        // A guest's requests in the host tenant write nothing.
        for _ in 0..2 {
            let r = call(
                &app,
                Method::GET,
                "/v1/me/app-passwords",
                &[("cookie", &guest_cookie), ("ruum-tenant", &team_id)],
                None,
            )
            .await;
            assert_eq!(r.status, StatusCode::OK);
        }
        assert_eq!(logins(&audit_of(&state, team.id).await), 1);
        // The owner's own team: also a first use there (the home tenant is the personal one).
        let r = call(
            &app,
            Method::GET,
            "/v1/me/app-passwords",
            &[("cookie", &owner_cookie), ("ruum-tenant", &team_id)],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(logins(&audit_of(&state, team.id).await), 2);

        // Sign-out writes auth.logout in the home tenant; a new session counts again.
        let out = call(
            &app,
            Method::POST,
            "/v1/auth/logout",
            &[("cookie", &member_cookie), ("ruum-csrf", &member_csrf)],
            None,
        )
        .await;
        assert_eq!(out.status, StatusCode::OK);
        let home = audit_of(&state, member_home).await;
        assert_eq!(home.last().unwrap()["action"], "auth.logout");
        let (again, _, _, _) = signed_in(&app, &oidc, "member@example.test").await;
        let r = call(
            &app,
            Method::GET,
            "/v1/me/app-passwords",
            &[("cookie", &again), ("ruum-tenant", &team_id)],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(logins(&audit_of(&state, team.id).await), 3);
    }

    /// An audit log whose writes of one action fail.
    struct FailingAudit {
        inner: Arc<dyn ruum_core::audit::AuditLog>,
        action: &'static str,
    }

    #[async_trait::async_trait]
    impl ruum_core::audit::AuditLog for FailingAudit {
        async fn record(
            &self,
            ctx: &ruum_core::Context,
            entry: ruum_core::audit::NewAuditEntry,
        ) -> ruum_core::error::Result<()> {
            if entry.action == self.action {
                return Err(ruum_core::Error::Internal("the audit log is down".into()));
            }
            self.inner.record(ctx, entry).await
        }
        async fn record_first_use(
            &self,
            ctx: &ruum_core::Context,
            session: uuid::Uuid,
            entry: ruum_core::audit::NewAuditEntry,
        ) -> ruum_core::error::Result<bool> {
            if entry.action == self.action {
                return Err(ruum_core::Error::Internal("the audit log is down".into()));
            }
            self.inner.record_first_use(ctx, session, entry).await
        }
        async fn list(
            &self,
            ctx: &ruum_core::Context,
            query: ruum_core::audit::AuditQuery,
        ) -> ruum_core::error::Result<ruum_core::Page<ruum_core::audit::AuditEntry>> {
            self.inner.list(ctx, query).await
        }
    }

    /// A failed `auth.login` write fails the sign-in: `500`, no session cookie, and the new
    /// session is ended (design 15, decision 0003-4).
    #[tokio::test]
    async fn a_failed_sign_in_audit_fails_the_sign_in() {
        let (_, oidc, mut state) = app();
        state.services.audit = Arc::new(FailingAudit {
            inner: state.services.audit.clone(),
            action: "auth.login",
        });
        let app = router(state.clone());
        let start = call(&app, Method::GET, "/v1/auth/login", &[], None).await;
        let location = start.headers["location"].to_str().unwrap().to_string();
        let st = url::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let login_cookie = login_cookie(&start);
        oidc.add_login(
            "code-9",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "down@example.test".into(),
                email: Some("down@example.test".into()),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        let cb = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=code-9&state={st}"),
            &[("cookie", &login_cookie)],
            None,
        )
        .await;
        assert_eq!(cb.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(cookie_value(&cb, "ruum_session"), "");
        let user = state
            .services
            .identity
            .find_verified_email("down@example.test")
            .await
            .unwrap()
            .unwrap();
        assert!(
            state
                .services
                .identity
                .sessions_of(user.id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A first use whose audit write fails fails the request (design 15).
    #[tokio::test]
    async fn a_failed_first_use_audit_fails_the_request() {
        let (_, oidc, mut state) = app();
        let audit = state.services.audit.clone();
        let app = router(state.clone());
        let (_, _, owner, _) = signed_in(&app, &oidc, "boss@example.test").await;
        let team = state
            .services
            .tenants
            .create_team(&ruum_core::Actor::user(owner), "Team".into())
            .await
            .unwrap();
        let (cookie, _, _, _) = signed_in(&app, &oidc, "boss@example.test").await;
        state.services.audit = Arc::new(FailingAudit {
            inner: audit,
            action: "auth.login",
        });
        let app = router(state);
        let r = call(
            &app,
            Method::GET,
            "/v1/me/app-passwords",
            &[("cookie", &cookie), ("ruum-tenant", &team.id.to_string())],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// Backlog P-71: `GET /v1/tenants` returns the same `app_approval` and `app_slug` fields
    /// that `GET /v1/tenants/{tenant_id}` adds.
    #[tokio::test]
    async fn list_tenants_includes_app_approval_and_slug() {
        let (app, oidc, state) = app();
        let (cookie, _, _, home) = signed_in(&app, &oidc, "sluggy@example.test").await;

        let list = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(list.status, StatusCode::OK);
        let before = list.body["items"][0]["tenant"].clone();
        assert_eq!(
            before["app_approval"],
            json!({ "public_apps": false, "custom_domains": false })
        );
        assert_eq!(before["app_slug"], json!(null));

        // With a slug, `listTenants` still says what `getTenant` says. (The apps service of this
        // fixture has its own tenant store, so the slug goes to its settings directly.)
        let slug = ["sluggy-apps".to_string()];
        let apps = state.services.apps.store();
        apps.ensure_tenant_settings(home, &slug).await.unwrap();

        let one = call(
            &app,
            Method::GET,
            &format!("/v1/tenants/{home}"),
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(one.status, StatusCode::OK);
        let list = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(list.status, StatusCode::OK);
        let listed = list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["tenant"]["id"] == home.to_string())
            .unwrap()["tenant"]
            .clone();
        assert_eq!(listed["app_slug"], json!("sluggy-apps"));
        assert_eq!(listed["app_approval"], one.body["app_approval"]);
        assert_eq!(listed, one.body);
    }

    #[tokio::test]
    async fn app_login_refuses_trashed_apps() {
        use ruum_core::apps::store::{
            Archive, DeploymentSource, DeploymentState, Environment, NewDeployment,
        };
        use ruum_core::nodes::OnConflict;

        let state = AppState::in_memory();
        let app = router(state.clone());
        let identity = &state.services.identity;
        let login = VerifiedLogin {
            issuer: "https://issuer.example".into(),
            subject: "appowner".into(),
            email: Some("appowner@example.test".into()),
            email_verified: true,
            name: None,
            id_token: None,
        };
        let owner = identity.upsert_from_login(&login).await.unwrap().id;
        let (_, secret) = identity.create_session(owner, None).await.unwrap();
        let cookie = format!("ruum_session={secret}");
        let team = state
            .services
            .tenants
            .create_team(&ruum_core::Actor::user(owner), "LoginTeam".into())
            .await
            .unwrap();
        let store = state.services.apps.store();
        store
            .ensure_tenant_settings(team.id, &["loginteam".into()])
            .await
            .unwrap();
        let ctx = ruum_core::Context {
            tenant: team.id,
            actor: ruum_core::Actor::user(owner),
            scope: None,
            idempotency_key: None,
        };
        let created = state
            .services
            .apps
            .create(
                &ctx,
                ruum_core::apps::CreateApp {
                    reuse_retired_address: false,
                    parent_id: team.root_node_id,
                    name: "garden".into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
        let dep_id = uuid::Uuid::now_v7();
        store
            .insert_deployment(
                &ctx,
                NewDeployment {
                    image_digest: None,
                    id: dep_id,
                    app_node_id: created.node.id,
                    environment: Environment::Preview,
                    state: DeploymentState::Ready,
                    short_id: ruum_core::apps::slugs::short_id(),
                    label: None,
                    draft: None,
                    new_chunks: Vec::new(),
                    source: DeploymentSource {
                        kind: "folder".into(),
                        node_id: None,
                        version_id: None,
                        files: Some(Vec::new()),
                    },
                    archive: Archive {
                        content_hash: [7u8; 32],
                        size: 1,
                        chunks: Vec::new(),
                    },
                    manifest: Some(serde_json::json!({ "runtime": "static" })),
                    stages: serde_json::json!([]),
                    migrations: serde_json::json!([]),
                    published_from: None,
                    expires_at: None,
                },
            )
            .await
            .unwrap();

        let uri = |app_id: uuid::Uuid| {
            format!(
                "/v1/auth/login?app_tenant={}&app_id={app_id}&app_deployment={dep_id}\
                 &app_state=validstatevalue12345",
                team.id
            )
        };
        let login =
            async |id| call(&app, Method::GET, &uri(id), &[("cookie", &cookie)], None).await;
        let before = login(created.node.id.0).await;
        assert_eq!(before.status, StatusCode::OK);

        // In the trash it is refused as an app that does not exist.
        state
            .services
            .nodes
            .trash(&ctx, created.node.id, None)
            .await
            .unwrap();
        let after = login(created.node.id.0).await;
        let missing = login(uuid::Uuid::now_v7()).await;
        assert_eq!(after.status, StatusCode::BAD_REQUEST);
        assert_eq!((after.status, after.body), (missing.status, missing.body));
    }

    /// Only a clear "no session" begins a new sign-in. A session check that fails is an error.
    #[tokio::test]
    async fn app_login_tells_no_session_from_a_failed_check() {
        use ruum_core::identity::postgres::{PgArea, PgIdentityStore};

        let mut state = AppState::in_memory();
        let id = uuid::Uuid::now_v7();
        let uri = format!(
            "/v1/auth/login?app_tenant={id}&app_id={id}&app_deployment={id}\
             &app_state=validstatevalue12345"
        );
        let cookie = [("cookie", "ruum_session=unknown")];
        let app = router(state.clone());
        let unknown = call(&app, Method::GET, &uri, &cookie, None).await;
        assert_eq!(unknown.status, StatusCode::FOUND, "{}", unknown.body);

        // A store whose database does not answer.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/none")
            .unwrap();
        pool.close().await;
        let area = PgArea::new(pool, state.services.tokens.clone());
        state.services.identity = std::sync::Arc::new(PgIdentityStore::new(area));
        let app = router(state);
        let failed = call(&app, Method::GET, &uri, &cookie, None).await;
        assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!failed.headers.contains_key("location"));
    }

    /// Test app with audit log and mailer wired into the in-memory identity store, for card A-34.
    fn app_with_audit_and_mail() -> (
        axum::Router,
        Arc<MemoryOidcClient>,
        AppState,
        Arc<ruum_core::tenants::mail::MemoryMailer>,
    ) {
        let mut s = Services::in_memory();
        let oidc = Arc::new(MemoryOidcClient::default());
        let mailer = Arc::new(ruum_core::tenants::mail::MemoryMailer::default());
        let area = Arc::new(MemoryArea::new(MemoryDeps {
            tokens: s.tokens.clone(),
            audit: Some(s.audit.clone()),
            mailer: mailer.clone(),
            ..MemoryDeps::default()
        }));
        s.identity = Arc::new(MemoryIdentityStore::new(area.clone()));
        s.tenants = Arc::new(MemoryTenantStore::new(area.clone()));
        s.agents = Arc::new(MemoryAgentStore::new(area.clone()));
        s.oauth = Arc::new(MemoryOAuthServer::new(area));
        s.oidc = oidc.clone();
        let state = AppState::new(s, crate::ApiConfig::default());
        (router(state.clone()), oidc, state, mailer)
    }

    /// Helper: starts a link flow for a signed-in user and returns `(state, flow_cookie, res)`.
    async fn start_link(
        app: &axum::Router,
        cookie: &str,
        csrf: &str,
        body: Value,
    ) -> (String, String, Res) {
        let res = call(
            app,
            Method::POST,
            "/v1/me/identities/link",
            &[("cookie", cookie), ("ruum-csrf", csrf)],
            Some(body),
        )
        .await;
        assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
        assert_eq!(res.headers["cache-control"], "no-store");
        let auth_url = res.body["authorize_url"].as_str().unwrap();
        let st = url::Url::parse(auth_url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let fc = login_cookie(&res);
        (st, fc, res)
    }

    /// Card A-34: end-to-end link flow adds a second identity, writes audit + email notice,
    /// keeps the existing session, and handles re-linking the same identity cleanly.
    #[tokio::test]
    async fn identity_link_end_to_end_adds_identity_audits_mails_and_handles_relink() {
        let (app, oidc, state, mailer) = app_with_audit_and_mail();
        let (cookie, csrf, _user, home) = signed_in(&app, &oidc, "alice-link@example.test").await;

        let (st, fc, start_res) = start_link(
            &app,
            &cookie,
            &csrf,
            json!({ "idp": "google", "return_to": "/account", "ui_locales": "et" }),
        )
        .await;
        let auth_url = start_res.body["authorize_url"].as_str().unwrap();
        assert!(auth_url.contains("idp_hint=google"), "{auth_url}");
        assert!(auth_url.contains("ui_locales=et"), "{auth_url}");

        let extra_login = VerifiedLogin {
            issuer: MemoryOidcClient::ISSUER.into(),
            subject: "sub-alice-google".into(),
            email: Some("alice.google@example.test".into()),
            email_verified: true,
            name: Some("Alice".into()),
            id_token: None,
        };
        oidc.add_login("link-code-1", extra_login.clone());
        let cb_cookies = format!("{cookie}; {fc}");
        let cb = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=link-code-1&state={st}"),
            &[("cookie", &cb_cookies)],
            None,
        )
        .await;
        assert_eq!(cb.status, StatusCode::FOUND, "{:?}", cb.body);
        assert_eq!(cb.headers["location"], "/account?linked=added");
        assert_eq!(cookie_value(&cb, "ruum_session"), "");
        assert_eq!(cleared(&cb), vec![super::login_cookie_name(&st)]);

        let ids = call(
            &app,
            Method::GET,
            "/v1/me/identities",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(ids.status, StatusCode::OK);
        assert_eq!(ids.body["items"].as_array().unwrap().len(), 2);

        let audit_rows = audit_of(&state, home).await;
        let linked_audit: Vec<_> = audit_rows
            .iter()
            .filter(|e| e["action"] == "auth.identity_linked")
            .collect();
        assert_eq!(linked_audit.len(), 1);
        assert_eq!(linked_audit[0]["data"]["by"], "explicit_link");

        let sent = mailer.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, "alice-link@example.test");
        assert!(
            sent[0].body.contains("account settings"),
            "{}",
            sent[0].body
        );

        // Linking the same identity again is a no-op with `linked=already_linked`.
        let (st2, fc2, _) = start_link(&app, &cookie, &csrf, json!({})).await;
        oidc.add_login("link-code-2", extra_login);
        let cb2 = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=link-code-2&state={st2}"),
            &[("cookie", &format!("{cookie}; {fc2}"))],
            None,
        )
        .await;
        assert_eq!(cb2.status, StatusCode::FOUND);
        assert_eq!(cb2.headers["location"], "/account?linked=already_linked");
        assert_eq!(mailer.sent().len(), 1);
    }

    /// Card A-34: CSRF is required on POST/DELETE, and bearer tokens cannot change sign-in methods.
    #[tokio::test]
    async fn identity_link_and_remove_require_web_session_and_csrf() {
        let (app, oidc, state, _) = app_with_audit_and_mail();
        let (cookie, _csrf, user, _) = signed_in(&app, &oidc, "csrf-link@example.test").await;
        let id = state.services.identity.identities_of(user).await.unwrap()[0].id;

        // Missing Ruum-Csrf header is refused.
        let r = call(
            &app,
            Method::POST,
            "/v1/me/identities/link",
            &[("cookie", &cookie)],
            Some(json!({})),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{id}"),
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);

        // A user bearer token (not a web session) is refused.
        let token =
            ruum_core::identity::issue_user_token(state.services.tokens.as_ref(), user, 300)
                .unwrap();
        let bearer = format!("Bearer {token}");
        let r = call(
            &app,
            Method::POST,
            "/v1/me/identities/link",
            &[("authorization", &bearer)],
            Some(json!({})),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert_eq!(r.body["error"]["hint"], "web_session_required");
        let r = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{id}"),
            &[("authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert_eq!(r.body["error"]["hint"], "web_session_required");
    }

    /// Card A-34 security checks: attacker-started link (cross-session), callback replay, and
    /// session ended meanwhile.
    #[tokio::test]
    async fn identity_link_blocks_other_session_replay_and_ended_session() {
        let (app, oidc, state, _) = app_with_audit_and_mail();
        let (alice_cookie, alice_csrf, alice, _) =
            signed_in(&app, &oidc, "alice-sec@example.test").await;
        let (bob_cookie, _bob_csrf, bob, _) = signed_in(&app, &oidc, "bob-sec@example.test").await;
        let (alice_s2, _) = sign_in(&app, &oidc, "alice-sec@example.test").await;

        // 1. Link started by Alice cannot be completed in Bob's session or another session of Alice.
        let (st, fc, _) = start_link(&app, &alice_cookie, &alice_csrf, json!({})).await;
        oidc.add_login(
            "hijack-code",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "sub-hijack".into(),
                email: Some("hijack@example.test".into()),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        let bob_try = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=hijack-code&state={st}"),
            &[("cookie", &format!("{bob_cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(bob_try.status, StatusCode::FORBIDDEN);
        let other_sess_try = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=hijack-code&state={st}"),
            &[("cookie", &format!("ruum_session={alice_s2}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(other_sess_try.status, StatusCode::FORBIDDEN);
        assert_eq!(
            state
                .services
                .identity
                .identities_of(alice)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            state
                .services
                .identity
                .identities_of(bob)
                .await
                .unwrap()
                .len(),
            1
        );

        // 2. Alice finishes once, then replays the exact callback (even if OIDC accepts code again).
        let ok = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=hijack-code&state={st}"),
            &[("cookie", &format!("{alice_cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(ok.status, StatusCode::FOUND);
        oidc.add_login(
            "hijack-code",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "sub-replayed".into(),
                email: Some("replayed@example.test".into()),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        let replay = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=hijack-code&state={st}"),
            &[("cookie", &format!("{alice_cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(replay.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            state
                .services
                .identity
                .identities_of(alice)
                .await
                .unwrap()
                .len(),
            2
        );

        // 3. Session ended meanwhile: Alice starts a link, logs out, then callback arrives.
        let (st_end, fc_end, _) = start_link(&app, &alice_cookie, &alice_csrf, json!({})).await;
        let out = call(
            &app,
            Method::POST,
            "/v1/auth/logout",
            &[("cookie", &alice_cookie), ("ruum-csrf", &alice_csrf)],
            None,
        )
        .await;
        assert_eq!(out.status, StatusCode::OK);
        oidc.add_login(
            "ended-code",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "sub-after-logout".into(),
                email: Some("late@example.test".into()),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        let after_logout = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=ended-code&state={st_end}"),
            &[("cookie", &format!("{alice_cookie}; {fc_end}"))],
            None,
        )
        .await;
        assert_eq!(after_logout.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            state
                .services
                .identity
                .identities_of(alice)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    /// Card A-34: an identity of another account is never moved and never discloses whose it is;
    /// an unverified email stays unverified and never alters the user's email; cancelling a link
    /// in a browser renders the Estonian link-cancelled page.
    #[tokio::test]
    async fn identity_link_never_steals_keeps_unverified_and_renders_browser_errors() {
        let (app, oidc, state, _) = app_with_audit_and_mail();
        let (alice_cookie, alice_csrf, alice, _) =
            signed_in(&app, &oidc, "alice-own@example.test").await;
        let (_, _, bob, _) = signed_in(&app, &oidc, "bob-secret@example.test").await;
        let bob_ident = state.services.identity.identities_of(bob).await.unwrap()[0].clone();

        // 1. Linking Bob's identity -> 409 without leaking Bob's info.
        let google = json!({ "idp": "google" });
        let (st, fc, _) = start_link(&app, &alice_cookie, &alice_csrf, google).await;
        oidc.add_login(
            "bob-code",
            VerifiedLogin {
                issuer: bob_ident.issuer.clone(),
                subject: bob_ident.subject.clone(),
                email: bob_ident.email.clone(),
                email_verified: true,
                name: Some("Bob".into()),
                id_token: None,
            },
        );
        let res = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=bob-code&state={st}"),
            &[("cookie", &format!("{alice_cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(res.status, StatusCode::CONFLICT);
        assert_eq!(res.body["error"]["hint"], "identity_already_linked");
        let text = res.body.to_string();
        assert!(!text.contains("bob-secret@example.test"), "{text}");
        assert!(!text.contains(&bob.to_string()), "{text}");
        assert_eq!(
            state
                .services
                .identity
                .identities_of(bob)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            state
                .services
                .identity
                .identities_of(alice)
                .await
                .unwrap()
                .len(),
            1
        );

        // 2. Unverified email stays `email_verified: false` and never alters Alice's email.
        let (st2, fc2, _) = start_link(&app, &alice_cookie, &alice_csrf, json!({})).await;
        oidc.add_login(
            "unverified-code",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "sub-ms-unverified".into(),
                email: Some("bob-secret@example.test".into()),
                email_verified: false,
                name: None,
                id_token: None,
            },
        );
        let res2 = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=unverified-code&state={st2}"),
            &[("cookie", &format!("{alice_cookie}; {fc2}"))],
            None,
        )
        .await;
        assert_eq!(res2.status, StatusCode::FOUND);
        assert_eq!(res2.headers["location"], "/account?linked=added");
        let ids = state.services.identity.identities_of(alice).await.unwrap();
        assert_eq!(ids.len(), 2);
        let added = ids
            .iter()
            .find(|i| i.subject == "sub-ms-unverified")
            .unwrap();
        assert!(!added.email_verified);
        assert_eq!(
            state.services.identity.get_user(alice).await.unwrap().email,
            "alice-own@example.test"
        );

        // 3. Browser cancel in Estonian renders LinkCancelled with Back to account.
        let (st3, fc3, _) = start_link(
            &app,
            &alice_cookie,
            &alice_csrf,
            json!({ "return_to": "/account", "ui_locales": "et" }),
        )
        .await;
        let req = Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/auth/callback?error=access_denied&state={st3}"))
            .header("cookie", format!("{alice_cookie}; {fc3}"))
            .header("sec-fetch-mode", "navigate")
            .body(Body::empty())
            .unwrap();
        let cancel_res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(cancel_res.status(), StatusCode::UNAUTHORIZED);
        let html = String::from_utf8(
            cancel_res
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(
            html.contains("Sisselogimisviisi lisamine katkestati"),
            "{html}"
        );
        assert!(html.contains("href=\"/account\">Tagasi kontole"), "{html}");
    }

    fn verified(subject: &str, email: &str) -> VerifiedLogin {
        VerifiedLogin {
            issuer: MemoryOidcClient::ISSUER.into(),
            subject: subject.into(),
            email: Some(email.into()),
            email_verified: true,
            name: None,
            id_token: None,
        }
    }

    /// Card A-34: a link flow and a sign-in flow share the callback and the form of the cookie, but
    /// one never becomes the other. A server of the previous release opens only the purpose
    /// `login`, so it cannot sign somebody in with a link flow.
    #[tokio::test]
    async fn a_link_flow_and_a_sign_in_flow_never_change_places() {
        let (app, oidc, state) = app();
        let (cookie, csrf, user, _) = signed_in(&app, &oidc, "places@example.test").await;
        let (st, fc, _) = start_link(&app, &cookie, &csrf, json!({})).await;
        let (name, sealed) = fc.split_once('=').unwrap();
        assert!(state.services.tokens.open("login", sealed).is_err());
        let content = state
            .services
            .tokens
            .open(super::LINK_PURPOSE, sealed)
            .unwrap();
        // The same content under the seal of a sign-in, and a sign-in under the seal of a link.
        let mut without = content.clone();
        without.as_object_mut().unwrap().remove("link").unwrap();
        for (purpose, content) in [
            (super::SIGN_IN_PURPOSE, &content),
            (super::LINK_PURPOSE, &without),
        ] {
            oidc.add_login("swap", verified("sub-swap", "swap@example.test"));
            let sealed = state.services.tokens.seal(purpose, content, 600).unwrap();
            let res = call(
                &app,
                Method::GET,
                &format!("/v1/auth/callback?code=swap&state={st}"),
                &[("cookie", &format!("{cookie}; {name}={sealed}"))],
                None,
            )
            .await;
            assert_eq!(res.status, StatusCode::BAD_REQUEST, "{purpose}");
            assert_eq!(cookie_value(&res, "ruum_session"), "");
        }
        let identity = &state.services.identity;
        assert_eq!(identity.identities_of(user).await.unwrap().len(), 1);
        // The link itself still works: nobody spent it.
        let res = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=swap&state={st}"),
            &[("cookie", &format!("{cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(res.headers["location"], "/account?linked=added");
        // An address outside Ruum is no way back.
        for out in ["https://evil.test/", "//evil.test", "/\\evil.test"] {
            let res = call(
                &app,
                Method::POST,
                "/v1/me/identities/link",
                &[("cookie", &cookie), ("ruum-csrf", &csrf)],
                Some(json!({ "return_to": out })),
            )
            .await;
            assert_eq!(res.status, StatusCode::BAD_REQUEST, "{out}");
        }
    }

    /// Card A-34: a closed server links no identity that it would not sign in. The person could
    /// take it for a way in and remove the one that works.
    #[tokio::test]
    async fn a_closed_server_links_only_invited_addresses() {
        let (_, oidc, open) = app();
        let list =
            crate::signup::EmailAllowList::from_settings(Some("in@example.test"), None).unwrap();
        let state = AppState::new(
            open.services.clone(),
            crate::ApiConfig {
                signup: Some(Arc::new(list)),
                ..crate::ApiConfig::default()
            },
        );
        let app = router(state.clone());
        let (cookie, csrf, user, _) = signed_in(&app, &oidc, "in@example.test").await;
        for (email, status, count) in [
            ("out@example.test", StatusCode::UNAUTHORIZED, 1),
            ("in@example.test", StatusCode::FOUND, 2),
        ] {
            let (st, fc, _) = start_link(&app, &cookie, &csrf, json!({})).await;
            oidc.add_login("closed", verified("sub-closed", email));
            let res = call(
                &app,
                Method::GET,
                &format!("/v1/auth/callback?code=closed&state={st}"),
                &[("cookie", &format!("{cookie}; {fc}"))],
                None,
            )
            .await;
            assert_eq!(res.status, status, "{email}");
            let ids = state.services.identity.identities_of(user).await.unwrap();
            assert_eq!(ids.len(), count, "{email}");
        }
    }

    /// Card A-34: after a person removes a way to sign in, its other sessions are over, and a
    /// sign-in with it opens a new, empty account.
    #[tokio::test]
    async fn a_removed_way_signs_in_to_a_new_account() {
        let (app, oidc, state) = app();
        let email = "stolen@example.test";
        let (cookie, csrf, user, _) = signed_in(&app, &oidc, email).await;
        let (stolen, _, same, _) = signed_in(&app, &oidc, email).await;
        assert_eq!(same, user);
        // The second way has the same verified address.
        let (st, fc, _) = start_link(&app, &cookie, &csrf, json!({})).await;
        oidc.add_login("keep", verified("sub-keep", email));
        call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=keep&state={st}"),
            &[("cookie", &format!("{cookie}; {fc}"))],
            None,
        )
        .await;
        let ids = state.services.identity.identities_of(user).await.unwrap();
        let first = ids.iter().find(|i| i.subject == email).unwrap().id;
        let del = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{first}"),
            &[("cookie", &cookie), ("ruum-csrf", &csrf)],
            None,
        )
        .await;
        assert_eq!(del.status, StatusCode::NO_CONTENT, "{:?}", del.body);
        let me = async |cookie: &str| {
            call(&app, Method::GET, "/v1/me", &[("cookie", cookie)], None)
                .await
                .status
        };
        assert_eq!(me(&cookie).await, StatusCode::OK);
        assert_eq!(me(&stolen).await, StatusCode::UNAUTHORIZED);

        let (_, _, other, _) = signed_in(&app, &oidc, email).await;
        assert_ne!(other, user);
        let ids = state.services.identity.identities_of(user).await.unwrap();
        assert_eq!(ids.len(), 1);
    }

    /// Card A-34: DELETE /v1/me/identities/{identity_id} refuses removing the last identity,
    /// refuses another user's identity with 404, and audits + emails on removal.
    #[tokio::test]
    async fn remove_identity_http_enforces_last_identity_and_notifies() {
        let (app, oidc, state, mailer) = app_with_audit_and_mail();
        let (alice_cookie, alice_csrf, alice, home) =
            signed_in(&app, &oidc, "alice-del@example.test").await;
        let (_, _, bob, _) = signed_in(&app, &oidc, "bob-del@example.test").await;
        let first_id = state.services.identity.identities_of(alice).await.unwrap()[0].id;
        let bob_id = state.services.identity.identities_of(bob).await.unwrap()[0].id;

        // Refused when only 1 remains.
        let r = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{first_id}"),
            &[("cookie", &alice_cookie), ("ruum-csrf", &alice_csrf)],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::CONFLICT);
        assert_eq!(r.body["error"]["hint"], "last_identity");

        // Another user's identity -> 404.
        let r = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{bob_id}"),
            &[("cookie", &alice_cookie), ("ruum-csrf", &alice_csrf)],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);

        // Link a second identity, then remove the first.
        let (st, fc, _) = start_link(&app, &alice_cookie, &alice_csrf, json!({})).await;
        oidc.add_login(
            "del-second",
            VerifiedLogin {
                issuer: MemoryOidcClient::ISSUER.into(),
                subject: "sub-del-second".into(),
                email: Some("alice-second@example.test".into()),
                email_verified: true,
                name: None,
                id_token: None,
            },
        );
        let cb = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=del-second&state={st}"),
            &[("cookie", &format!("{alice_cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(cb.status, StatusCode::FOUND);

        let del = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{first_id}"),
            &[("cookie", &alice_cookie), ("ruum-csrf", &alice_csrf)],
            None,
        )
        .await;
        assert_eq!(del.status, StatusCode::NO_CONTENT);
        let remaining = state.services.identity.identities_of(alice).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].subject, "sub-del-second");

        // Cannot remove the remaining one.
        let last = call(
            &app,
            Method::DELETE,
            &format!("/v1/me/identities/{}", remaining[0].id),
            &[("cookie", &alice_cookie), ("ruum-csrf", &alice_csrf)],
            None,
        )
        .await;
        assert_eq!(last.status, StatusCode::CONFLICT);
        assert_eq!(last.body["error"]["hint"], "last_identity");

        let audit_rows = audit_of(&state, home).await;
        assert!(
            audit_rows
                .iter()
                .any(|e| e["action"] == "auth.identity_removed")
        );
        assert!(
            mailer
                .sent()
                .iter()
                .any(|m| m.subject == "A way to sign in was removed from your Ruum account")
        );
    }

    /// Card A-34: two identities with one address are a normal state. The list says with which one
    /// the asking session began, and says nothing about it to a caller without a web session.
    #[tokio::test]
    async fn the_list_names_the_identity_of_this_session() {
        let (app, oidc, state) = app();
        let email = "twins@example.test";
        let (cookie, csrf, user, _) = signed_in(&app, &oidc, email).await;
        let (st, fc, _) = start_link(&app, &cookie, &csrf, json!({})).await;
        oidc.add_login("twin", verified("sub-twin", email));
        let linked = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=twin&state={st}"),
            &[("cookie", &format!("{cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(linked.status, StatusCode::FOUND, "{:?}", linked.body);
        let list = async |header: (&str, &str)| {
            let res = call(&app, Method::GET, "/v1/me/identities", &[header], None).await;
            assert_eq!(res.status, StatusCode::OK);
            let items = res.body["items"].as_array().unwrap().clone();
            assert_eq!(items.len(), 2);
            assert!(items.iter().all(|i| i["email"] == email));
            items
        };
        for i in list(("cookie", &cookie)).await {
            assert_eq!(i["current_session"], i["subject"] == email, "{i}");
        }
        let token =
            ruum_core::identity::issue_user_token(state.services.tokens.as_ref(), user, 300)
                .unwrap();
        for i in list(("authorization", &format!("Bearer {token}"))).await {
            assert!(i.get("current_session").is_none(), "{i}");
        }
    }

    /// Card A-34: the browser does not send the flow cookies to the link route, so nothing there can
    /// clear old ones. They end soon after the flow.
    #[tokio::test]
    async fn a_link_flow_cookie_ends_soon_after_the_flow() {
        let (app, oidc, _) = app();
        let (cookie, csrf, _, _) = signed_in(&app, &oidc, "short@example.test").await;
        let (_, fc, res) = start_link(&app, &cookie, &csrf, json!({})).await;
        let set = res
            .headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|c| c.to_str().ok())
            .find(|c| c.starts_with(&fc))
            .unwrap();
        assert!(set.contains("Max-Age=900"), "{set}");
        assert!(set.contains("Path=/v1/auth"), "{set}");
        // And they stay small: only a short address to return to goes into one.
        let path = |n: usize| json!({ "return_to": format!("/{}", "a".repeat(n - 1)) });
        start_link(&app, &cookie, &csrf, path(512)).await;
        let long = call(
            &app,
            Method::POST,
            "/v1/me/identities/link",
            &[("cookie", &cookie), ("ruum-csrf", &csrf)],
            Some(path(513)),
        )
        .await;
        assert_eq!(long.status, StatusCode::BAD_REQUEST);
        assert!(!long.headers.contains_key("set-cookie"));
    }

    /// An identity store in which the person removes `identity` with the session `by` after a sign-in
    /// found the account and before the sign-in writes its session.
    struct RemovesBeforeSession {
        inner: Arc<dyn IdentityStore>,
        by: uuid::Uuid,
        identity: uuid::Uuid,
    }

    #[async_trait::async_trait]
    impl IdentityStore for RemovesBeforeSession {
        async fn upsert_from_login(&self, login: &VerifiedLogin) -> CoreResult<User> {
            self.inner.upsert_from_login(login).await
        }
        async fn create_session_signed_in(
            &self,
            user: UserId,
            user_agent: Option<String>,
            issuer: &str,
            subject: &str,
        ) -> CoreResult<(Session, String)> {
            self.inner
                .remove_identity(user, self.by, self.identity, &ClientInfo::default())
                .await?;
            self.inner
                .create_session_signed_in(user, user_agent, issuer, subject)
                .await
        }
        async fn session_identity(
            &self,
            session: uuid::Uuid,
        ) -> CoreResult<Option<(Identity, time::OffsetDateTime)>> {
            self.inner.session_identity(session).await
        }
        async fn get_user(&self, id: UserId) -> CoreResult<User> {
            self.inner.get_user(id).await
        }
        async fn find_verified_email(&self, email: &str) -> CoreResult<Option<User>> {
            self.inner.find_verified_email(email).await
        }
        async fn identities_of(&self, user: UserId) -> CoreResult<Vec<Identity>> {
            self.inner.identities_of(user).await
        }
        async fn preferences_of(&self, user: UserId) -> CoreResult<UserPreferences> {
            self.inner.preferences_of(user).await
        }
        async fn set_locale(
            &self,
            user: UserId,
            locale: Option<String>,
        ) -> CoreResult<UserPreferences> {
            self.inner.set_locale(user, locale).await
        }
        async fn create_session(
            &self,
            user: UserId,
            user_agent: Option<String>,
        ) -> CoreResult<(Session, String)> {
            self.inner.create_session(user, user_agent).await
        }
        async fn session_by_secret(&self, secret: &str) -> CoreResult<Session> {
            self.inner.session_by_secret(secret).await
        }
        async fn sessions_of(&self, user: UserId) -> CoreResult<Vec<Session>> {
            self.inner.sessions_of(user).await
        }
        async fn end_session(&self, user: UserId, id: uuid::Uuid) -> CoreResult<()> {
            self.inner.end_session(user, id).await
        }
        async fn list_app_passwords(&self, ctx: &Context) -> CoreResult<Vec<AppPassword>> {
            self.inner.list_app_passwords(ctx).await
        }
        async fn create_app_password(
            &self,
            ctx: &Context,
            name: String,
            expires_at: Option<time::OffsetDateTime>,
        ) -> CoreResult<(AppPassword, String)> {
            self.inner.create_app_password(ctx, name, expires_at).await
        }
        async fn revoke_app_password(
            &self,
            ctx: &Context,
            id: ruum_core::AppPasswordId,
        ) -> CoreResult<()> {
            self.inner.revoke_app_password(ctx, id).await
        }
        async fn authenticate_app_password_from(
            &self,
            email: &str,
            secret: &str,
            client: &ClientInfo,
        ) -> CoreResult<Authenticated> {
            self.inner
                .authenticate_app_password_from(email, secret, client)
                .await
        }
    }

    /// Card A-34: a removal that ends between the account lookup of a sign-in and its session finds
    /// no session to end. The sign-in ends its own one, and the browser gets no cookie.
    #[tokio::test]
    async fn a_sign_in_with_an_identity_removed_meanwhile_leaves_no_session() {
        let (app, oidc, state) = app();
        let email = "between@example.test";
        let (cookie, csrf, user, _) = signed_in(&app, &oidc, email).await;
        let (st, fc, _) = start_link(&app, &cookie, &csrf, json!({})).await;
        oidc.add_login("stays", verified("sub-stays", email));
        let linked = call(
            &app,
            Method::GET,
            &format!("/v1/auth/callback?code=stays&state={st}"),
            &[("cookie", &format!("{cookie}; {fc}"))],
            None,
        )
        .await;
        assert_eq!(linked.status, StatusCode::FOUND, "{:?}", linked.body);
        let store = state.services.identity.clone();
        let ids = store.identities_of(user).await.unwrap();
        let by = store.sessions_of(user).await.unwrap()[0].id;

        let mut services = state.services.clone();
        services.identity = Arc::new(RemovesBeforeSession {
            inner: store.clone(),
            by,
            identity: ids.iter().find(|i| i.subject == email).unwrap().id,
        });
        let racing = router(AppState::new(services, crate::ApiConfig::default()));
        let start = call(&racing, Method::GET, "/v1/auth/login", &[], None).await;
        let location = url::Url::parse(start.headers["location"].to_str().unwrap()).unwrap();
        let (_, st) = location.query_pairs().find(|(k, _)| k == "state").unwrap();
        oidc.add_login("raced", verified(email, email));
        let res = call(
            &racing,
            Method::GET,
            &format!("/v1/auth/callback?code=raced&state={st}"),
            &[("cookie", &login_cookie(&start))],
            None,
        )
        .await;
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "{:?}", res.body);
        assert_eq!(cookie_value(&res, "ruum_session"), "");
        // The removal did happen, and only the session that asked for it lives.
        let left = store.identities_of(user).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].subject, "sub-stays");
        let live: Vec<_> = store.sessions_of(user).await.unwrap();
        assert_eq!(live.iter().map(|s| s.id).collect::<Vec<_>>(), [by]);
    }
}
