//! The page that a browser gets when a sign-in does not work (card SIGN-IN, backlog A-32): what
//! happened, and one click to go on. A program gets the error JSON as before.
//!
//! - The page takes the **status** (and the reference of a `5xx`) from the JSON answer it stands
//!   for, so the two never differ, and it says no more than that answer about accounts.
//! - Nothing of the request gets into the page but a checked `return_to`, escaped, inside a link
//!   to our own `/v1/auth/login` or `/signin`. The identity provider's `error` is never shown.
//! - The language is one of [`PageLanguage`], never a text of the request.
//! - The page has no script.

use super::{Idp, sign_in_can_return_to, valid_return_to};
use crate::error::ErrorReference;
use crate::state::AppState;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use ruum_core::identity::page_language::PageLanguage;
use ruum_core::tenants::mail::html_escape;

/// Whether a browser opens this address as a page, so a person reads the answer.
pub(super) fn wants_page(headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    match text("sec-fetch-mode") {
        Some(mode) => mode.eq_ignore_ascii_case("navigate"),
        None => text("accept").is_some_and(|a| a.split(',').any(accepts_html)),
    }
}

/// Whether an item of `Accept` asks for HTML. `text/html;q=0` refuses it.
fn accepts_html(item: &str) -> bool {
    let mut parts = item.split(';').map(str::trim);
    parts
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("text/html"))
        && !parts.any(|p| {
            p.split_once('=').is_some_and(|(name, q)| {
                name.trim().eq_ignore_ascii_case("q") && q.trim().parse::<f32>() == Ok(0.0)
            })
        })
}

/// The language of the page: the one that the sign-in started with, else the browser's.
fn page_language(flow: Option<PageLanguage>, headers: &HeaderMap) -> PageLanguage {
    flow.unwrap_or_else(|| {
        PageLanguage::of_accept_language(
            headers
                .get(header::ACCEPT_LANGUAGE)
                .and_then(|v| v.to_str().ok()),
        )
    })
}

/// What the page tells the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    /// The sign-in ran out of time or was finished already (the back button, an old link).
    Expired,
    /// The same, but this browser is signed in.
    SignedInAlready,
    /// The person stopped at the identity provider.
    Cancelled,
    /// Anything else that failed.
    Failed,
    /// The address is not on the list of a closed server. Checked before any account is looked
    /// up, so the page says nothing about accounts.
    NotInvited,
    /// `return_to` does not fit into the cookie of the sign-in.
    ReturnToTooLong,
    /// Link mode (card A-34): the identity already belongs to another account.
    /// The page names the provider that the person picked, never the account.
    LinkAlreadyTaken(Option<Idp>),
    /// Link mode (card A-34): the address is not on the list of a closed server.
    LinkNotInvited,
    /// Link mode (card A-34): the session that started the link ended before the callback.
    LinkSessionEnded,
    /// Link mode (card A-34): the person cancelled at the identity provider.
    LinkCancelled,
    /// Link mode (card A-34): the link request expired, was already used, or belongs to another
    /// session.
    LinkExpired,
    /// Link mode (card A-34): anything else that failed while linking.
    LinkFailed,
}

struct Texts {
    title: &'static str,
    body: &'static str,
}

