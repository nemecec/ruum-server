//! The error response: `{ "error": { "code": "...", "message": "...", "hint": "..." } }`.
//!
//! **Reference IDs (card ERR-1).** Every `5xx` answer carries a short `reference` (ten characters
//! of Crockford base32, for example `7K3QX9M2AB`) in its error JSON, and the server writes one log
//! line with the same reference. The level follows the error code, not only the status: `WARN`
//! for `501 not_implemented`, `503 database_not_ready`, `503 unavailable` and `504
//! statement_timeout` (expected states or a tenant's own slow query, not faults of the platform),
//! `ERROR` for every other server error (`500 internal`, a bare `502`...). A person who sees
//! the reference in the web UI can give it to the team, and the team finds the log line.
//!
//! **What the log line holds** (design 9.6: free text counts as personal; decision 0004-9: no
//! literals in logs). Only typed fields, never free text: the reference, the status, the error
//! code, the error kind ([`ErrorCause`]: `database`, `object_store`, `internal`,
//! `engine_refused`, `panic`, `unhandled`), and for a database error its SQLSTATE; for another
//! database or object store error the name of its variant; for a panic its code location (file, line, column). The text of an
//! `Error::Internal`, of an object store error, of a panic and the answer's `message` are never
//! logged: they can hold names, paths and values. Each request runs in a span with its method and
//! route template ([`request_span`]), so the line names the operation without the path's values.
//!
//! **Panics.** A panic in a request becomes a `500` with a reference ([`panic_response`]). The
//! panic hook ([`install_panic_hook`]) withholds the message of a panic inside a request (the
//! default hook would print it to stderr) and keeps only its location for the log line; panics
//! outside requests (tests, start-up) go to the previous hook unchanged. A `5xx` that did not come
//! from [`render`] (an extractor rejection) is replaced by the standard internal error with a
//! reference.

use axum::Json;
use axum::extract::MatchedPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ruum_core::{ApiError, Error, ErrorCode};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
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

/// What the log line of a `5xx` answer says about its cause (never the answer). Only typed,
/// checked values; see the module docs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorCause {
    /// `database`, `object_store`, `internal`, `panic` or `unhandled`.
    pub kind: &'static str,
    /// The SQLSTATE of a database error (five characters of `0-9A-Z`).
    pub sqlstate: Option<String>,
    /// The variant of a non-database error (`RowNotFound`, `PoolTimedOut`, `NotFound`...), when
    /// it is a plain identifier.
    pub variant: Option<String>,
    /// The code location of a panic (`crates/x/src/y.rs:10:5`).
    pub location: Option<String>,
}

impl ErrorCause {
    fn kind(kind: &'static str) -> Self {
        ErrorCause {
            kind,
            sqlstate: None,
            variant: None,
            location: None,
        }
    }
}

/// A Rust variant name (`[A-Za-z_][A-Za-z0-9_]*`, at most 63 characters), else nothing: no value
/// of a row or of a request passes this.
fn identifier(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let ok = s.len() <= 63
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| s.to_string())
}

/// The name of the variant of an error from its `Debug` form (`NotFound { path: .. }` gives
/// `NotFound`), checked by [`identifier`].
fn variant_of(e: &dyn std::fmt::Debug) -> Option<String> {
    let d = format!("{e:?}");
    let end = d
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(d.len());
    identifier(&d[..end])
}

/// The cause of an internal error for the log line: typed fields only, no free text.
pub fn cause_of(e: &Error) -> ErrorCause {
    match e {
        Error::Database(sqlx::Error::Database(db)) => ErrorCause {
            sqlstate: db.code().and_then(|c| {
                (c.len() == 5
                    && c.bytes()
                        .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()))
                .then(|| c.to_string())
            }),
            // No constraint or table name: on a tenant database these are names the tenant
            // chose (`customer_kati_tamm`), and a shape check cannot tell them from the
            // platform's (backlog ERR1-D2; Kimi review 5, finding 2).
            ..ErrorCause::kind("database")
        },
        Error::Database(other) => ErrorCause {
            variant: variant_of(other),
            ..ErrorCause::kind("database")
        },
        Error::ObjectStore(e) => ErrorCause {
            variant: variant_of(e),
            ..ErrorCause::kind("object_store")
        },
        Error::Internal(_) => ErrorCause::kind("internal"),
        Error::EngineRefused(_) => ErrorCause::kind("engine_refused"),
        Error::Api(_) => ErrorCause::kind("api"),
    }
}

