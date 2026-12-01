//! The error response: `{ "error": { "code": "...", "message": "...", "hint": "..." } }`.
//!
//! **Reference IDs (card ERR-1).** Every `5xx` answer carries a short `reference` (ten characters
//! of Crockford base32, for example `7K3QX9M2AB`) in its error JSON, and the server writes one log
//! line with the same reference: `ERROR` for `500`, `502`, `504` and the other server errors,
//! `WARN` for `501 not_implemented` and `503` (expected states, not failures). A person who sees
//! the reference in the web UI can give it to the team, and the team finds the log line. The
//! answer never carries the cause; the log line carries the cause in the form [`cause_of`] gives
//! it: the error kind, the SQLSTATE, constraint and table of a database error, and the error
//! text with quoted values, email-like words and control characters removed, at most
//! [`DETAIL_MAX`] characters (design 9.6, decision 0004-9: no literals in logs). Each request runs
//! in a span with its method and route template ([`request_span`]), so the line names the
//! operation without the path's values. A panic in a handler becomes a `500` with a reference
//! ([`panic_response`]), and a `5xx` that did not come from [`render`] (an extractor rejection)
//! is replaced by the standard internal error with a reference.

use axum::Json;
use axum::extract::MatchedPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ruum_core::{ApiError, Error, ErrorCode};
use serde_json::json;
use tracing::Instrument;

/// An error that renders as the standard error JSON.
#[derive(Debug)]
pub struct HttpError(pub Error);

pub type ApiResult<T> = Result<T, HttpError>;

impl<E: Into<Error>> From<E> for HttpError {
    fn from(e: E) -> Self {
        HttpError(e.into())
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let cause = match &self.0 {
            Error::Api(_) => None,
            e => Some(cause_of(e)),
        };
        render_with_cause(self.0.to_api(), cause)
    }
}

/// The reference of a `5xx` answer, as an extension of the response: set by [`render`], so
/// [`request_span`] knows the answer has its reference and log line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorReference(pub String);

/// What the log line of a `5xx` answer says about its cause (never the answer): see
/// [`cause_of`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorCause {
    /// `database`, `object_store`, `internal`, `panic` or `unhandled`.
    pub kind: &'static str,
    /// The scrubbed detail ([`scrub`]).
    pub detail: String,
}

/// The longest detail of a log line, in characters.
pub const DETAIL_MAX: usize = 300;

/// The cause of an internal error for the log line. A database error gives its SQLSTATE,
/// constraint and table as fields and its message scrubbed; the others their text scrubbed.
pub fn cause_of(e: &Error) -> ErrorCause {
    match e {
        Error::Database(sqlx::Error::Database(db)) => {
            let mut d = format!("sqlstate={}", db.code().as_deref().unwrap_or("-"));
            if let Some(c) = db.constraint() {
                d.push_str(&format!(" constraint={c}"));
            }
            if let Some(t) = db.table() {
                d.push_str(&format!(" table={t}"));
            }
            d.push(' ');
            d.push_str(db.message());
            ErrorCause {
                kind: "database",
                detail: scrub(&d),
            }
        }
        Error::Database(other) => ErrorCause {
            kind: "database",
            detail: scrub(&other.to_string()),
        },
        Error::ObjectStore(e) => ErrorCause {
            kind: "object_store",
            detail: scrub(&e.to_string()),
        },
        Error::Internal(s) => ErrorCause {
            kind: "internal",
            detail: scrub(s),
        },
        Error::Api(a) => ErrorCause {
            kind: "api",
            detail: a.code.as_str().to_string(),
        },
    }
}