fn texts(problem: Problem, language: PageLanguage) -> Texts {
    use PageLanguage::{En, Et};
    let (title, body) = match (problem, language) {
        (Problem::Expired, En) => (
            "Sign-in expired",
            "This sign-in has expired or was already used. Sign in again to continue.",
        ),
        (Problem::Expired, Et) => (
            "Sisselogimine aegus",
            "See sisselogimine on aegunud või juba kasutatud. Jätkamiseks logi uuesti sisse.",
        ),
        (Problem::SignedInAlready, En) => (
            "You're already signed in",
            "This sign-in was already used or has expired, but you're signed in. You can go on.",
        ),
        (Problem::SignedInAlready, Et) => (
            "Oled juba sisse logitud",
            "See sisselogimine on juba kasutatud või aegunud, aga sa oled sisse logitud. Võid jätkata.",
        ),
        (Problem::Cancelled, En) => (
            "Sign-in cancelled",
            "Sign-in was cancelled. You can start again whenever you're ready.",
        ),
        (Problem::Cancelled, Et) => (
            "Sisselogimine katkestati",
            "Sisselogimine katkestati. Kui oled valmis, võid uuesti alustada.",
        ),
        (Problem::Failed, En) => (
            "Sign-in didn't work",
            "Something went wrong during sign-in. Try again, or pick another way to sign in.",
        ),
        (Problem::Failed, Et) => (
            "Sisselogimine ei õnnestunud",
            "Sisselogimisel läks midagi valesti. Proovi uuesti või vali mõni muu sisselogimisviis.",
        ),
        (Problem::NotInvited, En) => (
            "This server is by invitation only",
            "Right now only invited addresses can sign in here. Ask the person who runs this server for access, or sign in with another address.",
        ),
        (Problem::NotInvited, Et) => (
            "Siia pääseb ainult kutsega",
            "Praegu saavad siin sisse logida ainult kutsutud aadressid. Küsi ligipääsu serveri haldajalt või logi sisse teise aadressiga.",
        ),
        (Problem::ReturnToTooLong, En) => (
            "This link is too long",
            "The link you opened is too long to keep during sign-in. Sign in first, then open the link again.",
        ),
        (Problem::ReturnToTooLong, Et) => (
            "See link on liiga pikk",
            "Avatud link on liiga pikk, et seda sisselogimise ajal meeles pidada. Logi kõigepealt sisse ja ava siis link uuesti.",
        ),
        (Problem::LinkAlreadyTaken(_), En) => (
            "Sign-in method already used",
            "This sign-in method is already linked to another account. Pick a different sign-in method, or sign out and sign in with that one.",
        ),
        (Problem::LinkAlreadyTaken(_), Et) => (
            "Sisselogimisviis on juba kasutusel",
            "See sisselogimisviis on juba seotud teise kontoga. Vali mõni muu sisselogimisviis või logi välja ja logi sellega sisse.",
        ),
        (Problem::LinkNotInvited, En) => (
            "This server is by invitation only",
            "Right now only invited addresses can sign in here, and the address of this sign-in method is not one of them. It was not added.",
        ),
        (Problem::LinkNotInvited, Et) => (
            "Siia pääseb ainult kutsega",
            "Praegu saavad siin sisse logida ainult kutsutud aadressid ja selle sisselogimisviisi aadress ei ole nende seas. Seda ei lisatud.",
        ),
        (Problem::LinkSessionEnded, En) => (
            "Session ended",
            "Your session ended before this sign-in method could be added. Sign in again and try from your account page.",
        ),
        (Problem::LinkSessionEnded, Et) => (
            "Seanss lõppes",
            "Sinu seanss lõppes enne selle sisselogimisviisi lisamist. Logi uuesti sisse ja proovi konto lehelt uuesti.",
        ),
        (Problem::LinkCancelled, En) => (
            "Adding sign-in method cancelled",
            "Adding a sign-in method was cancelled. You can try again from your account page.",
        ),
        (Problem::LinkCancelled, Et) => (
            "Sisselogimisviisi lisamine katkestati",
            "Sisselogimisviisi lisamine katkestati. Võid konto lehelt uuesti proovida.",
        ),
        (Problem::LinkExpired, En) => (
            "Link request expired",
            "This request to add a sign-in method has expired or was already used. Start again from your account page.",
        ),
        (Problem::LinkExpired, Et) => (
            "Lisamise päring aegus",
            "See sisselogimisviisi lisamise päring on aegunud või juba kasutatud. Alusta konto lehelt uuesti.",
        ),
        (Problem::LinkFailed, En) => (
            "Couldn't add sign-in method",
            "Something went wrong while adding this sign-in method. Try again from your account page.",
        ),
        (Problem::LinkFailed, Et) => (
            "Sisselogimisviisi lisamine ei õnnestunud",
            "Sisselogimisviisi lisamisel läks midagi valesti. Proovi konto lehelt uuesti.",
        ),
    };
    Texts { title, body }
}

