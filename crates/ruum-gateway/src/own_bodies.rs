//! The bodies of requests that the gateway answers itself (card GW-2, review finding 1): browser
//! telemetry, the report origin, and the sign-in callback (card GATEWAY-3).
//!
//! These requests take no place of [`crate::sandbox::SandboxHold::open_request`]. Without limits
//! of their own, a client that starts a body and never ends it keeps its connection for as long as
//! it wants, and enough of them take the whole connection cap ([`crate::connections`]), so every
//! app of every tenant. So such a body has:
//!
//! - **a total time** from the request's arrival ([`Share::time`]), not only an idle time, which a byte now and then would
//!   start again: over it the read fails, the client gets `408` and its connection closes;
//! - **a place** until the gateway's answer is ready: of one client address
//!   ([`Share::per_address`]; for telemetry of one app, for a sign-in over all apps), of a tenant
//!   ([`Share::per_tenant`], telemetry and sign-ins only: the report origin knows no tenant yet) and
//!   in all ([`Share::global`]). Over
//!   a share: `503` with `Retry-After`, and the body is not read. The shares in all are together
//!   far below the connection cap;
//! - for a report **a size** ([`REPORT_BYTES`]), because the memory for a report is a multiple of
//!   it: the parts are copied and their JSON is parsed. Over it: `413`.
//!
//! Telemetry, report sessions, reports and sign-ins have a share each, so a flood of one stops no other. A
//! request without a body takes no place. The address is counted as [`crate::reports::address`]
//! finds it, as a hash that lives only as long as the request.

use crate::connections::Warning;
use crate::reports::{self, address};
use crate::sandbox::{Counter, Limits, Slot};
use crate::{pages, proxy};
use axum::body::{Body, HttpBody as _};
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use futures::StreamExt as _;
use ruum_core::TenantId;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Telemetry batches in all. `deploy/staging/tests/run.sh` reads this and the three numbers below: the
/// gateway's memory limit covers them.
pub const TELEMETRY_BODIES: usize = 128;
/// Requests for a report session in all.
pub const SESSION_BODIES: usize = 64;
/// Reports in all: few, because of the memory for each (see [`REPORT_BYTES`]).
pub const REPORT_BODIES: usize = 8;
/// Sign-in codes in all ([`crate::session::CALLBACK_PATH`]).
pub const SIGN_IN_BODIES: usize = 128;
/// The most bytes of a report. The report page sends only text: a description (5000 characters), a
/// few details and one choice per field. JSON made for it takes about 130 times its size once
/// parsed (one-entry objects in one another), so about 17 MiB for a report of this size
/// (`tests/report_memory.rs` measures it). [`reports::MAX_REPORT_BODY`] has room for a screenshot,
/// which the gateway still refuses: the card that stores screenshots first bounds the text parts
/// there, then raises this.
pub const REPORT_BYTES: usize = 128 * 1024;

/// The limits of one kind of body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    /// Bodies of one client address (IPv6: a `/64`).
    pub per_address: usize,
    /// Bodies of one tenant.
    pub per_tenant: usize,
    /// Bodies in all.
    pub global: usize,
    /// How long a body may take, from the time the gateway has the request's head to its end.
    pub time: Duration,
    /// The most bytes of a body, where the handler's own limit is too high.
    pub bytes: usize,
}

/// The limits of the bodies that the gateway reads for itself (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnBodyConfig {
    pub telemetry: Share,
    pub session: Share,
    pub report: Share,
    /// The code of a sign-in on its way to the callback (`crate::session::take_code`).
    pub sign_in: Share,
}

impl Default for OwnBodyConfig {
    fn default() -> Self {
        Self {
            telemetry: Share {
                per_address: 8,
                per_tenant: 32,
                global: TELEMETRY_BODIES,
                time: Duration::from_secs(20),
                bytes: usize::MAX,
            },
            session: Share {
                per_address: 8,
                per_tenant: usize::MAX,
                global: SESSION_BODIES,
                time: Duration::from_secs(20),
                bytes: usize::MAX,
            },
            report: Share {
                per_address: 2,
                per_tenant: usize::MAX,
                global: REPORT_BODIES,
                time: Duration::from_secs(20),
                bytes: REPORT_BYTES,
            },
            // About 1 KiB that comes with the head of its request, so a short time is enough. Any
            // host of a serving app takes it, before the access check, and without it nobody signs
            // in: so one address has few places over all apps, and a tenant half of them all (8
            // addresses fill it, and the other tenants still have the other half).
            sign_in: Share {
                per_address: 8,
                per_tenant: SIGN_IN_BODIES / 2,
                global: SIGN_IN_BODIES,
                time: Duration::from_secs(3),
                bytes: usize::MAX,
            },
        }
    }
}

/// A kind of body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Telemetry,
    Session,
    Report,
    SignIn,
}

impl Kind {
    /// The kind of a request to the report origin.
    pub(crate) fn of_report_origin(path: &str) -> Self {
        if path == "/.ruum-report/v1/session" {
            Kind::Session
        } else {
            Kind::Report
        }
    }
}

/// The open bodies of a gateway.
#[derive(Default)]
pub struct OwnBodies {
    pub config: OwnBodyConfig,
    telemetry: Arc<Counter>,
    session: Arc<Counter>,
    report: Arc<Counter>,
    sign_in: Arc<Counter>,
}

/// A request that was let in: its place, and why its body was cut, if it was.
pub(crate) struct Admitted {
    _place: Option<Slot>,
    cut: Arc<Cut>,
}