/// An error text made fit for a log line: every double-quoted span (Postgres quotes values and
/// names that way, and so do most of our messages) becomes `"…"`, every word with an `@` (an
/// email address, a URL with credentials) becomes `<redacted>`, control characters become spaces
/// (no forged log lines), and the text is cut at [`DETAIL_MAX`] characters.
pub fn scrub(s: &str) -> String {
    let mut unquoted = String::with_capacity(s.len());
    let mut in_quote = false;
    for c in s.chars() {
        if c == '"' {
            if in_quote {
                unquoted.push_str("\"…\"");
            }
            in_quote = !in_quote;
        } else if !in_quote {
            unquoted.push(if c.is_control() { ' ' } else { c });
        }
    }
    if in_quote {
        // An open quote hides the rest: it may be a value.
        unquoted.push_str("\"…");
    }
    let words: Vec<&str> = unquoted
        .split(' ')
        .map(|w| if w.contains('@') { "<redacted>" } else { w })
        .collect();
    let joined = words.join(" ");
    match joined.char_indices().nth(DETAIL_MAX) {
        Some((i, _)) => format!("{}…", &joined[..i]),
        None => joined,
    }
}

/// The Crockford base32 alphabet (no I, L, O, U): easy to read aloud and to type.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new reference: 50 random bits as ten Crockford base32 characters. It only has to be rare
/// enough to find one log line among a day's errors; it is no secret and no capability.
pub fn new_reference() -> String {
    let bytes = uuid::Uuid::now_v7().into_bytes();
    // The last eight bytes of a UUIDv7 are its random part (with the two variant bits on top).
    let mut n = u64::from_be_bytes(bytes[8..16].try_into().unwrap_or([0; 8]));
    let mut out = [0u8; 10];
    for slot in out.iter_mut().rev() {
        *slot = CROCKFORD[(n & 31) as usize];
        n >>= 5;
    }
    out.iter().map(|&b| b as char).collect()
}

/// True for a reference that [`new_reference`] could have made.
pub fn is_reference(s: &str) -> bool {
    s.len() == 10 && s.bytes().all(|b| CROCKFORD.contains(&b))
}

/// Renders an [`ApiError`] with its HTTP status, and its `Retry-After` header when it has one
/// (for example `503 database_not_ready`). A `5xx` answer gets a reference and a log line.
pub fn render(e: ApiError) -> Response {
    render_with_cause(e, None)
}

/// [`render`] with the cause for the log line of a `5xx` answer.
pub fn render_with_cause(e: ApiError, cause: Option<ErrorCause>) -> Response {
    let status =
        StatusCode::from_u16(e.code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    render_status(status, e, cause)
}

fn render_status(status: StatusCode, mut e: ApiError, cause: Option<ErrorCause>) -> Response {
    let retry_after = e.retry_after;
    let reference = status.is_server_error().then(new_reference);
    if let Some(r) = &reference {
        log_server_error(status, &e, cause.as_ref(), r);
        if e.code == ErrorCode::Internal
            && e.hint.as_deref().is_none_or(|h| h.contains("request ID"))
        {
            e.hint = Some(format!(
                "retry later; if it happens again, report the reference {r}"
            ));
        }
    }
    let mut body = json!({ "error": e });
    if let Some(r) = &reference {
        body["error"]["reference"] = json!(r);
    }
    let mut res = (status, Json(body)).into_response();
    if let Some(secs) = retry_after {
        res.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from(secs),
        );
    }
    if let Some(r) = reference {
        res.extensions_mut().insert(ErrorReference(r));
    }
    res
}

/// The one log line of a `5xx` answer. Only the reference, the status, the error code and the
/// cause ([`cause_of`]); never the answer's message (it can name the caller's items).
fn log_server_error(status: StatusCode, e: &ApiError, cause: Option<&ErrorCause>, reference: &str) {
    let code = e.code.as_str();
    let kind = cause.map_or("api", |c| c.kind);
    let detail = cause.map_or("-", |c| c.detail.as_str());
    let status = status.as_u16();
    if status == 501 || status == 503 {
        tracing::warn!(reference, status, code, kind, detail, "server error");
    } else {
        tracing::error!(reference, status, code, kind, detail, "internal error");
    }
}