/// The link that starts the sign-in again. `return_to` stays when it fits into the cookie of the
/// new sign-in. The identity provider gets the language that the sign-in asked for, or Estonian from
/// the browser. Without either it follows the browser itself, which may want a language that this
/// page does not have.
fn login_link(
    state: &AppState,
    return_to: Option<&str>,
    asked: Option<PageLanguage>,
    page: PageLanguage,
) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    if let Some(r) = return_to
        && sign_in_can_return_to(state, r).unwrap_or(false)
    {
        q.append_pair("return_to", r);
    }
    if let Some(language) = asked.or((page != PageLanguage::En).then_some(page)) {
        q.append_pair("ui_locales", language.tag());
    }
    match q.finish().as_str() {
        "" => "/v1/auth/login".into(),
        query => format!("/v1/auth/login?{query}"),
    }
}

/// The sign-in page of the web UI, where the person picks a way to sign in.
fn choose_link(return_to: Option<&str>) -> String {
    match return_to {
        Some(r) => {
            let mut q = url::form_urlencoded::Serializer::new(String::new());
            q.append_pair("return_to", r);
            format!("/signin?{}", q.finish())
        }
        None => "/signin".into(),
    }
}

/// The page for `problem` in place of `answer`, the JSON answer of the same failure. `asked` is
/// the language that the sign-in started with.
pub(super) fn page(
    state: &AppState,
    headers: &HeaderMap,
    answer: Response,
    problem: Problem,
    asked: Option<PageLanguage>,
    return_to: Option<&str>,
) -> Response {
    let language = page_language(asked, headers);
    // The sign-in checked it when it started; a page never links to another site either way.
    let return_to = return_to.filter(|r| valid_return_to(r));
    let en = language == PageLanguage::En;
    let again = if en {
        "Sign in again"
    } else {
        "Logi uuesti sisse"
    };
    let other_way = if en {
        "Pick another way to sign in"
    } else {
        "Vali muu sisselogimisviis"
    };
    let back_to_account = if en {
        "Back to account"
    } else {
        "Tagasi kontole"
    };
    let (first, second) = match problem {
        Problem::Expired | Problem::Cancelled | Problem::Failed => (
            (login_link(state, return_to, asked, language), again),
            Some((choose_link(return_to), other_way)),
        ),
        Problem::SignedInAlready => (
            (
                return_to.unwrap_or("/").to_string(),
                if en { "Open Ruum" } else { "Ava Ruum" },
            ),
            Some((choose_link(return_to), again)),
        ),
        Problem::NotInvited => ((choose_link(return_to), other_way), None),
        Problem::ReturnToTooLong => (
            (
                login_link(state, None, asked, language),
                if en { "Sign in" } else { "Logi sisse" },
            ),
            None,
        ),
        Problem::LinkAlreadyTaken(_)
        | Problem::LinkNotInvited
        | Problem::LinkCancelled
        | Problem::LinkExpired
        | Problem::LinkFailed => (
            (return_to.unwrap_or("/account").to_string(), back_to_account),
            None,
        ),
        Problem::LinkSessionEnded => (
            (choose_link(Some(return_to.unwrap_or("/account"))), again),
            None,
        ),
    };
    let link = |class: &str, (href, label): (String, &str)| {
        format!(
            "<a class=\"{class}\" href=\"{}\">{}</a>",
            html_escape(&href),
            html_escape(label)
        )
    };
    let links = link("first", first) + &second.map(|s| link("second", s)).unwrap_or_default();
    let (mut parts, _) = answer.into_parts();
    let reference = parts
        .extensions
        .get::<ErrorReference>()
        .map(|r| {
            format!(
                "<p>{}: {}</p>",
                if en { "Reference" } else { "Viide" },
                html_escape(&r.0)
            )
        })
        .unwrap_or_default();
    let Texts { title, body } = texts(problem, language);
    let picked = match problem {
        Problem::LinkAlreadyTaken(Some(idp)) => {
            let name = match idp {
                Idp::Google => "Google",
                Idp::Microsoft => "Microsoft",
                Idp::Passkey if en => "Passkey",
                Idp::Passkey => "Pääsuvõti",
            };
            format!(
                "<p>{}: {name}</p>",
                if en { "You picked" } else { "Sinu valik" }
            )
        }
        _ => String::new(),
    };
    let html = format!(
        "<!doctype html><html lang=\"{lang}\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title} - Ruum</title><style>\
         :root{{color-scheme:light dark}}\
         body{{font:1rem/1.5 system-ui,sans-serif;max-width:28rem;margin:4rem auto;padding:0 1rem}}\
         h1{{font-size:1.4rem}}\
         a{{display:block;margin:.75rem 0;padding:.75rem 1rem;border:1px solid;border-radius:.5rem;\
         text-align:center;color:inherit;text-decoration:none}}\
         .first{{font-weight:600;border-width:2px}}\
         </style><main><h1>{title}</h1><p>{body}</p>{picked}{links}{reference}</main></html>",
        lang = language.tag(),
        title = html_escape(title),
        body = html_escape(body),
    );
    // The status, the reference (`crate::error::request_span` looks for it) and `Retry-After` of
    // the answer stay; the headers of its body go.
    parts.headers.remove(header::CONTENT_LENGTH);
    for (name, value) in [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        parts.headers.insert(name, HeaderValue::from_static(value));
    }
    Response::from_parts(parts, Body::from(html))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{app, sign_in};
    use super::super::{
        Idp, LOGIN_KEEP_SECONDS, LOGIN_SECONDS, LoginFlow, Problem, code_failure, login_cookie_name,
    };
    use crate::error::HttpError;
    use crate::{AppState, router};
    use axum::body::Body;
    use axum::http::{HeaderMap, Request, StatusCode};
    use axum::response::IntoResponse;
    use http_body_util::BodyExt;
    use ruum_core::identity::memory::MemoryOidcClient;
    use ruum_core::identity::page_language::PageLanguage;
    use ruum_core::identity::{LoginStart, VerifiedLogin};
    use std::sync::Arc;
    use tower::ServiceExt;

    const BROWSER: (&str, &str) = ("sec-fetch-mode", "navigate");

    async fn get(
        app: &axum::Router,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::builder().uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let res = app
            .clone()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = res.into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8(body.to_vec()).unwrap(),
        )
    }

    /// A flow cookie of a sign-in that has `seconds` more.
    fn flow_cookie(
        state: &AppState,
        name: &str,
        return_to: &str,
        language: Option<PageLanguage>,
        seconds: i64,
    ) -> String {
        let flow = LoginFlow {
            start: LoginStart {
                authorize_url: String::new(),
                state: name.into(),
                nonce: "nonce".into(),
                pkce_verifier: "verifier".into(),
                return_to: return_to.into(),
            },
            issued_ms: 0,
            language,
            link: None,
        };
        let sealed = state
            .services
            .tokens
            .seal("login", &serde_json::to_value(&flow).unwrap(), seconds)
            .unwrap();
        format!("{}={sealed}", login_cookie_name(name))
    }

    fn verified(email: &str) -> VerifiedLogin {
        VerifiedLogin {
            issuer: MemoryOidcClient::ISSUER.into(),
            subject: email.into(),
            email: Some(email.into()),
            email_verified: true,
            name: None,
            id_token: None,
        }
    }

    fn is_page(headers: &HeaderMap, html: &str) {
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        let csp = headers["content-security-policy"].to_str().unwrap();
        assert!(csp.starts_with("default-src 'none';"), "{csp}");
        assert!(!html.contains("<script"), "{html}");
    }

    /// Backlog A-32: a sign-in that takes 11 minutes ends well; the same code and state never
    /// work a second time, also inside the 20 minutes and with the old cookie.
    #[tokio::test]
    async fn a_slow_sign_in_ends_well_and_works_once() {
        let (app, oidc, state) = app();
        oidc.add_login("slow", verified("slow@example.test"));
        let fc = flow_cookie(&state, "s1", "/files", None, LOGIN_SECONDS - 11 * 60);
        let uri = "/v1/auth/callback?code=slow&state=s1";
        let (status, headers, _) = get(&app, uri, &[("cookie", &fc), BROWSER]).await;
        assert_eq!(status, StatusCode::FOUND);
        assert_eq!(headers["location"], "/files");

        let (status, headers, html) = get(&app, uri, &[("cookie", &fc), BROWSER]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(html.contains("Sign-in expired"), "{html}");
        assert!(
            html.contains("href=\"/v1/auth/login?return_to=%2Ffiles\""),
            "{html}"
        );
        is_page(&headers, &html);
    }

    /// The new sign-in has the language of the first one. A browser with a language that we do not
    /// have gets an English page, but the provider is not told to use English.
    #[tokio::test]
    async fn a_new_sign_in_keeps_the_language_of_the_first() {
        let (app, _, state) = app();
        for (asked, browser, link) in [
            (None, "de", "return_to=%2Ffiles"),
            (None, "en", "return_to=%2Ffiles"),
            (None, "et", "return_to=%2Ffiles&amp;ui_locales=et"),
            (
                Some(PageLanguage::En),
                "et",
                "return_to=%2Ffiles&amp;ui_locales=en",
            ),
        ] {
            let fc = flow_cookie(&state, "s1", "/files", asked, 60);
            let headers = [
                ("cookie", fc.as_str()),
                ("accept-language", browser),
                BROWSER,
            ];
            let (_, _, html) = get(&app, "/v1/auth/callback?code=no&state=s1", &headers).await;
            let link = format!("href=\"/v1/auth/login?{link}\"");
            assert!(html.contains(&link), "{asked:?} {browser}: {html}");
        }
    }

    /// Card A-34: the page of an identity of another account names the provider that the person
    /// picked and goes back to the account; nothing else about the other account.
    #[tokio::test]
    async fn a_taken_identity_names_the_provider_only() {
        let (_, _, state) = app();
        for (language, idp, text) in [
            (PageLanguage::En, Idp::Google, "You picked: Google"),
            (PageLanguage::En, Idp::Passkey, "You picked: Passkey"),
            (PageLanguage::Et, Idp::Microsoft, "Sinu valik: Microsoft"),
            (PageLanguage::Et, Idp::Passkey, "Sinu valik: Pääsuvõti"),
        ] {
            let answer = HttpError(ruum_core::identity::identity_belongs_to_another_account());
            let page = super::page(
                &state,
                &HeaderMap::new(),
                answer.into_response(),
                Problem::LinkAlreadyTaken(Some(idp)),
                Some(language),
                Some("/account"),
            );
            let (parts, body) = page.into_parts();
            assert_eq!(parts.status, StatusCode::CONFLICT);
            let body = body.collect().await.unwrap().to_bytes();
            let html = String::from_utf8(body.to_vec()).unwrap();
            is_page(&parts.headers, &html);
            assert!(html.contains(text), "{html}");
            assert!(html.contains("href=\"/account\""), "{html}");
        }
    }

    /// A callback whose query is not readable is a page for a person too, with the status of the
    /// JSON answer.
    #[tokio::test]
    async fn a_malformed_callback_is_a_page_too() {
        let (app, _, _) = app();
        let uri = "/v1/auth/callback?code=x&state=a&state=b";
        let (json_status, _, json) = get(&app, uri, &[]).await;
        assert_eq!(json_status, StatusCode::BAD_REQUEST);
        assert!(json.starts_with("{\"error\""), "{json}");
        let (status, headers, html) = get(&app, uri, &[BROWSER]).await;
        assert_eq!(status, json_status);
        is_page(&headers, &html);
        assert!(html.contains("Sign-in didn&#39;t work"), "{html}");
        assert!(html.contains("href=\"/v1/auth/login\""), "{html}");
    }

    /// Time ran out, an old link, another browser: one page, the status of the JSON answer.
    #[tokio::test]
    async fn an_expired_or_unknown_sign_in_starts_again_with_one_click() {
        let (app, _, state) = app();
        // After the time that the browser keeps the cookie.
        let gone = LOGIN_SECONDS - LOGIN_KEEP_SECONDS - 120;
        let old = flow_cookie(&state, "s1", "/files", None, gone);
        for cookies in [old.as_str(), "x=1"] {
            let uri = "/v1/auth/callback?code=secret-code&state=s1";
            let (json_status, _, json) = get(&app, uri, &[("cookie", cookies)]).await;
            assert!(json.starts_with("{\"error\""), "{json}");
            for browser in [BROWSER, ("accept", "text/html,*/*;q=0.8")] {
                let (status, headers, html) = get(&app, uri, &[("cookie", cookies), browser]).await;
                assert_eq!((status, status), (json_status, StatusCode::BAD_REQUEST));
                is_page(&headers, &html);
                assert!(html.contains("Sign-in expired"), "{html}");
                assert!(html.contains("href=\"/v1/auth/login\""), "{html}");
                assert!(!html.contains("secret-code"), "{html}");
            }
        }
        // A script gets JSON, whatever it accepts; so does a program that does not ask for HTML.
        for program in [
            vec![("sec-fetch-mode", "cors"), ("accept", "text/html")],
            vec![("accept", "application/json, text/html;q=0")],
            vec![("accept", "application/json, text/html; Q=0.0")],
            vec![("accept", "*/*")],
        ] {
            let (_, _, json) = get(&app, "/v1/auth/callback?code=c&state=s", &program).await;
            assert!(json.starts_with("{\"error\""), "{program:?}: {json}");
        }
    }

    /// Backlog T-562: a sign-in that took more than 20 minutes signs nobody in, also with a good code,
    /// but the new one still goes where the person was going, in the same language.
    #[tokio::test]
    async fn a_late_sign_in_keeps_the_way_back() {
        let (app, oidc, state) = app();
        oidc.add_login("late", verified("late@example.test"));
        let fc = flow_cookie(&state, "s1", "/files", Some(PageLanguage::Et), -60);
        let uri = "/v1/auth/callback?code=late&state=s1";
        let (status, headers, html) = get(&app, uri, &[("cookie", &fc), BROWSER]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        is_page(&headers, &html);
        assert!(html.contains("Sisselogimine aegus"), "{html}");
        assert!(
            html.contains("href=\"/v1/auth/login?return_to=%2Ffiles&amp;ui_locales=et\""),
            "{html}"
        );
        for cookie in headers.get_all("set-cookie") {
            let cookie = cookie.to_str().unwrap();
            assert!(cookie.starts_with("ruum_login_"), "no session: {cookie}");
            assert!(cookie.contains("Max-Age=0"), "{cookie}");
        }
        // The code was not used: the flow ended before it.
        let fc = flow_cookie(&state, "s1", "/files", None, 60);
        let (status, _, _) = get(&app, uri, &[("cookie", &fc), BROWSER]).await;
        assert_eq!(status, StatusCode::FOUND);
    }

    /// An identity provider that does not answer.
    struct Down;

    fn no_answer() -> ruum_core::Error {
        ruum_core::Error::api(ruum_core::ErrorCode::Unavailable, "a detail of the network")
    }

    #[async_trait::async_trait]
    impl ruum_core::identity::OidcClient for Down {
        async fn start_login(
            &self,
            _: Option<String>,
            _: Option<String>,
            _: Option<PageLanguage>,
        ) -> ruum_core::Result<LoginStart> {
            Err(no_answer())
        }
        async fn finish_login(&self, _: &str, _: &LoginStart) -> ruum_core::Result<VerifiedLogin> {
            Err(no_answer())
        }
        async fn logout_url(&self, _: Option<String>) -> ruum_core::Result<String> {
            Err(no_answer())
        }
    }

    /// Backlog T-561 and T-562: a provider that does not answer is no refused code. At the start and
    /// at the end of a sign-in a person gets a page that keeps the way back, a program the JSON.
    #[tokio::test]
    async fn a_provider_that_does_not_answer_refuses_nobody() {
        let (_, _, state) = app();
        let mut services = state.services.clone();
        services.oidc = Arc::new(Down);
        let down = router(AppState::new(services, crate::ApiConfig::default()));
        let fc = flow_cookie(&state, "s1", "/files", None, 60);
        for uri in [
            "/v1/auth/login?return_to=%2Ffiles",
            "/v1/auth/callback?code=c&state=s1",
        ] {
            let (status, _, json) = get(&down, uri, &[("cookie", &fc)]).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert!(json.contains("\"code\":\"unavailable\""), "{json}");
            let (status, headers, html) = get(&down, uri, &[("cookie", &fc), BROWSER]).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            is_page(&headers, &html);
            assert!(html.contains("Sign-in didn&#39;t work"), "{html}");
            assert!(html.contains("Reference: "), "{html}");
            assert!(!html.contains("detail of the network"), "{html}");
            assert!(
                html.contains("href=\"/v1/auth/login?return_to=%2Ffiles\""),
                "{html}"
            );
        }
        // An address of another site is refused before the provider is asked.
        let uri = "/v1/auth/login?return_to=https%3A%2F%2Fevil.example%2F";
        let (status, _, _) = get(&down, uri, &[BROWSER]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // The security log names the two cases apart.
        let refused = ruum_core::Error::api(ruum_core::ErrorCode::Unauthenticated, "no");
        assert_eq!(code_failure(&refused), ("code_refused", Problem::Expired));
        assert_eq!(
            code_failure(&no_answer()),
            ("provider_unavailable", Problem::Failed)
        );
    }

    /// The back button and a second tab after the sign-in: the page says that the person is
    /// signed in, but only with a live session.
    #[tokio::test]
    async fn a_used_sign_in_of_a_signed_in_browser_goes_on() {
        let (app, oidc, state) = app();
        let (session, _) = sign_in(&app, &oidc, "back@example.test").await;
        let uri = "/v1/auth/callback?code=used&state=s1";
        let live = format!("ruum_session={session}");
        let (status, _, html) = get(&app, uri, &[("cookie", &live), BROWSER]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(html.contains("already signed in"), "{html}");
        assert!(html.contains("href=\"/\">Open Ruum"), "{html}");
        // The flow is still there, but its code was used: go on to where it went.
        let both = format!("{live}; {}", flow_cookie(&state, "s1", "/files", None, 60));
        let (status, _, html) = get(&app, uri, &[("cookie", &both), BROWSER]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(html.contains("href=\"/files\">Open Ruum"), "{html}");

        let (_, _, html) = get(&app, uri, &[("cookie", "ruum_session=dead"), BROWSER]).await;
        assert!(html.contains("Sign-in expired"), "{html}");
    }

    /// A person who stops at the provider keeps the way back and the language of the sign-in;
    /// the provider's error text is never shown.
    #[tokio::test]
    async fn a_cancelled_sign_in_keeps_the_way_back_and_the_language() {
        let (app, _, _) = app();
        let (status, headers, _) = get(
            &app,
            "/v1/auth/login?return_to=%2Ffiles&ui_locales=et",
            &[BROWSER],
        )
        .await;
        assert_eq!(status, StatusCode::FOUND);
        let to = url::Url::parse(headers["location"].to_str().unwrap()).unwrap();
        let param = |name: &str| {
            let mut v = to.query_pairs().filter(|(k, _)| k == name);
            v.next().map(|(_, v)| v.into_owned())
        };
        assert_eq!(param("ui_locales").as_deref(), Some("et"));
        let fc = headers["set-cookie"].to_str().unwrap();
        let fc = fc.split(';').next().unwrap();
        let (status, headers, html) = get(
            &app,
            &format!(
                "/v1/auth/callback?error=access_denied&state={}",
                param("state").unwrap()
            ),
            &[("cookie", fc), ("accept-language", "en"), BROWSER],
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        is_page(&headers, &html);
        assert!(html.contains("<html lang=\"et\">"), "{html}");
        assert!(html.contains("Sisselogimine katkestati"), "{html}");
        assert!(
            html.contains("href=\"/v1/auth/login?return_to=%2Ffiles&amp;ui_locales=et\""),
            "{html}"
        );
        assert!(
            headers["set-cookie"]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );

        let (status, headers, html) = get(
            &app,
            "/v1/auth/callback?error=%3Cscript%3Ealert(1)%3C%2Fscript%3E&state=x",
            &[BROWSER],
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        is_page(&headers, &html);
        assert!(!html.contains("alert(1)"), "{html}");
    }

    /// Only a language of ours starts a sign-in with a language.
    #[tokio::test]
    async fn another_language_is_refused() {
        let (app, _, _) = app();
        for bad in ["de", "etu", "en-US", "ET", "et%26prompt%3Dnone", ""] {
            let uri = format!("/v1/auth/login?ui_locales={bad}");
            let (status, _, _) = get(&app, &uri, &[]).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
            // An app sign-in says no for the language too, before it looks at the app.
            let (_, _, json) = get(&app, &format!("{uri}&app_id=x"), &[]).await;
            assert!(json.contains("ui_locales"), "{json}");
        }
    }

    /// A long `return_to`: the person signs in without it and opens the link again (S-52).
    #[tokio::test]
    async fn a_return_address_that_is_too_long_offers_a_plain_sign_in() {
        let (app, _, _) = app();
        let uri = format!("/v1/auth/login?return_to=%2F{}", "a".repeat(6000));
        let (status, headers, html) = get(
            &app,
            &uri,
            &[BROWSER, ("accept-language", "et-EE,en;q=0.8")],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        is_page(&headers, &html);
        assert!(html.contains("See link on liiga pikk"), "{html}");
        assert!(
            html.contains("href=\"/v1/auth/login?ui_locales=et\""),
            "{html}"
        );
        assert!(!html.contains("aaaaaaaaaa"), "{html}");
    }

    /// No link of the page leaves our origin, and a path cannot break out of its attribute.
    #[tokio::test]
    async fn the_page_links_only_to_this_origin() {
        let (app, oidc, state) = app();
        for bad in [
            "https://evil.example/",
            "//evil.example/",
            "/\\evil.example",
        ] {
            let q: String = url::form_urlencoded::byte_serialize(bad.as_bytes()).collect();
            let uri = format!("/v1/auth/login?return_to={q}");
            let (status, headers, _) = get(&app, &uri, &[BROWSER]).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert!(!headers.contains_key("location"));
        }
        let (session, _) = sign_in(&app, &oidc, "links@example.test").await;
        let page = async |return_to: &str| {
            let fc = flow_cookie(&state, "s1", return_to, None, 60);
            let cookies = format!("ruum_session={session}; {fc}");
            let uri = "/v1/auth/callback?code=used&state=s1";
            get(&app, uri, &[("cookie", &cookies), BROWSER]).await.2
        };
        // A sealed flow never holds such an address; the page does not count on it.
        for bad in [
            "https://evil.example/",
            "//evil.example/",
            "/\\evil.example",
        ] {
            let html = page(bad).await;
            assert!(html.contains("href=\"/\">Open Ruum"), "{html}");
            assert!(!html.contains("evil"), "{html}");
        }
        let html = page("/a\"><script>alert(1)</script>").await;
        assert!(
            html.contains("href=\"/a&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\""),
            "{html}"
        );
    }

    /// The closed server answers the same to an address with an account and to one without.
    #[tokio::test]
    async fn a_closed_server_says_nothing_about_accounts() {
        let (app, oidc, state) = app();
        sign_in(&app, &oidc, "known@example.test").await;
        let list =
            crate::signup::EmailAllowList::from_settings(Some("ok@example.test"), None).unwrap();
        let closed = router(AppState::new(
            state.services.clone(),
            crate::ApiConfig {
                signup: Some(Arc::new(list)),
                ..crate::ApiConfig::default()
            },
        ));
        let mut pages = Vec::new();
        for email in ["known@example.test", "stranger@example.test"] {
            oidc.add_login("c", verified(email));
            let fc = flow_cookie(&state, "s1", "/files", None, 60);
            let (status, headers, html) = get(
                &closed,
                "/v1/auth/callback?code=c&state=s1",
                &[("cookie", &fc), BROWSER],
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            is_page(&headers, &html);
            assert!(html.contains("by invitation only"), "{html}");
            assert!(
                html.contains("href=\"/signin?return_to=%2Ffiles\""),
                "{html}"
            );
            assert!(!html.contains(email), "{html}");
            pages.push(html);
        }
        assert_eq!(pages[0], pages[1]);
    }

    /// A server error keeps its status and shows the reference of its log line.
    #[tokio::test]
    async fn a_server_error_shows_its_reference() {
        let (_, _, state) = app();
        let answer = axum::response::IntoResponse::into_response(crate::error::HttpError(
            ruum_core::Error::Internal("a secret detail".into()),
        ));
        let reference = answer
            .extensions()
            .get::<crate::error::ErrorReference>()
            .unwrap()
            .0
            .clone();
        let res = super::page(
            &state,
            &HeaderMap::new(),
            answer,
            super::Problem::Failed,
            Some(PageLanguage::Et),
            None,
        );
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(
            res.extensions()
                .get::<crate::error::ErrorReference>()
                .is_some()
        );
        let html = res.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(html.to_vec()).unwrap();
        assert!(html.contains(&format!("Viide: {reference}")), "{html}");
        assert!(!html.contains("secret detail"), "{html}");
    }
}
