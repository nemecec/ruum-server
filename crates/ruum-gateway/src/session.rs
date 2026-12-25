//! Sign-in on the app origin, the app session and visits (`gateway.openapi.yaml`, "Sign-in on an
//! app origin" and "Visits"; `ruum_core::identity::app_sign_in` has the platform side).
//!
//! - `GET /.ruum/v1/auth/start?return_to=<path>`: `return_to` must be a path on this origin
//!   ([`valid_return_to`]; `//host`, a scheme, a backslash or a control byte is `400`). The gateway
//!   seals a state (the host, `return_to`, the hash of a nonce, the tenant, the app and the deployment the
//!   host resolves to; 20 minutes), puts the nonce in `__Host-ruum_auth`, and sends the browser to
//!   the platform's `loginStart` with the app audience. A `return_to` that makes the state too
//!   long ([`STATE_MAX`]) gets a page that says so and signs in without it (backlog S-52).
//! - `POST /.ruum/v1/auth/callback` with `code` and `state` in the body: the platform's page sends
//!   the browser here. App code runs on this origin, so the code is never in an address, which a
//!   window's opener or the page after it could read (card GATEWAY-3); `crate::paths` keeps service
//!   workers away from this path. The request comes from another site, so it has no
//!   `SameSite=Lax` cookie: the gateway puts code and state into `__Host-ruum_code` (60 seconds) and
//!   redirects the browser to the same path.
//! - `GET /.ruum/v1/auth/callback`: the state must open, name this host and the app
//!   (and the preview) the host resolves to now, and carry the hash of the nonce of the browser's
//!   `__Host-ruum_auth`; then the core redeems the code once. The answer sets `__Host-ruum_app`
//!   (a random session secret, never a token; 12 hours) and redirects to `return_to`. Anything
//!   else is `400`, sets no session and **spends the code**. A callback that does not carry the hash of
//!   this browser's nonce leaves the nonce alone: it can be of another tab, or of another site.
//!   `code` and `state` may still come in the query, from a platform of the release before; no
//!   platform of this release sends them so.
//! - `POST /.ruum/v1/auth/logout`: ends the session in the core (`204`).
//!
//! Every cookie of the gateway is `__Host-`, `Secure`, `HttpOnly`, `SameSite=Lax`, `Path=/`,
//! without `Domain` (backlog S-41).
//!
//! **No cookie for a visit** (card CONSENT-1, the person's decisions of 2026-12-22): a page, an
//! app with a server and the browser telemetry set none. The browser script makes a random code in
//! the memory of its page; it ends when the page closes or loads again. What the page sends
//! carries the code, and [`Visits`] maps the code to the traces and the raw copies of that page.
//! A page proves a trace with the sealed value that the gateway put into the answer
//! ([`trace_proof`]). The press of "Report a problem" sets no cookie either: the window gets a
//! sealed reference to the page (`crate::reports::page_ref`).

use crate::core_api::credential_key;
use crate::lookup_limits::Value;
use crate::pages::SignInStop;
use crate::proxy::gateway_cookie;
use crate::{Gateway, Site, pages};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ruum_core::identity::app_sign_in::wire::RedeemRequest;
use ruum_core::identity::app_sign_in::{APP_CODE_SECONDS, AppEnv, valid_state};
use ruum_core::identity::page_language::PageLanguage;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// Where a sign-in ends on the app origin.
pub const CALLBACK_PATH: &str = "/.ruum/v1/auth/callback";
/// The app session cookie (a session secret).
pub const APP_COOKIE: &str = "__Host-ruum_app";
/// The visit cookie of the releases before card CONSENT-1. Nothing sets or reads it; the gateway
/// removes it from a browser that still has it. Drop this one release later.
pub const OLD_VISIT_COOKIE: &str = "__Host-ruum_visit";
/// The cookie with the nonce of a sign-in in progress.
pub const AUTH_COOKIE: &str = "__Host-ruum_auth";
/// The cookie with the code and the state between the two requests to the callback.
pub const CODE_COOKIE: &str = "__Host-ruum_code";
/// How long a sign-in may take from start to callback: as long as the sign-in at the platform,
/// which runs inside it (backlog A-32).
pub const STATE_SECONDS: i64 = 1200;
/// The longest sealed state (backlog S-52). The platform takes up to `APP_STATE_MAX`, but for a visitor
/// without a session it also keeps the whole request, with this state in it, in its own flow cookie
/// (4000 bytes, in base64), so the state must stay well under that.
pub const STATE_MAX: usize = 1800;
const _: () = assert!(STATE_MAX <= ruum_core::identity::app_sign_in::APP_STATE_MAX);

/// A `Set-Cookie` value of the gateway: `__Host-` rules, `HttpOnly`, `SameSite=Lax`.
pub fn set_cookie(name: &str, value: &str, max_age: Option<i64>) -> String {
    let mut c = format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax");
    if let Some(m) = max_age {
        c.push_str(&format!("; Max-Age={m}"));
    }
    c
}

/// A random value for a cookie: 32 bytes as base64url (43 characters).
pub fn random_value() -> String {
    let mut b = [0u8; 32];
    rand::fill(&mut b[..]);
    URL_SAFE_NO_PAD.encode(b)
}

fn is_random_value(v: &str) -> bool {
    v.len() == 43
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The longest `return_to`.
const RETURN_TO_MAX: usize = 2048;

/// Whether `r` is a path on this origin for `return_to`: `/`, or `/` followed by anything but
/// `/` or `\`, with printable ASCII only and no `\` anywhere (a browser reads `/\host` as
/// `//host`).
pub fn valid_return_to(r: &str) -> bool {
    if !r.starts_with('/') || r.len() > RETURN_TO_MAX {
        return false;
    }
    if !r.bytes().all(|b| (0x21..=0x7e).contains(&b)) || r.contains('\\') {
        return false;
    }
    r == "/" || !r[1..].starts_with('/')
}

/// The query parameters of a request, decoded.
fn query(uri: &axum::http::Uri) -> HashMap<String, String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .collect()
}

fn redirect(location: &str) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::FOUND;
    if let Ok(v) = HeaderValue::from_str(location) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn add_cookie(r: &mut Response, c: &str) {
    if let Ok(v) = HeaderValue::from_str(c) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
}