#[derive(Default)]
struct Cut {
    late: AtomicBool,
    large: AtomicBool,
}

impl Admitted {
    /// Whether the body did not end in time.
    pub(crate) fn late(&self) -> bool {
        self.cut.late.load(Ordering::SeqCst)
    }

    /// Whether the body was over [`Share::bytes`].
    pub(crate) fn large(&self) -> bool {
        self.cut.large.load(Ordering::SeqCst)
    }
}

impl OwnBodies {
    pub fn new(config: OwnBodyConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// Open bodies of every kind now (for tests).
    pub fn open(&self) -> usize {
        self.telemetry.total() + self.session.total() + self.report.total() + self.sign_in.total()
    }

    /// Lets `req` in: takes its place and bounds the time and the size of its body. `None` over a
    /// share. `app`: the tenant and the app of a request on an app origin. `arrived`: when the gateway got
    /// the request's head.
    pub(crate) fn admit(
        &self,
        kind: Kind,
        app: Option<(TenantId, Uuid)>,
        arrived: Instant,
        req: Request,
    ) -> Option<(Request, Admitted)> {
        let (counter, share) = match kind {
            Kind::Telemetry => (&self.telemetry, self.config.telemetry),
            Kind::Session => (&self.session, self.config.session),
            Kind::Report => (&self.report, self.config.report),
            Kind::SignIn => (&self.sign_in, self.config.sign_in),
        };
        let cut = Arc::<Cut>::default();
        if req.body().is_end_stream() {
            return Some((req, Admitted { _place: None, cut }));
        }
        let (tenant, app) = app.unwrap_or((TenantId(Uuid::nil()), Uuid::nil()));
        let limits = Limits {
            per_key: share.per_address,
            per_tenant: share.per_tenant,
            global: share.global,
        };
        // Not of one app: an address with bodies on many apps would stop the sign-in of all.
        let key = if kind == Kind::SignIn {
            address_key(TenantId(Uuid::nil()), Uuid::nil(), &req)
        } else {
            address_key(tenant, app, &req)
        };
        let place = counter.acquire(tenant, key, limits)?;
        let until = arrived + share.time;
        let req = req.map(|body| bounded(body, until, share.bytes, cut.clone()));
        let admitted = Admitted {
            _place: Some(place),
            cut,
        };
        Some((req, admitted))
    }
}

/// The key of a request's client address for an app (nil IDs: for no app in particular).
fn address_key(tenant: TenantId, app: Uuid, req: &Request) -> Uuid {
    let bucket = address::client(reports::peer_of(req), req.headers())
        .and_then(|(ip, _)| address::bucket_key(&[0; 32], tenant, ip, address::Prefix::Host));
    let mut h = blake3::Hasher::new();
    h.update(app.as_bytes());
    h.update(&bucket.unwrap_or_default());
    let mut key = [0; 16];
    key.copy_from_slice(&h.finalize().as_bytes()[..16]);
    Uuid::from_bytes(key)
}

/// `body`, which fails when it has not ended at `until` or is over `max` bytes (and notes that in
/// `cut`).
fn bounded(body: Body, until: Instant, max: usize, cut: Arc<Cut>) -> Body {
    Body::from_stream(futures::stream::try_unfold(
        (body.into_data_stream(), 0usize),
        move |(mut data, seen)| {
            let cut = cut.clone();
            async move {
                let chunk = match tokio::time::timeout_at(until, data.next()).await {
                    Err(_) => {
                        cut.late.store(true, Ordering::SeqCst);
                        return Err(std::io::Error::other("the body took too long"));
                    }
                    Ok(None) => return Ok(None),
                    Ok(Some(chunk)) => chunk.map_err(std::io::Error::other)?,
                };
                let seen = seen + chunk.len();
                if seen > max {
                    cut.large.store(true, Ordering::SeqCst);
                    // The rest is read and thrown away, within the time and up to the largest
                    // report, so the client gets the answer and not a broken connection.
                    let mut seen = seen;
                    while let Ok(Some(Ok(more))) = tokio::time::timeout_at(until, data.next()).await
                    {
                        seen += more.len();
                        if seen > reports::MAX_REPORT_BODY {
                            break;
                        }
                    }
                    return Err(std::io::Error::other("the body is over the limit"));
                }
                Ok(Some((chunk, (data, seen))))
            }
        },
    ))
}

/// Logs a body over a share.
pub(crate) fn log_refused(kind: Kind) {
    static WARNING: Warning = Warning::new();
    if let Some(more) = WARNING.due() {
        tracing::warn!(
            target: "ruum::gateway",
            kind = ?kind,
            more,
            "the share of open bodies of an address, a tenant or the gateway is full"
        );
    }
}

/// The report origin's answer to a body over a share.
pub(crate) fn report_busy() -> Response {
    let mut r = report_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "Too many requests are open. Try again in a moment.",
    );
    r.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(pages::RETRY_AFTER_SECS),
    );
    r
}

/// The report origin's answer to a report over [`REPORT_BYTES`].
pub(crate) fn report_large() -> Response {
    report_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        "The report is too large. Screenshots and drawings are not stored yet.",
    )
}

/// The report origin's answer to a body that took too long.
pub(crate) fn report_late() -> Response {
    report_error(
        StatusCode::REQUEST_TIMEOUT,
        "request_timeout",
        "The request took too long.",
    )
}

/// An error in the form of the report origin's other answers.
fn report_error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({ "error": { "code": code, "message": message } });
    let mut r = Response::new(Body::from(body.to_string()));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    proxy::security_headers(h, proxy::Frame::Live, "");
    r
}