/// Middleware: runs the request in a span with its method and route template (never the path's
/// values), so the log line of an error names the operation; and replaces a `5xx` answer that
/// did not come from [`render`] (an extractor rejection, for example) with the standard internal
/// error, with a reference and a log line, so no framework text reaches the client.
pub async fn request_span(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", |m| m.as_str())
        .to_string();
    let span = tracing::info_span!("request", method = %req.method(), route = %route);
    async move {
        let res = next.run(req).await;
        if res.status().is_server_error() && res.extensions().get::<ErrorReference>().is_none() {
            let status = res.status();
            let mut out = render_status(
                status,
                ApiError::new(ErrorCode::Internal, "an internal error occurred"),
                Some(ErrorCause {
                    kind: "unhandled",
                    detail: format!("a {} answer without the error JSON", status.as_u16()),
                }),
            );
            // The other headers stay (a cookie that signs out, for example); only the body's
            // own headers are the new body's.
            let (parts, _) = res.into_parts();
            for (name, value) in parts.headers.iter() {
                if name != axum::http::header::CONTENT_TYPE
                    && name != axum::http::header::CONTENT_LENGTH
                {
                    out.headers_mut().append(name.clone(), value.clone());
                }
            }
            return out;
        }
        res
    }
    .instrument(span)
    .await
}

/// The answer to a panic in a handler (`CatchPanicLayer::custom`): the standard internal error
/// with a reference; the log line has the panic message, scrubbed.
pub fn panic_response(payload: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let msg = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_string());
    render_with_cause(
        ApiError::new(ErrorCode::Internal, "an internal error occurred"),
        Some(ErrorCause {
            kind: "panic",
            detail: scrub(&msg),
        }),
    )
}

/// The `501 not_implemented` answer of a handler that is not built yet.
pub fn not_implemented(operation: &str) -> HttpError {
    HttpError(Error::not_implemented(operation))
}

/// The fallback for unknown routes.
pub async fn route_not_found() -> Response {
    render(
        ApiError::new(ErrorCode::NotFound, "no such route")
            .with_hint("see contracts/openapi.yaml for the list of endpoints"),
    )
}

/// The page of the web UI where the user does what an operation at `path` does, for the hint of
/// `user_required` (decision 0003-7, BENCHMARK fix 6). The web UI sends these top-level paths to
/// the page of the current space.
pub fn user_page(path: &str) -> &'static str {
    let rest = path.strip_prefix("/v1/").unwrap_or(path);
    if rest.starts_with("agents") || rest.starts_with("oauth/") {
        "/agents"
    } else if rest.starts_with("invitations") {
        "/members"
    } else if let Some(t) = rest.strip_prefix("tenants/") {
        match t.split('/').nth(1) {
            Some("members") | Some("invitations") => "/members",
            Some("audit") => "/audit",
            _ => "/settings",
        }
    } else if rest == "tenants" {
        "/settings"
    } else {
        "/account"
    }
}

/// Middleware: the hint of a `403 user_required` answer names the page of the web UI where the
/// user does it, with the public URL (`ask the user to do this at https://.../agents`), so an
/// agent can tell its user where to go (decision 0003-7, BENCHMARK fix 6). MCP tool calls run
/// through the same router, so they get the same hint. A more specific hint stays as the handler
/// wrote it ([`keeps_hint`]): a web URL of a space page (`<public URL>/t/...`, decision 0004-20),
/// or a hint code that tells the agent what to do instead (decision 0004-26, for example
/// `dry_run_on_draft_branch`: make a branch and dry-run there).
pub async fn user_required_hint(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    let res = next.run(req).await;
    if res.status() != StatusCode::FORBIDDEN {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        return render(ApiError::new(
            ErrorCode::Internal,
            "the answer could not be read",
        ));
    };
    let mut v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return Response::from_parts(parts, axum::body::Body::from(bytes)),
    };
    if v["error"]["code"] != "user_required" {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    }
    if v["error"]["hint"]
        .as_str()
        .is_some_and(|h| keeps_hint(h, &state.config.public_url))
    {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    }
    let url = format!(
        "{}{}",
        state.config.public_url.trim_end_matches('/'),
        user_page(&path)
    );
    v["error"]["hint"] = json!(format!(
        "ask the user to do this in the Ruum web UI at {url}"
    ));
    let out = v.to_string();
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(out))
}