/// `target` with each byte that [`valid_return_to`] refuses in percent form, which names the same
/// address. A browser sends most of them so already, but not a `\` in a query.
fn ascii_target(target: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(target.len());
    for b in target.bytes() {
        if (0x21..=0x7e).contains(&b) && b != b'\\' {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// The location of the gateway's sign-in start for a request target. A target that is too long to
/// keep is not sent on; [`start`] then says so, and the person does not end on the start page
/// without a word (backlog T-562).
pub fn sign_in_location(target: &str) -> String {
    let target = ascii_target(target);
    if target.len() > RETURN_TO_MAX {
        return format!("/.ruum/v1/auth/start?{TOO_LONG}=1");
    }
    let rt = if valid_return_to(&target) {
        target.as_str()
    } else {
        "/"
    };
    let q: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("return_to", rt)
        .finish();
    format!("/.ruum/v1/auth/start?{q}")
}

/// The parameter of [`start`] for an address that is too long to keep.
const TOO_LONG: &str = "too_long";

/// A path under `/.ruum/` (they all belong to the gateway).
pub async fn gateway_path(
    gw: &Gateway,
    site: &Site,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
) -> Response {
    match (method.as_str(), uri.path()) {
        ("GET", "/.ruum/v1/auth/start") => start(gw, site, uri, headers),
        // The `POST` has a body and is routed before this ([`take_code`]).
        ("GET", CALLBACK_PATH) => callback(gw, site, uri, headers).await,
        ("POST", "/.ruum/v1/auth/logout") => logout(gw, site, headers).await,
        // The report handoff (G-4) is routed before this (`reports::handoff`); every other path
        // here never reaches the app.
        _ => pages::not_found(site.look()),
    }
}

/// What the state holds of a nonce. The app's pages can read a state (it is in the address of the
/// platform's sign-in), so not the nonce itself: with it a code could be used in another browser.
fn nonce_hash(nonce: &str) -> String {
    URL_SAFE_NO_PAD.encode(credential_key(&format!("ruum-auth-nonce\0{nonce}")))
}

/// The language of a page for this browser.
fn language(headers: &HeaderMap) -> PageLanguage {
    PageLanguage::of_accept_language(
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
    )
}

fn start(gw: &Gateway, site: &Site, uri: &axum::http::Uri, headers: &HeaderMap) -> Response {
    let q = query(uri);
    if q.contains_key(TOO_LONG) {
        return pages::sign_in_again(site.look(), SignInStop::TooLong, language(headers));
    }
    let return_to = q.get("return_to").map(String::as_str).unwrap_or("/");
    if !valid_return_to(return_to) {
        return pages::bad_request(site.look());
    }
    let nonce = random_value();
    let state = json!({
        "host": site.name,
        "rt": return_to,
        "nh": nonce_hash(&nonce),
        "t": site.resolved.tenant_id,
        "a": site.resolved.app_id,
        "d": site.resolved.deployment_id,
    });
    let Ok(sealed) = gw.tokens.seal(&state, STATE_SECONDS) else {
        return pages::unavailable(site.look());
    };
    if sealed.len() > STATE_MAX {
        // The link of the page asks for `/`, whose state always fits.
        return pages::sign_in_again(site.look(), SignInStop::TooLong, language(headers));
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer
        .append_pair("app_tenant", &site.resolved.tenant_id.to_string())
        .append_pair("app_id", &site.resolved.app_id.to_string())
        .append_pair("app_deployment", &site.resolved.deployment_id.to_string())
        .append_pair("app_state", &sealed);
    if site.custom_domain {
        serializer.append_pair("app_host", &site.name);
    }
    let login = serializer.finish();
    let mut r = redirect(&format!(
        "{}/v1/auth/login?{login}",
        gw.config.platform_url.trim_end_matches('/')
    ));
    add_cookie(
        &mut r,
        &set_cookie(AUTH_COOKIE, &nonce, Some(STATE_SECONDS)),
    );
    crate::proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
    r
}

/// `return_to` of a callback whose state opens, is for this site and carries the hash of the nonce of
/// this browser.
fn checked_state(gw: &Gateway, site: &Site, state: &str, headers: &HeaderMap) -> Option<String> {
    let v = gw.tokens.open(state)?;
    let same_app = v["host"] == site.name.as_str()
        && v["t"] == json!(site.resolved.tenant_id)
        && v["a"] == json!(site.resolved.app_id)
        && (site.info.environment == AppEnv::Live || v["d"] == json!(site.resolved.deployment_id));
    let nonce_ok = match (v["nh"].as_str(), gateway_cookie(headers, AUTH_COOKIE)) {
        (Some(h), Some(c)) => {
            ruum_core::identity::secret::constant_time_eq(h.as_bytes(), nonce_hash(&c).as_bytes())
        }
        _ => false,
    };
    if !same_app || !nonce_ok {
        return None;
    }
    v["rt"]
        .as_str()
        .filter(|r| valid_return_to(r))
        .map(str::to_string)
}

/// Spends the code of a refused callback: the core marks a code as used on its first try, also
/// with a state that does not match.
async fn spend_code(gw: &Gateway, site: &Site, code: &str) {
    if !is_random_value(code) {
        return;
    }
    let spent = gw
        .core
        .redeem(&RedeemRequest {
            binding: site.binding,
            code: code.to_string(),
            state: random_value(),
        })
        .await;
    if let Err(e) = spent {
        tracing::warn!(target: "ruum::gateway", error = %e, "the code of a refused sign-in was not spent");
    }
}

/// The most bytes of the body of [`take_code`]: a code, a state and their names.
const MAX_CODE_BODY: usize = 4096;

/// `POST` to the callback: takes the code and the state out of the body (see the module docs).
pub(crate) async fn take_code(gw: &Gateway, site: &Site, body: Body) -> Response {
    let Ok(body) = axum::body::to_bytes(body, MAX_CODE_BODY).await else {
        return pages::bad_request(site.look());
    };
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let (Some(code), Some(state)) = (form.get("code"), form.get("state")) else {
        return pages::bad_request(site.look());
    };
    if !is_random_value(code) || !valid_state(state) {
        return pages::bad_request(site.look());
    }
    let mut r = redirect(CALLBACK_PATH);
    *r.status_mut() = StatusCode::SEE_OTHER;
    let value = format!("{code}.{state}");
    add_cookie(
        &mut r,
        &set_cookie(CODE_COOKIE, &value, Some(APP_CODE_SECONDS)),
    );
    crate::proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
    r
}

async fn callback(
    gw: &Gateway,
    site: &Site,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
) -> Response {
    let q = query(uri);
    // The nonce goes only with its own sign-in: one browser has one, so a callback of an older tab
    // must not end the sign-in that runs in a newer one. The code cookie goes when its code was
    // used, not for a code in the address.
    let code_of_cookie = !q.contains_key("code");
    let refuse = |own_nonce: bool| {
        let mut r = pages::sign_in_again(site.look(), SignInStop::Expired, language(headers));
        if own_nonce {
            add_cookie(&mut r, &set_cookie(AUTH_COOKIE, "", Some(0)));
        }
        if code_of_cookie {
            add_cookie(&mut r, &set_cookie(CODE_COOKIE, "", Some(0)));
        }
        r
    };
    let (code, state) = match (q.get("code"), gateway_cookie(headers, CODE_COOKIE)) {
        (Some(code), _) => (code.clone(), q.get("state").cloned().unwrap_or_default()),
        (None, Some(both)) => match both.split_once('.') {
            Some((code, state)) => (code.to_string(), state.to_string()),
            None => return refuse(false),
        },
        (None, None) => return refuse(false),
    };
    // Before the state is read: a code that is not looked up stays good for the visitor's next try.
    let lookup = match gw.lookup_limits.enter(Value::code(&code)).await {
        Ok(lookup) => lookup,
        Err(retry_after) => return pages::too_many_unknown(site.look(), retry_after),
    };
    let Some(return_to) = checked_state(gw, site, &state, headers) else {
        spend_code(gw, site, &code).await;
        lookup.answered(Some(false));
        return refuse(false);
    };
    let redeemed = gw
        .core
        .redeem(&RedeemRequest {
            binding: site.binding,
            code,
            state,
        })
        .await;
    let session = match redeemed {
        Ok(Some(s)) if is_random_value(&s.session) => s,
        Ok(_) => {
            lookup.answered(Some(false));
            return refuse(true);
        }
        Err(e) => {
            lookup.answered(None);
            tracing::warn!(target: "ruum::gateway", error = %e, "the sign-in callback failed");
            return pages::unavailable(site.look());
        }
    };
    // The first page after the sign-in is not refused by a limit that somebody else's requests
    // from the same address reached in between.
    lookup.answered(None);
    gw.lookup_limits
        .is_valid(&Value::session(&site.binding, &session.session));
    let mut r = redirect(&return_to);
    add_cookie(
        &mut r,
        &set_cookie(APP_COOKIE, &session.session, Some(session.max_age)),
    );
    add_cookie(&mut r, &set_cookie(AUTH_COOKIE, "", Some(0)));
    add_cookie(&mut r, &set_cookie(CODE_COOKIE, "", Some(0)));
    crate::proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
    r
}

async fn logout(gw: &Gateway, site: &Site, headers: &HeaderMap) -> Response {
    if let Some(secret) = gateway_cookie(headers, APP_COOKIE) {
        let value = Value::session(&site.binding, &secret);
        let lookup = match gw.lookup_limits.enter(value).await {
            Ok(lookup) => lookup,
            Err(retry_after) => return pages::too_many_unknown(site.look(), retry_after),
        };
        // Only a cookie that was not valid counts: many people behind one address may sign out. The
        // session ends whatever this answer is.
        let session = gw.core.session(&site.binding, &secret).await;
        if let Err(e) = gw.core.end_session(site.resolved.tenant_id, &secret).await {
            lookup.answered(None);
            tracing::warn!(target: "ruum::gateway", error = %e, "the logout failed");
            return pages::unavailable(site.look());
        }
        match session {
            Ok(Some(_)) => lookup.ended(),
            Ok(None) => lookup.answered(Some(false)),
            Err(e) => {
                lookup.answered(None);
                tracing::warn!(target: "ruum::gateway", error = %e, "the session check of a logout failed");
            }
        }
    }
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::NO_CONTENT;
    add_cookie(&mut r, &set_cookie(APP_COOKIE, "", Some(0)));
    crate::proxy::security_headers(r.headers_mut(), site.frame(), &gw.config.ui_origin);
    r
}

/// Whether `v` has the form of a page code: 32 random bytes as base64url.
pub fn is_page_code(v: &str) -> bool {
    is_random_value(v)
}

/// The `Set-Cookie` that removes [`OLD_VISIT_COOKIE`], for a browser that sent it.
pub fn remove_old_visit(headers: &HeaderMap) -> Option<HeaderValue> {
    gateway_cookie(headers, OLD_VISIT_COOKIE)?;
    HeaderValue::from_str(&set_cookie(OLD_VISIT_COOKIE, "", Some(0))).ok()
}

/// The visit of a page in an app session, or without one: the page's code alone, or with the
/// session in it. So the records of two people who sign in while one page stays open have two
/// identifiers, and neither reads as the other's.
pub fn page_visit(page: &str, session: Option<&str>) -> String {
    match session {
        None => page.to_owned(),
        Some(s) => {
            let h = blake3::hash(format!("ruum-visit-of-session\0{page}\0{s}").as_bytes());
            URL_SAFE_NO_PAD.encode(h.as_bytes())
        }
    }
}

/// The subject of an anonymous request in the user token: `anonymous:<id>` with a **new** ID for
/// each request. The gateway keeps nothing in the browser to know a visitor again. A new ID, and
/// not one fixed value: an app that keeps something per `sub` then never shows one visitor what
/// another one left.
pub fn anonymous_request() -> String {
    format!("anonymous:{}", &random_value()[..22])
}

/// The subject of an anonymous page in the telemetry (`anonymous:<id>`), with the ID of
/// [`visit_id`]: one identifier, not two (backlog T-182).
pub fn anonymous_subject(page: &str) -> String {
    format!("anonymous:{}", &visit_id(page)["v_".len()..])
}

/// The non-secret identifier of a page (`v_<22 chars>`), a hash of its code, used for telemetry
/// records and the report handoff, so the code itself never leaves the gateway (card G-2).
pub fn visit_id(visit: &str) -> String {
    let h = blake3::hash(format!("ruum-visit-id\0{visit}").as_bytes());
    format!("v_{}", URL_SAFE_NO_PAD.encode(&h.as_bytes()[..16]))
}

/// The visit as a UUID (card G-4): the core keeps a signed-in visitor's raw copies under it
/// and a report names it (`issue_reports.visit_id`). A one-way hash of the page's code in its own
/// domain, so it shows neither the code nor [`visit_id`].
pub fn visit_uuid(visit: &str) -> uuid::Uuid {
    let h = blake3::hash(format!("ruum-visit-raw-copy\0{visit}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&h.as_bytes()[..16]);
    uuid::Builder::from_random_bytes(b).into_uuid()
}

/// The name of the entry of `Server-Timing` with the [`trace_proof`] of an answer.
pub const TRACE_TIMING: &str = "ruum";
/// How long a page may show the proof of a trace: as long as the shared visit map keeps an entry
/// (`crate::visit_store::VISIT_TTL`). Provisional.
pub const TRACE_PROOF_SECONDS: i64 = 3600;

/// The tag of a trace: bound to the site, the app session (or none) and the end time.
fn trace_tag(
    key: &[u8; 32],
    site: VisitSite,
    session: Option<[u8; 32]>,
    trace: &str,
    end: &str,
) -> String {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(site.tenant.0.as_bytes());
    h.update(site.app.0.as_bytes());
    h.update(site.deployment.as_bytes());
    // The key hash of a session is never 32 zero bytes in practice, and the first byte says which.
    h.update(&[u8::from(session.is_some())]);
    h.update(&session.unwrap_or_default());
    h.update(trace.as_bytes());
    h.update(b".");
    h.update(end.as_bytes());
    URL_SAFE_NO_PAD.encode(&h.finalize().as_bytes()[..16])
}

/// The proof that the gateway started `trace` for the browser that gets the answer (card
/// CONSENT-1): `<trace>.<end>.<tag>`. The page reads it from `Server-Timing` and sends it back, so
/// the gateway needs no cookie to know which traces belong to a page. A page cannot make one, and
/// it holds only for the same app, deployment and app session. The first page that shows it keeps
/// it ([`Visits::record`]), and [`crate::proxy`] puts it only into an answer that a shared cache does
/// not keep and that another origin did not ask for. `now` in Unix seconds.
pub fn trace_proof(
    key: &[u8; 32],
    site: VisitSite,
    session: Option<&str>,
    trace: &str,
    now: i64,
) -> String {
    let end = format!("{:x}", now + TRACE_PROOF_SECONDS);
    let tag = trace_tag(key, site, session.map(credential_key), trace, &end);
    format!("{trace}.{end}.{tag}")
}

/// The trace of a [`trace_proof`] that holds for `site` and `session` at `now`, and the end time
/// of the proof (Unix seconds).
pub fn proven_trace(
    key: &[u8; 32],
    site: VisitSite,
    session: Option<&str>,
    proof: &str,
    now: i64,
) -> Option<(String, i64)> {
    let mut parts = proof.split('.');
    let (Some(trace), Some(end), Some(tag), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let until = i64::from_str_radix(end, 16).ok()?;
    if !ruum_core::telemetry::is_trace_id(trace) || until < now {
        return None;
    }
    let want = trace_tag(key, site, session.map(credential_key), trace, end);
    ruum_core::identity::secret::constant_time_eq(want.as_bytes(), tag.as_bytes())
        .then(|| (trace.to_owned(), until))
}

/// The most visits [`Visits`] keeps.
pub const VISITS_MAX: usize = 100_000;
/// The most trace IDs it keeps per visit.
pub const TRACES_PER_VISIT: usize = 64;

/// The site a trace was started on: a page code (a client may send the same value to
/// every app) proves nothing for another app or deployment (Kimi re-check 2 of G-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisitSite {
    pub tenant: ruum_core::TenantId,
    pub app: ruum_core::NodeId,
    pub deployment: uuid::Uuid,
}

impl VisitSite {
    /// The site of a resolved host.
    pub fn of(site: &Site) -> Self {
        VisitSite {
            tenant: site.resolved.tenant_id,
            app: site.resolved.app_id,
            deployment: site.resolved.deployment_id,
        }
    }

    /// Same tenant and app (any deployment).
    pub fn same_app(&self, other: &VisitSite) -> bool {
        self.tenant == other.tenant && self.app == other.app
    }
}

/// A trace that the gateway started for a visit (and an app session, if any).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisitTrace {
    pub trace_id: String,
    /// The hash of the app session secret, never the secret.
    pub session: Option<[u8; 32]>,
    /// Where the trace was started.
    pub site: VisitSite,
}

/// The most raw-copy locators it keeps per visit (card G-4).
pub const RECORDS_PER_VISIT: usize = 256;

/// A record of a visit that got a raw copy in the core (card G-4): the core's locator, where
/// and in which session it was recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisitRecord {
    pub record: ruum_core::telemetry::raw_copy::RecordId,
    /// The hash of the app session secret, never the secret.
    pub session: Option<[u8; 32]>,
    pub site: VisitSite,
}

/// The keys of a bounded map by tenant, each tenant's in the order they came. A tenant has at
/// most an eighth of all, and to make room a tenant's own oldest key goes first, so one busy
/// tenant never pushes out what another one still needs.
struct Shares<K> {
    max: usize,
    len: usize,
    keys: HashMap<ruum_core::TenantId, VecDeque<K>>,
}

impl<K> Shares<K> {
    fn new(max: usize) -> Self {
        Self {
            max,
            len: 0,
            keys: HashMap::new(),
        }
    }

    /// Notes `key`; the key that goes for it, if any.
    fn push(&mut self, tenant: ruum_core::TenantId, key: K) -> Option<K> {
        let mine = self.keys.get(&tenant).map_or(0, VecDeque::len);
        let from = if mine >= self.max / 8 || (self.len >= self.max && mine > 0) {
            Some(tenant)
        } else if self.len >= self.max {
            let largest = self.keys.iter().max_by_key(|(_, k)| k.len());
            largest.map(|(t, _)| *t)
        } else {
            None
        };
        let gone = from.and_then(|t| {
            let list = self.keys.get_mut(&t)?;
            let gone = list.pop_front();
            if list.is_empty() {
                self.keys.remove(&t);
            }
            gone
        });
        self.keys.entry(tenant).or_default().push_back(key);
        self.len += 1 - usize::from(gone.is_some());
        gone
    }
}

/// Whether a trace is its visit's for every replica: the claim in the shared visit map
/// (`crate::visit_store`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// Not asked, or the store did not answer. The next showing of the proof asks again.
    Open,
    /// Waits in the outbox.
    Waiting,
    /// This visit has the trace.
    Held,
    /// A page that another replica saw showed the trace first.
    Refused,
}

/// A trace of a tenant.
type TraceKey = (ruum_core::TenantId, String);

struct Owner {
    /// The visit that showed the proof first in this replica.
    visit: [u8; 32],
    claim: Claim,
}

struct VisitMap {
    order: Shares<[u8; 32]>,
    owners: HashMap<TraceKey, Owner>,
    owned: Shares<TraceKey>,
    traces: HashMap<[u8; 32], VecDeque<VisitTrace>>,
    records: HashMap<[u8; 32], VecDeque<VisitRecord>>,
}

impl Default for VisitMap {
    fn default() -> Self {
        Self {
            order: Shares::new(VISITS_MAX),
            owners: HashMap::new(),
            owned: Shares::new(VISITS_MAX),
            traces: HashMap::new(),
            records: HashMap::new(),
        }
    }
}

impl VisitMap {
    /// Whether the trace is this visit's: nobody showed it before, or this visit did.
    fn own(&mut self, tenant: ruum_core::TenantId, trace: &str, key: [u8; 32]) -> bool {
        let id = (tenant, trace.to_owned());
        if let Some(owner) = self.owners.get(&id) {
            return owner.visit == key && owner.claim != Claim::Refused;
        }
        if let Some(old) = self.owned.push(tenant, id.clone()) {
            self.owners.remove(&old);
        }
        let owner = Owner {
            visit: key,
            claim: Claim::Open,
        };
        self.owners.insert(id, owner);
        true
    }

    /// Makes room for `key` ([`Shares`]) and notes it.
    fn admit(&mut self, tenant: ruum_core::TenantId, key: [u8; 32]) {
        if self.traces.contains_key(&key) || self.records.contains_key(&key) {
            return;
        }
        if let Some(old) = self.order.push(tenant, key) {
            self.traces.remove(&old);
            self.records.remove(&old);
        }
    }
}

/// The most entries that wait in [`Visits`] for the shared visit map (card REPORT-5): more are
/// dropped (counted), so a stuck store never grows the gateway's memory.
pub const OUTBOX_MAX: usize = 8192;
/// The most waiting entries of one tenant (an eighth of [`OUTBOX_MAX`]), so one busy tenant
/// cannot fill the outbox for the others (Kimi review of REPORT-5).
pub const OUTBOX_PER_TENANT: usize = OUTBOX_MAX / 8;

/// One entry of a visit for the shared visit map (card REPORT-5, backlog T-325): the hash of the
/// page's code ([`credential_key`]), never the code, and a trace or a raw-copy locator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub visit: [u8; 32],
    pub entry: VisitEntry,
    /// The end time of a trace's proof (Unix seconds): the claim of the trace lives as long. 0 for
    /// a locator.
    pub until: i64,
}

/// A trace or a raw-copy locator of a visit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisitEntry {
    Trace(VisitTrace),
    Record(VisitRecord),
}

impl VisitEntry {
    /// The tenant the entry was recorded for.
    pub fn tenant(&self) -> ruum_core::TenantId {
        match self {
            VisitEntry::Trace(t) => t.site.tenant,
            VisitEntry::Record(r) => r.site.tenant,
        }
    }
}

/// The entries that wait for the shared visit map (only while it is on), bounded in all and per
/// tenant.
#[derive(Default)]
struct Outbox {
    on: bool,
    queue: VecDeque<Outgoing>,
    per_tenant: HashMap<ruum_core::TenantId, usize>,
    dropped: u64,
}

impl Outbox {
    /// Whether the entry waits now.
    fn push(&mut self, item: Outgoing) -> bool {
        if !self.on {
            return false;
        }
        let tenant = item.entry.tenant();
        let mine = self.per_tenant.get(&tenant).copied().unwrap_or(0);
        if self.queue.len() >= OUTBOX_MAX || mine >= OUTBOX_PER_TENANT {
            self.dropped += 1;
            return false;
        }
        self.per_tenant.insert(tenant, mine + 1);
        self.queue.push_back(item);
        true
    }

    fn take(&mut self, n: usize) -> Vec<Outgoing> {
        let n = n.min(self.queue.len());
        let out: Vec<Outgoing> = self.queue.drain(..n).collect();
        for o in &out {
            let tenant = o.entry.tenant();
            if let Some(c) = self.per_tenant.get_mut(&tenant) {
                *c -= 1;
                if *c == 0 {
                    self.per_tenant.remove(&tenant);
                }
            }
        }
        out
    }
}

/// The server-side map from a page to its traces (and sessions) and raw copies. A "visit" is one
/// page: its key is the page's code. Telemetry and reports attach records only through this map,
/// never through a trace ID that the page only names (review R1): a trace gets in with its
/// [`trace_proof`]. Bounded: the oldest visits and traces go first.
///
/// With the shared visit map on ([`Visits::share`], card REPORT-5), every new trace and locator
/// also waits in a bounded outbox until `crate::visit_store` writes it to the store that every
/// replica reads.
#[derive(Default)]
pub struct Visits {
    inner: Mutex<VisitMap>,
    outbox: Mutex<Outbox>,
}

impl Visits {
    /// Notes a trace that the gateway started for a visit. With `share` (the app's reports are
    /// on: [`crate::telemetry::reports_on`]) and the shared visit map on, the trace also waits
    /// in the outbox; without it the trace stays in this replica's own map only (review of
    /// REPORT-5: no shared row for data that no report reads). A trace that another visit showed
    /// first stays that visit's: a proof copied from a cache gives nothing. In this replica that
    /// holds at once; for all replicas the claim in the shared visit map decides, and a report
    /// uses no trace before it ([`Visits::claimed_traces`]).
    pub fn record(
        &self,
        visit: &str,
        session: Option<&str>,
        site: VisitSite,
        trace_id: String,
        share: bool,
    ) {
        let until = ruum_core::now().unix_timestamp() + TRACE_PROOF_SECONDS;
        self.record_until(visit, session, site, trace_id, until, share);
    }

    /// [`Visits::record`] for a trace whose proof ends at `until` (Unix seconds).
    pub fn record_until(
        &self,
        visit: &str,
        session: Option<&str>,
        site: VisitSite,
        trace_id: String,
        until: i64,
        share: bool,
    ) {
        let key = credential_key(visit);
        let trace = VisitTrace {
            trace_id,
            session: session.map(credential_key),
            site,
        };
        {
            let mut m = self.inner.lock().expect("visits lock");
            if !m.own(site.tenant, &trace.trace_id, key) {
                return;
            }
            m.admit(site.tenant, key);
            let list = m.traces.entry(key).or_default();
            // A page shows the proof of its document with each batch.
            if !list.contains(&trace) {
                if list.len() >= TRACES_PER_VISIT {
                    list.pop_front();
                }
                list.push_back(trace.clone());
            }
            let id = (site.tenant, trace.trace_id.clone());
            let Some(owner) = m.owners.get_mut(&id) else {
                return;
            };
            if !share || owner.claim != Claim::Open {
                return;
            }
            // Under both locks, so that an answer to the claim never comes before `Waiting`.
            let waits = self.outbox.lock().expect("outbox lock").push(Outgoing {
                visit: key,
                entry: VisitEntry::Trace(trace),
                until,
            });
            if waits {
                owner.claim = Claim::Waiting;
            }
        }
    }

    /// Notes what the shared visit map answered to the claim of `trace` for the visit with the
    /// hash `visit`. A refused trace leaves the visit.
    pub(crate) fn settle(&self, visit: &[u8; 32], trace: &VisitTrace, claim: Claim) {
        let mut m = self.inner.lock().expect("visits lock");
        let id = (trace.site.tenant, trace.trace_id.clone());
        let Some(owner) = m.owners.get_mut(&id).filter(|o| o.visit == *visit) else {
            return;
        };
        owner.claim = claim;
        if claim == Claim::Refused
            && let Some(list) = m.traces.get_mut(visit)
        {
            list.retain(|t| (t.site.tenant, &t.trace_id) != (id.0, &id.1));
        }
    }

    /// The traces of a visit that a report may use, oldest first: with the shared visit map on,
    /// only those whose claim holds for every replica.
    pub fn claimed_traces(&self, visit: &str) -> Vec<VisitTrace> {
        let mut traces = self.traces(visit);
        if self.outbox.lock().expect("outbox lock").on {
            let m = self.inner.lock().expect("visits lock");
            traces.retain(|t| {
                let owner = m.owners.get(&(t.site.tenant, t.trace_id.clone()));
                owner.is_some_and(|o| o.claim == Claim::Held)
            });
        }
        traces
    }

    /// Turns the outbox of the shared visit map on (card REPORT-5).
    pub fn share(&self) {
        self.outbox.lock().expect("outbox lock").on = true;
    }

    /// Takes at most `n` waiting entries, oldest first.
    pub fn take_outgoing(&self, n: usize) -> Vec<Outgoing> {
        self.outbox.lock().expect("outbox lock").take(n)
    }

    /// How many entries the outbox dropped because it was full.
    pub fn outgoing_dropped(&self) -> u64 {
        self.outbox.lock().expect("outbox lock").dropped
    }

    /// The traces of a visit, oldest first.
    pub fn traces(&self, visit: &str) -> Vec<VisitTrace> {
        let m = self.inner.lock().expect("visits lock");
        m.traces
            .get(&credential_key(visit))
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Notes the records of a visit that got a raw copy (card G-4), with the session and the
    /// site they were recorded in. Bounded: the oldest records go first. `share` as for
    /// [`Visits::record`].
    pub fn record_raw(
        &self,
        visit: &str,
        session: Option<&str>,
        site: VisitSite,
        records: Vec<ruum_core::telemetry::raw_copy::RecordId>,
        share: bool,
    ) {
        if records.is_empty() {
            return;
        }
        let key = credential_key(visit);
        let session = session.map(credential_key);
        let added: Vec<VisitRecord> = records
            .into_iter()
            .map(|record| VisitRecord {
                record,
                session,
                site,
            })
            .collect();
        {
            let mut m = self.inner.lock().expect("visits lock");
            m.admit(site.tenant, key);
            let list = m.records.entry(key).or_default();
            for r in &added {
                if list.len() >= RECORDS_PER_VISIT {
                    list.pop_front();
                }
                list.push_back(r.clone());
            }
        }
        if !share {
            return;
        }
        let mut o = self.outbox.lock().expect("outbox lock");
        for r in added {
            o.push(Outgoing {
                visit: key,
                entry: VisitEntry::Record(r),
                until: 0,
            });
        }
    }

    /// The raw-copy records of a visit, oldest first.
    pub fn records(&self, visit: &str) -> Vec<VisitRecord> {
        let m = self.inner.lock().expect("visits lock");
        m.records
            .get(&credential_key(visit))
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// How many visits the map holds.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("visits lock").order.len
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_stays_on_the_origin() {
        for ok in ["/", "/a", "/a/b?c=d&e=%2F", "/.ruum/x", "/a//b"] {
            assert!(valid_return_to(ok), "{ok}");
        }
        for bad in [
            "",
            "a",
            "//evil",
            "//evil/x",
            "/\\evil",
            "/a\\b",
            "https://evil/",
            "javascript:alert(1)",
            "/a b",
            "/a\r\nSet-Cookie: x=1",
            "/\u{7f}",
            "/é",
        ] {
            assert!(!valid_return_to(bad), "{bad:?}");
        }
        assert!(!valid_return_to(&format!("/{}", "a".repeat(2048))));
    }

    #[test]
    fn the_sign_in_location_carries_a_safe_return_to() {
        assert_eq!(
            sign_in_location("/private?q=1"),
            "/.ruum/v1/auth/start?return_to=%2Fprivate%3Fq%3D1"
        );
        assert_eq!(
            sign_in_location("//evil"),
            "/.ruum/v1/auth/start?return_to=%2F"
        );
        // Backlog T-562: the same address in ASCII, not the start page.
        for (target, sent) in [
            ("/\u{fc}ks?q=a\\b", "%2F%25C3%25BCks%3Fq%3Da%255Cb"),
            ("/\\evil.example", "%2F%255Cevil.example"),
        ] {
            assert_eq!(
                sign_in_location(target),
                format!("/.ruum/v1/auth/start?return_to={sent}")
            );
        }
        // Too long to keep, also when only the percent form is too long: said, not dropped.
        for long in ["a".repeat(2048), "\u{fc}".repeat(400)] {
            assert_eq!(
                sign_in_location(&format!("/{long}")),
                "/.ruum/v1/auth/start?too_long=1"
            );
        }
    }

    #[test]
    fn gateway_cookies_follow_host_rules() {
        let c = set_cookie(APP_COOKIE, "v", Some(43200));
        assert_eq!(
            c,
            "__Host-ruum_app=v; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=43200"
        );
        assert!(!c.to_ascii_lowercase().contains("domain"));
        for n in [APP_COOKIE, OLD_VISIT_COOKIE, AUTH_COOKIE, CODE_COOKIE] {
            assert!(n.starts_with("__Host-ruum"));
            assert!(crate::proxy::gateway_cookie_name(n.as_bytes()));
        }
    }

    #[test]
    fn the_old_cookie_goes_and_the_ids_of_a_page_hide_its_code() {
        let mut h = HeaderMap::new();
        assert!(remove_old_visit(&h).is_none());
        let page = random_value();
        let cookies = format!("{OLD_VISIT_COOKIE}=x");
        h.insert(header::COOKIE, HeaderValue::from_str(&cookies).unwrap());
        let gone = remove_old_visit(&h).expect("the old cookie goes");
        assert!(gone.to_str().unwrap().ends_with("Max-Age=0"));
        let (id, s) = (visit_id(&page), anonymous_subject(&page));
        assert!(!id.contains(&page) && !s.contains(&page));
        // One identifier for an anonymous page (T-182).
        assert_eq!(id.strip_prefix("v_"), s.strip_prefix("anonymous:"));
    }

    #[test]
    fn an_anonymous_request_has_an_id_of_its_own() {
        let (a, b) = (anonymous_request(), anonymous_request());
        assert_eq!(a.len(), "anonymous:".len() + 22);
        assert_ne!(a, b);
    }

    #[test]
    fn a_trace_proof_holds_for_its_site_session_and_time_only() {
        let (key, now) = ([7; 32], 1_800_000_000);
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        let trace = format!("{:032x}", 9);
        let proof = trace_proof(&key, site, Some("s1"), &trace, now);
        let check = |key, site, session, proof: &str, now| {
            proven_trace(&key, site, session, proof, now).is_some()
        };
        assert!(check(key, site, Some("s1"), &proof, now));
        assert!(check(
            key,
            site,
            Some("s1"),
            &proof,
            now + TRACE_PROOF_SECONDS
        ));
        assert!(!check(
            key,
            site,
            Some("s1"),
            &proof,
            now + TRACE_PROOF_SECONDS + 1
        ));
        assert!(!check([8; 32], site, Some("s1"), &proof, now));
        assert!(!check(key, site, Some("s2"), &proof, now));
        assert!(!check(key, site, None, &proof, now));
        for other in [
            VisitSite {
                tenant: ruum_core::TenantId::new(),
                ..site
            },
            VisitSite {
                app: ruum_core::NodeId::new(),
                ..site
            },
            VisitSite {
                deployment: uuid::Uuid::now_v7(),
                ..site
            },
        ] {
            assert!(!check(key, other, Some("s1"), &proof, now));
        }
        let parts: Vec<&str> = proof.split('.').collect();
        for bad in [
            trace.clone(),
            format!("{:032x}.{}.{}", 8, parts[1], parts[2]),
            format!("{}.ffffffff.{}", parts[0], parts[2]),
            format!("{proof}.x"),
            String::new(),
        ] {
            assert!(!check(key, site, Some("s1"), &bad, now), "{bad}");
        }
        let anonymous = trace_proof(&key, site, None, &trace, now);
        assert!(check(key, site, None, &anonymous, now));
        assert!(!check(key, site, Some("s1"), &anonymous, now));
    }

    #[test]
    fn one_page_in_two_sessions_is_two_visits() {
        let page = random_value();
        let all = [None, Some("a"), Some("b")].map(|s| page_visit(&page, s));
        assert_eq!(all[0], page);
        assert!(all[0] != all[1] && all[1] != all[2] && is_page_code(&all[1]));
        assert_eq!(page_visit(&page, Some("a")), all[1]);
    }

    #[test]
    fn a_busy_tenant_pushes_out_only_its_own() {
        let mut shares = Shares::new(16);
        let (busy, quiet, late) = (
            ruum_core::TenantId::new(),
            ruum_core::TenantId::new(),
            ruum_core::TenantId::new(),
        );
        assert_eq!(shares.push(quiet, 100), None);
        // Two of 16 are a tenant's share.
        let gone: Vec<_> = (0..5).filter_map(|i| shares.push(busy, i)).collect();
        assert_eq!(gone, vec![0, 1, 2]);
        // Full: a tenant with a key lets its own go, a new one the oldest of the largest.
        for i in 0..13 {
            assert_eq!(shares.push(ruum_core::TenantId::new(), 200 + i), None);
        }
        assert_eq!(shares.len, 16);
        assert_eq!(shares.push(quiet, 101), Some(100));
        assert_eq!(shares.push(late, 300), Some(3));
        assert_eq!(shares.len, 16);
    }

    #[test]
    fn the_first_page_that_shows_a_trace_keeps_it() {
        let m = Visits::default();
        let (first, second) = (random_value(), random_value());
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        let trace = format!("{:032x}", 7);
        m.record(&first, None, site, trace.clone(), true);
        m.record(&second, None, site, trace.clone(), true);
        assert_eq!(m.traces(&first).len(), 1);
        assert!(m.traces(&second).is_empty());
    }

    #[test]
    fn a_proof_shown_again_is_one_trace() {
        let m = Visits::default();
        m.share();
        let v = random_value();
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        for _ in 0..3 {
            m.record(&v, None, site, format!("{:032x}", 1), true);
        }
        assert_eq!(m.traces(&v).len(), 1);
        assert_eq!(m.take_outgoing(10).len(), 1);
    }

    /// Kimi's independent review of CONSENT-1, finding 1: with the shared map on a report uses a
    /// trace only after its claim, a claim that got no answer is asked again, and a refused trace
    /// never comes back.
    #[test]
    fn a_report_uses_a_trace_only_after_its_claim() {
        let m = Visits::default();
        let (v, trace) = (random_value(), format!("{:032x}", 1));
        let key = credential_key(&v);
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        let show = || m.record(&v, None, site, trace.clone(), true);
        let trace = VisitTrace {
            trace_id: trace.clone(),
            session: None,
            site,
        };
        show();
        assert_eq!(m.claimed_traces(&v).len(), 1, "one replica: nobody to ask");
        m.share();
        show();
        assert!(m.claimed_traces(&v).is_empty());
        assert_eq!(m.take_outgoing(10).len(), 1);
        show();
        assert!(m.take_outgoing(10).is_empty(), "it waits already");
        m.settle(&key, &trace, Claim::Open);
        show();
        assert_eq!(m.take_outgoing(10).len(), 1, "asked again");
        m.settle(&credential_key("other"), &trace, Claim::Held);
        assert!(m.claimed_traces(&v).is_empty(), "not this visit's answer");
        m.settle(&key, &trace, Claim::Held);
        assert_eq!(m.claimed_traces(&v).len(), 1);
        m.settle(&key, &trace, Claim::Refused);
        show();
        assert!(m.traces(&v).is_empty() && m.take_outgoing(10).is_empty());
    }

    #[test]
    fn the_visit_map_is_bounded() {
        let m = Visits::default();
        let v = random_value();
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        for i in 0..(TRACES_PER_VISIT + 5) {
            m.record(&v, Some("s"), site, format!("{i:032x}"), true);
        }
        let t = m.traces(&v);
        assert_eq!(t.len(), TRACES_PER_VISIT);
        assert_eq!(t[0].trace_id, format!("{:032x}", 5));
        assert_eq!(t[0].session, Some(credential_key("s")));
        assert_eq!(m.len(), 1);
        assert!(m.traces("other").is_empty());
    }

    /// Card REPORT-5: the outbox of the shared visit map fills only while it is on, holds the
    /// hash of the visit (never the cookie), and is bounded.
    #[test]
    fn the_outbox_of_the_shared_map_is_off_by_default_and_bounded() {
        let m = Visits::default();
        let v = random_value();
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        m.record(&v, None, site, format!("{:032x}", 1), true);
        assert!(m.take_outgoing(10).is_empty(), "off: nothing waits");
        m.share();
        m.record(&v, Some("s"), site, format!("{:032x}", 2), true);
        let out = m.take_outgoing(10);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].visit, credential_key(&v));
        match &out[0].entry {
            VisitEntry::Trace(t) => {
                assert_eq!(t.trace_id, format!("{:032x}", 2));
                assert_eq!(t.session, Some(credential_key("s")));
            }
            other => panic!("a trace, not {other:?}"),
        }
        // One tenant holds at most its share; another tenant still gets in.
        for i in 10..(OUTBOX_PER_TENANT + 13) {
            m.record(&v, None, site, format!("{i:032x}"), true);
        }
        assert_eq!(m.outgoing_dropped(), 3);
        let other = VisitSite {
            tenant: ruum_core::TenantId::new(),
            ..site
        };
        m.record(&v, None, other, format!("{:032x}", 1), true);
        assert_eq!(m.outgoing_dropped(), 3);
        assert_eq!(m.take_outgoing(usize::MAX).len(), OUTBOX_PER_TENANT + 1);
        // Taken entries free the share again; the whole outbox is bounded too.
        for t in 0..9 {
            let s = VisitSite {
                tenant: ruum_core::TenantId::new(),
                ..site
            };
            for i in 0..OUTBOX_PER_TENANT {
                m.record(
                    &v,
                    None,
                    s,
                    format!("{:032x}", t * OUTBOX_PER_TENANT + i),
                    true,
                );
            }
        }
        assert_eq!(m.outgoing_dropped(), 3 + OUTBOX_PER_TENANT as u64);
        assert_eq!(m.take_outgoing(usize::MAX).len(), OUTBOX_MAX);
    }

    /// Review of REPORT-5: without `share` (the app's reports are off) a trace or a locator
    /// stays in this replica's own map and never waits for the shared visit map.
    #[test]
    fn an_entry_without_share_stays_in_the_own_map() {
        let m = Visits::default();
        m.share();
        let v = random_value();
        let site = VisitSite {
            tenant: ruum_core::TenantId::new(),
            app: ruum_core::NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
        };
        let record = ruum_core::telemetry::raw_copy::RecordId {
            id: uuid::Uuid::now_v7(),
            time: time::OffsetDateTime::UNIX_EPOCH,
            trace_id: None,
            available_fields: vec!["field".into()],
        };
        m.record(&v, Some("s"), site, format!("{:032x}", 1), false);
        m.record_raw(&v, Some("s"), site, vec![record], false);
        assert_eq!(m.traces(&v).len(), 1);
        assert_eq!(m.records(&v).len(), 1);
        assert!(m.take_outgoing(usize::MAX).is_empty());
        assert_eq!(m.outgoing_dropped(), 0);
    }
}
