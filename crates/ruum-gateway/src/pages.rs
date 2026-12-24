//! The gateway's own answers. They never name the tenant or the app (a stranger learns nothing
//! about what exists), never come from the app, and carry the security headers.

use crate::proxy::{Frame, security_headers};
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use ruum_core::identity::page_language::PageLanguage;

/// How a page looks: the `frame-ancestors` of the environment and the Ruum UI origin.
pub type Look<'a> = (Frame, &'a str);

/// A small HTML page with `status` and `message`.
pub fn page(status: StatusCode, message: &str, frame: Frame, ui_origin: &str) -> Response {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{code}</title><p>{message}</p>",
        code = status.as_u16()
    );
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    security_headers(h, frame, ui_origin);
    r
}

pub fn not_found(look: Look) -> Response {
    page(
        StatusCode::NOT_FOUND,
        "There is no app at this address.",
        look.0,
        look.1,
    )
}

pub fn bad_request(look: Look) -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "This request is not valid.",
        look.0,
        look.1,
    )
}

/// Why a sign-in on an app origin stops at a page (card SIGN-IN).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInStop {
    /// It ran out of time, was finished already (the back button) or began in another browser.
    Expired,
    /// The address to come back to is too long to keep (backlog S-52).
    TooLong,
}

/// The page of a sign-in that stops: what happened, and a link that starts the sign-in again and
/// ends at the start page of the app. `400`, no script, nothing of the request in it.
pub fn sign_in_again(look: Look, stop: SignInStop, language: PageLanguage) -> Response {
    let (title, message, link) = match (stop, language) {
        (SignInStop::Expired, PageLanguage::En) => (
            "Sign-in expired",
            "This sign-in has expired or was already used.",
            "Sign in again",
        ),
        (SignInStop::Expired, PageLanguage::Et) => (
            "Sisselogimine aegus",
            "See sisselogimine on aegunud või juba kasutatud.",
            "Logi uuesti sisse",
        ),
        (SignInStop::TooLong, PageLanguage::En) => (
            "This link is too long",
            "The link you opened is too long to keep during sign-in. Sign in first, then open the link again.",
            "Sign in",
        ),
        (SignInStop::TooLong, PageLanguage::Et) => (
            "See link on liiga pikk",
            "Avatud link on liiga pikk, et seda sisselogimise ajal meeles pidada. Logi kõigepealt sisse ja ava siis link uuesti.",
            "Logi sisse",
        ),
    };
    let body = format!(
        "<!doctype html><html lang=\"{lang}\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title><h1>{title}</h1><p>{message}</p>\
         <p><a href=\"/.ruum/v1/auth/start?return_to=%2F\">{link}</a></p></html>",
        lang = language.tag(),
    );
    let mut r = page(StatusCode::BAD_REQUEST, "", look.0, look.1);
    *r.body_mut() = Body::from(body);
    r
}

pub fn forbidden(look: Look) -> Response {
    page(
        StatusCode::FORBIDDEN,
        "You do not have access to this app. Ask the person who shared it for access.",
        look.0,
        look.1,
    )
}

pub fn unauthorized(look: Look) -> Response {
    page(
        StatusCode::UNAUTHORIZED,
        "Sign in to open this app.",
        look.0,
        look.1,
    )
}

/// Partner API key exceeded its per-minute rate limit (card B-3a): `429` with `Retry-After`.
pub fn rate_limited(look: Look, retry_after_secs: u64) -> Response {
    let mut r = page(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many requests. Try again in a moment.",
        look.0,
        look.1,
    );
    r.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(retry_after_secs.max(1)),
    );
    r
}

/// The visitor's network sent too many host names, cookies or keys that Ruum does not know (card
/// GATEWAY-LOAD, [`crate::lookup_limits`]), so this one is not looked up now: `429` with
/// `Retry-After`. Or its lookups got no turn, because too many are in progress. It may be a person
/// with a good sign-in, so the page says what happened and has a link to the same address.
pub fn too_many_unknown(look: Look, retry_after_secs: u64) -> Response {
    let secs = retry_after_secs.max(1);
    let then = format!("Wait {secs} seconds, then <a href=\"\">try again</a>.");
    too_many(look, secs, &then)
}

/// [`too_many_unknown`] for the press of "Report a problem": its window came from a form, so the
/// same address has nothing to show. The page of the app is still open in the other window.
pub fn too_many_unknown_press(look: Look, retry_after_secs: u64) -> Response {
    let secs = retry_after_secs.max(1);
    let then = format!(
        "Close this window, wait {secs} seconds, then press \"Report a problem\" in the app again."
    );
    too_many(look, secs, &then)
}

fn too_many(look: Look, secs: u64, then: &str) -> Response {
    let mut r = page(
        StatusCode::TOO_MANY_REQUESTS,
        &format!(
            "Your network sent too many requests at once, or too many that Ruum does not know. If \
             you are signed in, you stay signed in. {then}"
        ),
        look.0,
        look.1,
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(secs));
    r
}

pub fn unavailable(look: Look) -> Response {
    page(
        StatusCode::SERVICE_UNAVAILABLE,
        "This app is not available right now. Try again in a moment.",
        look.0,
        look.1,
    )
}

/// How long a visitor waits before trying a starting app again (`Retry-After`, seconds).
pub const RETRY_AFTER_SECS: u64 = 5;

/// The app is starting and did not answer within the hold limit, or too many requests of this
/// app wait already (card G-1b): `503` with `Retry-After`.
pub fn starting(look: Look) -> Response {
    let mut r = page(
        StatusCode::SERVICE_UNAVAILABLE,
        "This app is starting. Try again in a moment.",
        look.0,
        look.1,
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECS));
    r
}