/// Whether the hint of a `user_required` answer is more specific than the page of the web UI that
/// [`user_required_hint`] would write, so it stays:
///
/// - a web URL of a space page (`<public URL>/t/...`; decision 0004-20, C-16: for example the
///   Columns tab of a database for `confirmColumnClasses`);
/// - a hint code (decision 0004-26): one word of lower-case ASCII letters, digits and `_` that
///   starts with a letter, such as `dry_run_on_draft_branch`. The generic hint of
///   `Error::user_required` ("ask the user to do it in the web UI") is a sentence, so it is
///   still replaced by the page.
pub fn keeps_hint(hint: &str, public_url: &str) -> bool {
    let origin = public_url.trim_end_matches('/');
    if hint.starts_with(&format!("{origin}/t/")) {
        return true;
    }
    let mut chars = hint.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::{
        DETAIL_MAX, HttpError, cause_of, is_reference, keeps_hint, new_reference, panic_response,
        render, request_span, scrub, user_page, user_required_hint,
    };
    use axum::response::IntoResponse;
    use ruum_core::{ApiError, Error, ErrorCode};
    use std::sync::{Arc, Mutex};

    async fn json_of(res: axum::response::Response) -> serde_json::Value {
        let body = axum::body::to_bytes(res.into_body(), 65536).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    /// A log writer for one test (card ERR-1: the log line of a 5xx).
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Captured {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }
    fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
        let out = Captured::default();
        let w = out.clone();
        let sub = tracing_subscriber::fmt()
            .with_writer(move || w.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        (out, tracing::subscriber::set_default(sub))
    }

    /// ERR-1: an internal error answers with a reference and the generic message; the cause
    /// is only in the log line, with the same reference, scrubbed.
    #[tokio::test(flavor = "current_thread")]
    async fn an_internal_error_has_a_reference_and_a_scrubbed_log_line() {
        let (log, _guard) = capture();
        let res = HttpError(Error::Internal(
            "could not move \"Kati salary.xlsx\" for kati@example.com\nERROR forged".into(),
        ))
        .into_response();
        assert_eq!(res.status().as_u16(), 500);
        let v = json_of(res).await;
        let r = v["error"]["reference"]
            .as_str()
            .expect("a reference")
            .to_string();
        assert!(is_reference(&r), "{r}");
        assert_eq!(v["error"]["code"], "internal");
        assert_eq!(v["error"]["message"], "an internal error occurred");
        assert_eq!(
            v["error"]["hint"],
            format!("retry later; if it happens again, report the reference {r}")
        );
        let body = v.to_string();
        assert!(!body.contains("salary") && !body.contains("kati") && !body.contains("move"));
        let text = log.text();
        let line = text
            .lines()
            .find(|l| l.contains(&r))
            .expect("a log line with the reference");
        assert!(line.contains("ERROR"), "{line}");
        assert!(
            line.contains("kind=\"internal\"") || line.contains("kind=internal"),
            "{line}"
        );
        assert!(line.contains("could not move"), "{line}");
        assert!(
            !text.contains("salary") && !text.contains("kati@"),
            "{text}"
        );
        assert_eq!(
            text.lines().filter(|l| l.contains("forged")).count(),
            1,
            "{text}"
        );
        assert!(
            !text.lines().any(|l| l.starts_with("ERROR forged")),
            "{text}"
        );
    }

    /// ERR-1: refusals have no reference and no log line; a 503 has both (a warning), and keeps
    /// its Retry-After.
    #[tokio::test(flavor = "current_thread")]
    async fn only_server_errors_have_a_reference() {
        let (log, _guard) = capture();
        let v = json_of(render(ApiError::new(ErrorCode::NotFound, "node not found"))).await;
        assert!(v["error"].get("reference").is_none(), "{v}");
        let v = json_of(HttpError(Error::permission_denied()).into_response()).await;
        assert!(v["error"].get("reference").is_none(), "{v}");
        assert!(log.text().is_empty(), "{}", log.text());
        let res = render(
            ApiError::new(ErrorCode::DatabaseNotReady, "not ready")
                .with_hint("retry")
                .with_retry_after(2),
        );
        assert_eq!(res.status().as_u16(), 503);
        assert_eq!(res.headers()["retry-after"], "2");
        let v = json_of(res).await;
        let r = v["error"]["reference"].as_str().unwrap();
        assert!(is_reference(r));
        assert_eq!(v["error"]["hint"], "retry", "a specific hint stays");
        let text = log.text();
        let line = text.lines().find(|l| l.contains(r)).unwrap();
        assert!(
            line.contains("WARN") && line.contains("database_not_ready"),
            "{line}"
        );
    }

    /// ERR-1: a panic and a 5xx without the error JSON become the standard internal error with
    /// a reference, the log line names the route template (not the path's values), and the
    /// other headers stay.
    #[tokio::test(flavor = "current_thread")]
    async fn panics_and_bare_server_errors_get_a_reference() {
        use axum::routing::get;
        use tower::ServiceExt;
        let (log, _guard) = capture();
        let app: axum::Router = axum::Router::new()
            .route(
                "/v1/nodes/{id}/boom",
                get(|| async {
                    if true {
                        panic!("index out of range for \"kati\"");
                    }
                    ""
                }),
            )
            .route(
                "/v1/bare",
                get(|| async {
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        [("set-cookie", "ruum_session=; Max-Age=0")],
                        "Missing request extension: AppState",
                    )
                }),
            )
            .layer(tower_http::catch_panic::CatchPanicLayer::custom(
                panic_response,
            ))
            .layer(axum::middleware::from_fn(request_span));
        let call = |path: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    axum::http::Request::get(path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            }
        };
        let res = call("/v1/nodes/0190f0e2-aaaa-7bbb-8ccc-123456789abc/boom").await;
        assert_eq!(res.status().as_u16(), 500);
        let v = json_of(res).await;
        let r = v["error"]["reference"].as_str().unwrap().to_string();
        assert_eq!(v["error"]["code"], "internal");
        assert!(!v.to_string().contains("index out of range"), "{v}");
        let text = log.text();
        let line = text.lines().find(|l| l.contains(&r)).unwrap();
        assert!(
            line.contains("panic") && line.contains("index out of range"),
            "{line}"
        );
        assert!(line.contains("/v1/nodes/{id}/boom"), "{line}");
        assert!(
            !line.contains("0190f0e2") && !line.contains("kati"),
            "{line}"
        );

        let res = call("/v1/bare").await;
        assert_eq!(res.status().as_u16(), 500);
        assert_eq!(res.headers()["set-cookie"], "ruum_session=; Max-Age=0");
        assert_eq!(res.headers()["content-type"], "application/json");
        let v = json_of(res).await;
        assert!(is_reference(v["error"]["reference"].as_str().unwrap()));
        assert!(!v.to_string().contains("Missing"), "{v}");
        assert!(log.text().contains("unhandled"));
    }

    #[test]
    fn scrub_removes_values_addresses_and_control_characters() {
        assert_eq!(
            scrub("duplicate key value violates unique constraint \"nodes_pkey\""),
            "duplicate key value violates unique constraint \"…\""
        );
        assert_eq!(
            scrub("mail to kati@example.com failed"),
            "mail to <redacted> failed"
        );
        assert_eq!(scrub("a\nb\r\u{1b}[31mc"), "a b  [31mc");
        assert_eq!(scrub("open \"secret value"), "open \"…");
        let long = "x".repeat(DETAIL_MAX + 50);
        assert_eq!(scrub(&long).chars().count(), DETAIL_MAX + 1);
        let c = cause_of(&Error::Internal("lost \"Plan.txt\"".into()));
        assert_eq!((c.kind, c.detail.as_str()), ("internal", "lost \"…\""));
    }

    #[test]
    fn references_are_ten_crockford_characters_and_differ() {
        let a = new_reference();
        let b = new_reference();
        assert!(is_reference(&a) && is_reference(&b), "{a} {b}");
        assert_ne!(a, b);
        assert!(!is_reference("7K3QX9M2AI"));
        assert!(!is_reference("7K3QX9M2A"));
    }

    #[tokio::test]
    async fn render_sends_the_status_sqlstate_and_retry_after() {
        let res = render(
            ApiError::new(ErrorCode::DatabaseNotReady, "not ready")
                .with_hint("retry")
                .with_retry_after(2),
        );
        assert_eq!(res.status().as_u16(), 503);
        assert_eq!(res.headers()["retry-after"], "2");
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"]["code"], "database_not_ready");
        assert!(v["error"].get("retry_after").is_none(), "{v}");

        let res = render(ApiError::new(ErrorCode::QueryFailed, "failed").with_sqlstate("23505"));
        assert_eq!(res.status().as_u16(), 400);
        assert!(res.headers().get("retry-after").is_none());
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"]["sqlstate"], "23505");
    }

    #[test]
    fn user_required_hints_name_the_page() {
        assert_eq!(user_page("/v1/agents"), "/agents");
        assert_eq!(user_page("/v1/agents/x/keys"), "/agents");
        assert_eq!(user_page("/v1/oauth/consent"), "/agents");
        assert_eq!(user_page("/v1/tenants/t/members/u"), "/members");
        assert_eq!(user_page("/v1/tenants/t/invitations"), "/members");
        assert_eq!(user_page("/v1/invitations/accept"), "/members");
        assert_eq!(user_page("/v1/tenants/t/audit"), "/audit");
        assert_eq!(user_page("/v1/tenants/t"), "/settings");
        assert_eq!(user_page("/v1/tenants"), "/settings");
        assert_eq!(user_page("/v1/me/app-passwords"), "/account");
    }

    #[test]
    fn hint_codes_and_space_pages_are_kept() {
        let url = "https://ruum.localhost/";
        assert!(keeps_hint("dry_run_on_draft_branch", url));
        assert!(keeps_hint("write_grant_required", url));
        assert!(keeps_hint(
            "https://ruum.localhost/t/acme/n/1?tab=columns",
            url
        ));
        assert!(!keeps_hint("ask the user to do it in the web UI", url));
        assert!(!keeps_hint("", url));
        assert!(!keeps_hint("Dry_run", url));
        assert!(!keeps_hint("_x", url));
        assert!(!keeps_hint("dry-run", url));
        assert!(!keeps_hint("see https://ruum.localhost/t/x", url));
        assert!(!keeps_hint("https://evil.example/t/acme", url));
    }

    /// T-81: the middleware keeps a hint code (decision 0004-26) and still names the page for
    /// the generic `user_required` hint.
    #[tokio::test]
    async fn the_middleware_keeps_a_hint_code_and_rewrites_the_generic_hint() {
        use axum::routing::get;
        use tower::ServiceExt;
        let (_, _, state) = crate::routes::auth::tests::app();
        let app = axum::Router::new()
            .route(
                "/v1/databases/x/migrations",
                get(|| async {
                    crate::error::HttpError(Error::Api(
                        ApiError::new(ErrorCode::UserRequired, "only on a draft branch")
                            .with_hint("dry_run_on_draft_branch"),
                    ))
                }),
            )
            .route(
                "/v1/agents",
                get(|| async { crate::error::HttpError(Error::user_required()) }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                user_required_hint,
            ))
            .with_state(state.clone());
        let call = |path: &'static str| {
            let app = app.clone();
            async move {
                let res = app
                    .oneshot(
                        axum::http::Request::get(path)
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(res.status().as_u16(), 403);
                let body = axum::body::to_bytes(res.into_body(), 65536).await.unwrap();
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()
            }
        };
        let v = call("/v1/databases/x/migrations").await;
        assert_eq!(v["error"]["code"], "user_required");
        assert_eq!(v["error"]["hint"], "dry_run_on_draft_branch", "{v}");
        let v = call("/v1/agents").await;
        assert_eq!(v["error"]["code"], "user_required");
        let origin = state.config.public_url.trim_end_matches('/');
        assert_eq!(
            v["error"]["hint"],
            format!("ask the user to do this in the Ruum web UI at {origin}/agents"),
            "{v}"
        );
    }
}
