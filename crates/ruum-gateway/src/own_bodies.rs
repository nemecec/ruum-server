//! The bodies of requests that the gateway answers itself (card GW-2, review finding 1): browser
//! telemetry and the report origin.
//!
//! These requests take no place of [`crate::sandbox::SandboxHold::open_request`]. Without limits
//! of their own, a client that starts a body and never ends it keeps its connection for as long as
//! it wants, and enough of them take the whole connection cap ([`crate::connections`]), so every
//! app of every tenant. So such a body has:
//!
//! - **a total time** ([`Share::time`]), not only an idle time, which a byte now and then would
//!   start again: over it the read fails, the client gets `408` and its connection closes;
//! - **a place** until the gateway's answer is ready: of one client address
//!   ([`Share::per_address`]; for telemetry of one app), of a tenant ([`Share::per_tenant`],
//!   telemetry only: the report origin knows no tenant yet) and in all ([`Share::global`]). Over
//!   a share: `503` with `Retry-After`, and the body is not read. The shares in all are together
//!   far below the connection cap.
//!
//! Telemetry, report sessions and reports have a share each, so a flood of one stops no other. A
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

/// Telemetry batches in all. `deploy/staging/tests/run.sh` reads this and the two numbers below: the
/// gateway's memory limit covers them.
pub const TELEMETRY_BODIES: usize = 128;
/// Requests for a report session in all.
pub const SESSION_BODIES: usize = 64;
/// Reports in all: few, because the gateway holds each whole (5 MiB, twice for a moment).
pub const REPORT_BODIES: usize = 8;

/// The limits of one kind of body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    /// Bodies of one client address (IPv6: a `/64`).
    pub per_address: usize,
    /// Bodies of one tenant.
    pub per_tenant: usize,
    /// Bodies in all.
    pub global: usize,
    /// How long a body may take from the request's head to its end.
    pub time: Duration,
}

/// The limits of the bodies that the gateway reads for itself (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnBodyConfig {
    pub telemetry: Share,
    pub session: Share,
    pub report: Share,
}

impl Default for OwnBodyConfig {
    fn default() -> Self {
        Self {
            telemetry: Share {
                per_address: 8,
                per_tenant: 32,
                global: TELEMETRY_BODIES,
                time: Duration::from_secs(20),
            },
            session: Share {
                per_address: 8,
                per_tenant: usize::MAX,
                global: SESSION_BODIES,
                time: Duration::from_secs(20),
            },
            // 5 MiB within 90 s: about 0.5 Mbit/s.
            report: Share {
                per_address: 2,
                per_tenant: usize::MAX,
                global: REPORT_BODIES,
                time: Duration::from_secs(90),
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
}

/// A request that was let in: its place, and whether its body took too long.
pub(crate) struct Admitted {
    _place: Option<Slot>,
    late: Arc<AtomicBool>,
}

impl Admitted {
    /// Whether the body did not end in time.
    pub(crate) fn late(&self) -> bool {
        self.late.load(Ordering::SeqCst)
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
        self.telemetry.total() + self.session.total() + self.report.total()
    }

    /// Lets `req` in: takes its place and bounds the time of its body. `None` over a share. `app`:
    /// the tenant and the app of a telemetry batch.
    pub(crate) fn admit(
        &self,
        kind: Kind,
        app: Option<(TenantId, Uuid)>,
        req: Request,
    ) -> Option<(Request, Admitted)> {
        let (counter, share) = match kind {
            Kind::Telemetry => (&self.telemetry, self.config.telemetry),
            Kind::Session => (&self.session, self.config.session),
            Kind::Report => (&self.report, self.config.report),
        };
        let late = Arc::new(AtomicBool::new(false));
        if req.body().is_end_stream() {
            return Some((req, Admitted { _place: None, late }));
        }
        let (tenant, app) = app.unwrap_or((TenantId(Uuid::nil()), Uuid::nil()));
        let limits = Limits {
            per_key: share.per_address,
            per_tenant: share.per_tenant,
            global: share.global,
        };
        let place = counter.acquire(tenant, address_key(tenant, app, &req), limits)?;
        let until = Instant::now() + share.time;
        let req = req.map(|body| timed(body, until, late.clone()));
        let admitted = Admitted {
            _place: Some(place),
            late,
        };
        Some((req, admitted))
    }
}

/// The key of a request's client address for an app (the nil ID: the report origin).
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

/// `body`, which fails when it has not ended at `until` (and notes that in `late`).
fn timed(body: Body, until: Instant, late: Arc<AtomicBool>) -> Body {
    Body::from_stream(futures::stream::try_unfold(
        body.into_data_stream(),
        move |mut data| {
            let late = late.clone();
            async move {
                match tokio::time::timeout_at(until, data.next()).await {
                    Err(_) => {
                        late.store(true, Ordering::SeqCst);
                        Err(std::io::Error::other("the body took too long"))
                    }
                    Ok(None) => Ok(None),
                    Ok(Some(chunk)) => Ok(Some((chunk.map_err(std::io::Error::other)?, data))),
                }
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