/// The Crockford base32 alphabet (no I, L, O, U): easy to read aloud and to type.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A new reference: 50 bits from the thread's CSPRNG (`rand`) as ten Crockford base32 characters.
/// No timestamp and no shared counter, so references do not show the order or the amount of
/// other requests (Kimi review 5, finding 3). It only has to be rare enough to find one log line
/// among a day's errors; it is no secret and no capability.
pub fn new_reference() -> String {
    let mut n = rand::random::<u64>() & ((1u64 << 50) - 1);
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
    // After a full plan the client makes room and sends the same request with the same key; a kept
    // refusal would answer it for a day (backlog T-575). A known commit keeps the key all the same.
    let send_again = e.send_again || e.code.is_full_plan();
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
    if send_again {
        res.extensions_mut().insert(crate::auth::NothingWritten);
    }
    if let Some(r) = reference {
        res.extensions_mut().insert(ErrorReference(r));
    }
    res
}

/// True for the codes of a `5xx` that are expected states or a tenant's own doing, not faults of
/// the platform: their line is a `WARN` (the staging check counts only `ERROR` lines).
fn is_expected_server_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::NotImplemented
            | ErrorCode::DatabaseNotReady
            | ErrorCode::Unavailable
            | ErrorCode::StatementTimeout
    )
}

/// The one log line of a `5xx` answer: typed fields only (module docs).
fn log_server_error(status: StatusCode, e: &ApiError, cause: Option<&ErrorCause>, reference: &str) {
    let code = e.code.as_str();
    let kind = cause.map_or("api", |c| c.kind);
    let f = |o: Option<&Option<String>>| o.and_then(|v| v.clone()).unwrap_or_else(|| "-".into());
    let sqlstate = f(cause.map(|c| &c.sqlstate));
    let variant = f(cause.map(|c| &c.variant));
    let location = f(cause.map(|c| &c.location));
    let status = status.as_u16();
    // A `503` with a cause is a database error of the platform (a statement or a lock wait that
    // Postgres ended at the pool's limit, card CORE-3): a fault, with its SQLSTATE.
    if is_expected_server_error(e.code) && cause.is_none() {
        tracing::warn!(reference, status, code, kind, "server error");
    } else {
        tracing::error!(
            reference,
            status,
            code,
            kind,
            sqlstate = %sqlstate,
            variant = %variant,
            location = %location,
            "internal error"
        );
    }
}

thread_local! {
    /// True while this thread polls a request of the API router ([`request_span`]).
    static IN_REQUEST: Cell<bool> = const { Cell::new(false) };
    /// The location of the last panic inside a request on this thread, for [`panic_response`].
    static PANIC_LOCATION: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Installs, once per process, a panic hook that withholds the message of a panic inside a
/// request of the API router (it can hold names and values) and keeps only its location for
/// the log line of [`panic_response`]. Any other panic goes to the hook that was there before.
pub fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if IN_REQUEST.with(Cell::get) {
                let location = info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
                PANIC_LOCATION.with(|p| *p.borrow_mut() = location);
            } else {
                previous(info);
            }
        }));
    });
}

/// A request's future, polled with [`IN_REQUEST`] set.
struct InRequest<F> {
    inner: Pin<Box<F>>,
}

impl<F: Future> Future for InRequest<F> {
    type Output = F::Output;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let before = IN_REQUEST.with(|f| f.replace(true));
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                IN_REQUEST.with(|f| f.set(self.0));
            }
        }
        let _restore = Restore(before);
        self.inner.as_mut().poll(cx)
    }
}

/// The part of a request that runs in a task of its own (`crate::auth::idempotency`): it stays
/// marked as inside a request and in the request's span, and a panic becomes [`panic_response`]
/// on the thread that has its location. Without this the panic hook would print the message of
/// the panic, which can hold names and values (card IDEMP-1).
pub(crate) fn detached<F>(work: F) -> impl Future<Output = Response> + Send + 'static
where
    F: Future<Output = Response> + Send + 'static,
{
    use futures::FutureExt as _;
    let span = tracing::Span::current();
    InRequest {
        inner: Box::pin(async move {
            match std::panic::AssertUnwindSafe(work).catch_unwind().await {
                Ok(res) => res,
                Err(payload) => panic_response(payload),
            }
        }),
    }
    .instrument(span)
}

