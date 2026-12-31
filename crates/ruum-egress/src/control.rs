//! The control listener: network registrations and the byte counters (crate README). App
//! networks never reach it: a Unix socket, a loopback address while the proxy listens on a
//! specific other address (`config` checks this at start), or a TLS port that only a client
//! with a certificate of the control authority passes ([`crate::tls`]).

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use sha2::{Digest, Sha256};

use crate::api::{
    ApiError, ApiErrorBody, NETWORKS_PATH, NetworkRegistration, ProxyStatus, STATUS_PATH,
    USAGE_BATCHES_PATH, USAGE_PATH, UsageBatchRequest,
};
use crate::credential::digest_matches;
use crate::policy::{EgressPolicy, RegisterError};
use crate::usage::Usage;

/// The control token. Its value is never printed: `Debug` shows a marker only, and only the
/// SHA-256 of it is kept.
#[derive(Clone)]
pub struct ControlToken {
    digest: [u8; 32],
}

impl std::fmt::Debug for ControlToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ControlToken(<redacted>)")
    }
}

impl ControlToken {
    /// The shortest token the proxy accepts, in bytes.
    pub const MIN_LEN: usize = 32;

    pub fn new(value: &str) -> Result<ControlToken, String> {
        if value.len() < Self::MIN_LEN {
            return Err(format!(
                "the control token is shorter than {} bytes",
                Self::MIN_LEN
            ));
        }
        Ok(ControlToken {
            digest: Sha256::digest(value.as_bytes()).into(),
        })
    }

    /// Constant time: both sides are hashed to the same length, then every byte is compared.
    pub fn matches(&self, given: &[u8]) -> bool {
        digest_matches(given, &self.digest)
    }
}

#[derive(Clone)]
pub struct ControlState {
    pub policy: Arc<dyn EgressPolicy>,
    pub usage: Arc<Usage>,
    pub token: ControlToken,
    /// New at each start ([`ProxyStatus::instance`]).
    pub instance: uuid::Uuid,
    /// The TLS control listener serves pods, whose addresses go from one to the next: every
    /// registration needs a credential and a lease, and every removal names its tenant.
    pub pods: bool,
    pub stop: Arc<crate::proxy::Stopping>,
}

/// The query of `DELETE /v1/networks/{id}`.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    /// Remove the registration only when it is this tenant's (backlog S-102).
    tenant: Option<uuid::Uuid>,
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = ApiError {
        error: ApiErrorBody {
            code: code.to_string(),
            message: message.into(),
            hint: None,
        },
    };
    (status, Json(body)).into_response()
}

async fn auth(
    State(s): State<ControlState>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> Response {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "));
    match given {
        Some(t) if s.token.matches(t) => next.run(req).await,
        _ => error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "a valid control token is required",
        ),
    }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

async fn put_network(
    State(s): State<ControlState>,
    Path(id): Path<String>,
    body: Result<Json<NetworkRegistration>, JsonRejection>,
) -> Response {
    if !valid_id(&id) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the network id is 1 to 128 characters of A-Z a-z 0-9 _ . -",
        );
    }
    let reg = match body {
        Ok(Json(r)) => r,
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request", e.body_text()),
    };
    if s.pods && (reg.credential_sha256.is_none() || reg.lease_secs.is_none()) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "a registration on this listener needs credential_sha256 and lease_secs",
        );
    }
    match s.policy.register(&id, &reg) {
        Ok(()) => {
            tracing::info!(
                network = %id,
                subnet = %reg.subnet,
                tenant = %reg.identity.tenant,
                app = %reg.identity.app,
                deployment = %reg.identity.deployment,
                environment = reg.identity.environment.as_str(),
                allow = reg.allow.as_ref().map_or(-1, |a| a.len() as i64),
                "egress network registered"
            );
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e @ RegisterError::Invalid(_)) => {
            error(StatusCode::BAD_REQUEST, "invalid_request", e.to_string())
        }
        Err(e @ RegisterError::Overlap(_)) => {
            error(StatusCode::CONFLICT, "subnet_overlap", e.to_string())
        }
        Err(e @ RegisterError::TooMany(_)) => {
            error(StatusCode::CONFLICT, "too_many_networks", e.to_string())
        }
        Err(e @ RegisterError::WrongTenant(_)) => wrong_tenant(&id, &e),
    }
}

fn wrong_tenant(id: &str, e: &RegisterError) -> Response {
    tracing::warn!(target: "ruum::security", network = %id, "a control request for a network of another tenant was refused");
    error(StatusCode::FORBIDDEN, "wrong_tenant", e.to_string())
}

async fn delete_network(
    State(s): State<ControlState>,
    Path(id): Path<String>,
    query: Result<Query<Removal>, QueryRejection>,
) -> Response {
    if !valid_id(&id) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the network id is 1 to 128 characters of A-Z a-z 0-9 _ . -",
        );
    }
    let tenant = match query {
        Ok(Query(q)) => q.tenant,
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request", e.body_text()),
    };
    if s.pods && tenant.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "a removal on this listener names the tenant",
        );
    }
    if let Err(e) = s.policy.unregister(&id, tenant) {
        return wrong_tenant(&id, &e);
    }
    tracing::info!(network = %id, "egress network removed");
    StatusCode::NO_CONTENT.into_response()
}

async fn get_usage(State(s): State<ControlState>) -> Response {
    Json(s.usage.drain()).into_response()
}

async fn next_usage_batch(
    State(s): State<ControlState>,
    body: Result<Json<UsageBatchRequest>, JsonRejection>,
) -> Response {
    match body {
        Ok(Json(r)) => Json(s.usage.next_batch(r.stored)).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, "invalid_request", e.body_text()),
    }
}

async fn get_status(State(s): State<ControlState>) -> Response {
    Json(ProxyStatus {
        instance: s.instance,
        networks: s.policy.registered(),
        stopping: s.stop.is_stopping(),
    })
    .into_response()
}

/// The control API.
pub fn router(state: ControlState) -> Router {
    Router::new()
        .route(
            &format!("{NETWORKS_PATH}/{{id}}"),
            put(put_network).delete(delete_network),
        )
        .route(USAGE_PATH, get(get_usage))
        .route(USAGE_BATCHES_PATH, post(next_usage_batch))
        .route(STATUS_PATH, get(get_status))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "not_found", "no such control path") })
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}