/// Too many requests of the app, its workspace or the gateway are open (card GW-2): `503` with
/// `Retry-After`.
pub fn busy(look: Look) -> Response {
    let mut r = page(
        StatusCode::SERVICE_UNAVAILABLE,
        "This app is busy. Try again in a moment.",
        look.0,
        look.1,
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECS));
    r
}

/// The app is not running (no instance, or none can start), or the gateway refused the address
/// the core gave: `502`. A page of the gateway: no text of the app or the runtime.
pub fn not_running(look: Look) -> Response {
    page(
        StatusCode::BAD_GATEWAY,
        "This app is not running right now.",
        look.0,
        look.1,
    )
}

/// The app's process ended by itself: `502`, without any text of the app or the runtime.
pub fn crashed(look: Look) -> Response {
    page(
        StatusCode::BAD_GATEWAY,
        "This app stopped because of an error. The people who run it can see why.",
        look.0,
        look.1,
    )
}

/// How long a visitor waits before trying again when the app's space runs the most apps it may
/// at once (`Retry-After`, seconds; card LIM-1).
pub const OVER_LIMIT_RETRY_SECS: u64 = 60;

/// The app's space runs the most apps it may at the same time (card LIM-1): `503` with
/// `Retry-After`. Nothing of the app or of other apps of the space is named.
pub fn over_limit(look: Look) -> Response {
    let mut r = page(
        StatusCode::SERVICE_UNAVAILABLE,
        "This app cannot start right now: its space runs the most apps it can at the same time. Try again in a few minutes.",
        look.0,
        look.1,
    );
    r.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(OVER_LIMIT_RETRY_SECS),
    );
    r
}

/// The app did not answer in time: `504`.
pub fn timeout(look: Look) -> Response {
    page(
        StatusCode::GATEWAY_TIMEOUT,
        "The app did not answer in time.",
        look.0,
        look.1,
    )
}

/// The gateway's answer to a browser that asks for the script of a service worker that would control
/// the gateway's own paths (card GATEWAY-3, [`crate::paths::worker_sees_gateway`]): a worker that
/// handles no request and removes itself, also in place of an older one. The text is for the
/// app's author.
pub fn worker_removal(look: Look) -> Response {
    const SCRIPT: &str = "\
console.error('Ruum: a service worker cannot control a whole app. Put its script in a folder.')
self.addEventListener('install', () => self.skipWaiting())
self.addEventListener('activate', (e) => e.waitUntil(self.registration.unregister()))
";
    let mut r = Response::new(Body::from(SCRIPT));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    security_headers(h, look.0, look.1);
    r
}

/// The request body did not end in time: `408` (card GW-2).
pub fn body_late(look: Look) -> Response {
    page(
        StatusCode::REQUEST_TIMEOUT,
        "This request took too long.",
        look.0,
        look.1,
    )
}

/// The request body is over the gateway's limit: `413`.
pub fn too_large(look: Look) -> Response {
    page(
        StatusCode::PAYLOAD_TOO_LARGE,
        "This request is too large.",
        look.0,
        look.1,
    )
}

/// Sends a window on to `to`. A page and not a redirect: an app's `form-action` policy also holds
/// for the redirect of a form, and would stop the visitor here (card CONSENT-1).
pub fn go_to(look: Look, to: &str) -> Response {
    let to = escape(to);
    // The fragment is for the next page, not for the visitor.
    let shown = to.split('#').next().unwrap_or(&to);
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Ruum</title>\
         <meta http-equiv=\"refresh\" content=\"0;url={to}\">\
         <p><a href=\"{to}\" rel=\"noreferrer\">{shown}</a></p>"
    );
    let mut r = Response::new(Body::from(body));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    security_headers(h, look.0, look.1);
    r
}

/// The "moved" page of a former app address (card ADDR-1): a plain link to `to`, the root of
/// another app of the same tenant that the tenant chose. `200` for `GET` and `HEAD`, `410` for
/// every other method: no request is forwarded and nothing redirects on its own, so a body or a
/// token in the path or query never reaches the other app. The page names no tenant and nothing
/// about the deleted app; `to` is built by the gateway from slugs, but it is escaped all the
/// same. The referrer policy is `no-referrer`, so following the link tells the new app nothing
/// about the old address's path.
pub fn moved(look: Look, to: &str, method: &axum::http::Method) -> Response {
    let status = if method == axum::http::Method::GET || method == axum::http::Method::HEAD {
        StatusCode::OK
    } else {
        StatusCode::GONE
    };
    let to = escape(to);
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>This app has moved</title>\
         <p>This app has moved to <a href=\"{to}\" rel=\"noreferrer\">{to}</a>.</p>\
         <p>Update your links and bookmarks.</p>"
    );
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    security_headers(h, look.0, look.1);
    r
}

/// HTML-escapes `s` for text and a double-quoted attribute.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;

    #[tokio::test]
    async fn the_moved_page_links_and_never_redirects() {
        let r = moved(
            (Frame::Live, "https://ruum.localhost"),
            "https://grove.acme.ruumapps.localhost/",
            &Method::GET,
        );
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().get(header::LOCATION).is_none());
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(r.headers()[header::REFERRER_POLICY], "no-referrer");
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            body.contains("href=\"https://grove.acme.ruumapps.localhost/\""),
            "{body}"
        );
        for m in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
            let r = moved((Frame::Live, "https://ruum.localhost"), "https://x/", &m);
            assert_eq!(r.status(), StatusCode::GONE, "{m}");
        }
        assert_eq!(
            escape("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }
}