/// Middleware: runs the request in a span with its method and route template (never the path's
/// values), so the log line of an error names the operation, with panics marked as inside a
/// request ([`install_panic_hook`]); and replaces a `5xx` answer that did not come from
/// [`render`] (an extractor rejection, for example) with the standard internal error, with a
/// reference and a log line, so no framework text reaches the client.
pub async fn request_span(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    // The whole middleware runs marked as inside a request, so a panic in its own
    // post-processing keeps its message out of the log too.
    InRequest {
        inner: Box::pin(request_span_inner(req, next)),
    }
    .await
}

async fn request_span_inner(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", |m| m.as_str())
        .to_string();
    let span = tracing::info_span!("request", method = %req.method(), route = %route);
    let res = next.run(req).instrument(span.clone()).await;
    let _entered = span.enter();
    if !res.status().is_server_error() || res.extensions().get::<ErrorReference>().is_some() {
        return res;
    }
    let status = res.status();
    let mut out = render_status(
        status,
        ApiError::new(ErrorCode::Internal, "an internal error occurred"),
        Some(ErrorCause::kind("unhandled")),
    );
    // Only the headers that do not describe the dropped body stay (a cookie that signs out, a
    // retry time, a sign-in challenge); encoding, length, range and digest headers go with it.
    let (parts, _) = res.into_parts();
    for name in [
        axum::http::header::SET_COOKIE,
        axum::http::header::RETRY_AFTER,
        axum::http::header::WWW_AUTHENTICATE,
    ] {
        if name != axum::http::header::RETRY_AFTER || !out.headers().contains_key(&name) {
            for value in parts.headers.get_all(&name) {
                out.headers_mut().append(name.clone(), value.clone());
            }
        }
    }
    out
}

/// The answer to a panic in a request (`CatchPanicLayer::custom`): the standard internal error
/// with a reference. The log line has the panic's location (from [`install_panic_hook`]), never
/// its message.
pub fn panic_response(_payload: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let location = PANIC_LOCATION.with(|p| p.borrow_mut().take());
    render_with_cause(
        ApiError::new(ErrorCode::Internal, "an internal error occurred"),
        Some(ErrorCause {
            location,
            ..ErrorCause::kind("panic")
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
        HttpError, cause_of, install_panic_hook, is_reference, keeps_hint, new_reference,
        panic_response, render, request_span, user_page, user_required_hint,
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
    impl Captured {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    thread_local! {
        /// The capture of the test that runs on this thread, if any (card REL-2).
        static SINK: std::cell::RefCell<Option<Captured>> = const { std::cell::RefCell::new(None) };
    }

    /// The writer of the one process-wide subscriber: it writes to the capture of the current
    /// thread and drops the line when the thread has none.
    struct ThreadSink;
    impl std::io::Write for ThreadSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            SINK.with(|s| {
                if let Some(c) = s.borrow().as_ref() {
                    c.0.lock().unwrap().extend_from_slice(buf);
                }
            });
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Ends the capture of this thread when dropped.
    struct CaptureGuard;
    impl Drop for CaptureGuard {
        fn drop(&mut self) {
            SINK.with(|s| *s.borrow_mut() = None);
        }
    }

    /// Captures the log lines of the current thread until the guard drops (card REL-2).
    ///
    /// A scoped subscriber per test (`set_default`) was flaky under parallel tests: while it is
    /// the only live dispatcher, tracing-core decides a callsite's interest from the default
    /// dispatcher of whichever thread hits the callsite first. A thread without a subscriber
    /// caches "never", and the test's line is lost (CI run 47342342407). So the test binary has
    /// one global subscriber that enables `INFO` and above everywhere, and each test reads only
    /// the lines of its own thread (the tests run on a current-thread runtime).
    fn capture() -> (Captured, CaptureGuard) {
        static GLOBAL: std::sync::Once = std::sync::Once::new();
        GLOBAL.call_once(|| {
            let sub = tracing_subscriber::fmt()
                .with_writer(|| ThreadSink)
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .finish();
            tracing::subscriber::set_global_default(sub)
                .expect("no other global subscriber in the tests of ruum-api");
        });
        let out = Captured::default();
        SINK.with(|s| *s.borrow_mut() = Some(out.clone()));
        (out, CaptureGuard)
    }

    /// ERR-1: an internal error answers with a reference and the generic message; the cause
    /// is only in the log line, with the same reference, scrubbed.
    #[tokio::test(flavor = "current_thread")]
    async fn an_internal_error_has_a_reference_and_a_scrubbed_log_line() {
        let (log, _guard) = capture();
        let res = HttpError(Error::Internal(
            "could not move 'Kati Tamm' /Users/kati/Plan.txt token=sesame for kati@example.com\nERROR forged".into(),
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
        assert!(!body.contains("Kati") && !body.contains("sesame") && !body.contains("move"));
        let text = log.text();
        let line = text
            .lines()
            .find(|l| l.contains(&r))
            .expect("a log line with the reference");
        assert!(line.contains("ERROR"), "{line}");
        assert!(line.contains("kind=\"internal\""), "{line}");
        for v in ["Kati", "kati", "sesame", "Plan.txt", "move", "forged"] {
            assert!(!text.contains(v), "{v} in {text}");
        }
        assert_eq!(text.lines().count(), 1, "{text}");
    }

    /// ERR-1: refusals have no reference and no log line; a 503 and a 504 statement_timeout have
    /// both (a warning), the 503 keeps its Retry-After, and a 500 is an ERROR line.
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
        // A tenant's slow query (504 statement_timeout) is a warning with a reference, never an
        // ERROR line (the staging check counts those).
        let res = render(ApiError::new(ErrorCode::StatementTimeout, "too slow"));
        assert_eq!(res.status().as_u16(), 504);
        let v = json_of(res).await;
        let r = v["error"]["reference"].as_str().unwrap();
        assert!(is_reference(r));
        let text = log.text();
        let line = text.lines().find(|l| l.contains(r)).unwrap();
        assert!(
            line.contains("WARN") && line.contains("statement_timeout"),
            "{line}"
        );
        assert!(!line.contains("internal error"), "{line}");
        // A 500 stays an ERROR line.
        let v = json_of(render(ApiError::new(ErrorCode::Internal, "boom"))).await;
        let r = v["error"]["reference"].as_str().unwrap();
        let text = log.text();
        let line = text.lines().find(|l| l.contains(r)).unwrap();
        assert!(line.contains("ERROR"), "{line}");
    }

    /// Card CORE-3: a statement of the platform that Postgres ended at the limit of the core pool
    /// answers `503` with `Retry-After` and no detail, and its line is an ERROR with the
    /// SQLSTATE: a slow platform statement is a fault, unlike a tenant's own slow query.
    #[tokio::test(flavor = "current_thread")]
    async fn a_statement_cut_by_the_pool_is_a_503_and_an_error_line() {
        let (log, _guard) = capture();
        let e = sqlx::Error::Database(Box::new(TestDbError {
            code: "57014",
            message: "canceling statement due to statement timeout",
        }));
        let res = HttpError(Error::Database(e)).into_response();
        assert_eq!(res.status().as_u16(), 503);
        assert!(res.headers().contains_key("retry-after"));
        let v = json_of(res).await;
        assert_eq!(v["error"]["code"], "unavailable");
        assert!(!v.to_string().contains("canceling"), "{v}");
        let text = log.text();
        assert!(text.contains("ERROR") && text.contains("57014"), "{text}");
    }

    /// ERR-1: a panic and a 5xx without the error JSON become the standard internal error with
    /// a reference, the log line names the route template (not the path's values), and the
    /// other headers stay.
    #[tokio::test(flavor = "current_thread")]
    async fn panics_and_bare_server_errors_get_a_reference() {
        use axum::routing::get;
        use tower::ServiceExt;
        install_panic_hook();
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
                        [
                            ("set-cookie", "ruum_session=; Max-Age=0"),
                            ("content-encoding", "gzip"),
                            ("etag", "\"x\""),
                        ],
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
        assert!(line.contains("kind=\"panic\""), "{line}");
        assert!(
            line.contains("location=crates/ruum-api/src/error.rs:"),
            "{line}"
        );
        assert!(!text.contains("index out of range"), "{text}");
        assert!(line.contains("/v1/nodes/{id}/boom"), "{line}");
        assert!(
            !line.contains("0190f0e2") && !line.contains("kati"),
            "{line}"
        );

        let res = call("/v1/bare").await;
        assert_eq!(res.status().as_u16(), 500);
        assert_eq!(res.headers()["set-cookie"], "ruum_session=; Max-Age=0");
        assert_eq!(res.headers()["content-type"], "application/json");
        assert!(res.headers().get("content-encoding").is_none());
        assert!(res.headers().get("etag").is_none());
        let v = json_of(res).await;
        assert!(is_reference(v["error"]["reference"].as_str().unwrap()));
        assert!(!v.to_string().contains("Missing"), "{v}");
        assert!(log.text().contains("unhandled"));
    }

    /// Card IDEMP-1 (WEB-4): a panic in the task of a request keeps its message out of the log,
    /// and its line has the location and the route.
    #[tokio::test(flavor = "current_thread")]
    async fn a_panic_in_the_task_of_a_request_keeps_its_message_out_of_the_log() {
        use tower::ServiceExt;
        install_panic_hook();
        let (log, _guard) = capture();
        let app: axum::Router = axum::Router::new()
            .route(
                "/v1/things/{id}",
                axum::routing::post(|| async {
                    tokio::spawn(super::detached(async {
                        if true {
                            panic!("no such person: \"kati\"");
                        }
                        "".into_response()
                    }))
                    .await
                    .unwrap()
                }),
            )
            .layer(axum::middleware::from_fn(request_span));
        let res = app
            .oneshot(
                axum::http::Request::post("/v1/things/7")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 500);
        let v = json_of(res).await;
        let r = v["error"]["reference"].as_str().unwrap().to_string();
        let text = log.text();
        assert!(!text.contains("kati"), "{text}");
        let line = text.lines().find(|l| l.contains(&r)).unwrap();
        assert!(line.contains("kind=\"panic\""), "{line}");
        assert!(
            line.contains("location=crates/ruum-api/src/error.rs:"),
            "{line}"
        );
        assert!(line.contains("/v1/things/{id}"), "{line}");
    }

    /// A database error of a tenant's own schema: its table and constraint names are the
    /// tenant's.
    #[derive(Debug)]
    struct TenantDbError;

    impl std::fmt::Display for TenantDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("duplicate key in customer_kati_tamm")
        }
    }

    impl std::error::Error for TenantDbError {}

    impl sqlx::error::DatabaseError for TenantDbError {
        fn message(&self) -> &str {
            "duplicate key in customer_kati_tamm"
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some("23505".into())
        }
        fn constraint(&self) -> Option<&str> {
            Some("token_hunter2_key")
        }
        fn table(&self) -> Option<&str> {
            Some("customer_kati_tamm")
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::UniqueViolation
        }
    }

    /// A database error with a code and a message.
    #[derive(Debug)]
    struct TestDbError {
        code: &'static str,
        message: &'static str,
    }

    impl std::fmt::Display for TestDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.message)
        }
    }

    impl std::error::Error for TestDbError {}

    impl sqlx::error::DatabaseError for TestDbError {
        fn message(&self) -> &str {
            self.message
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.code.into())
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    /// ERR-1: the cause holds typed fields only; free text never reaches it.
    #[test]
    fn the_cause_has_no_free_text() {
        let c = cause_of(&Error::Internal("lost 'Plan.txt' of Kati".into()));
        assert_eq!(c.kind, "internal");
        assert_eq!(format!("{c:?}").matches("Kati").count(), 0);
        let c = cause_of(&Error::Database(sqlx::Error::RowNotFound));
        assert_eq!(
            (c.kind, c.variant.as_deref()),
            ("database", Some("RowNotFound"))
        );
        let c = cause_of(&Error::Database(sqlx::Error::Protocol(
            "kati@example.com".into(),
        )));
        assert_eq!(c.variant.as_deref(), Some("Protocol"));
        assert!(!format!("{c:?}").contains("kati"));
        // A database error never logs a constraint or table name: on a tenant database the
        // tenant chose them.
        let c = cause_of(&Error::Database(sqlx::Error::Database(Box::new(
            TenantDbError,
        ))));
        assert_eq!((c.kind, c.sqlstate.as_deref()), ("database", Some("23505")));
        assert!(!format!("{c:?}").contains("kati"), "{c:?}");
        assert!(!format!("{c:?}").contains("hunter2"), "{c:?}");
        assert_eq!(
            super::identifier("nodes_pkey").as_deref(),
            Some("nodes_pkey")
        );
        assert_eq!(super::identifier("Kati Tamm"), None);
        assert_eq!(super::identifier("x\"y"), None);
        assert_eq!(super::identifier(""), None);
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
