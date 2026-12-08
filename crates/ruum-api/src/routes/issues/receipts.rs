//! Card X-2: `createIssueRevealRequest`, `resolveIssueReceipt`, `decideIssueReveal`.

use crate::auth::{JsonBody, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, StatusCode};
use axum::routing::post;
use ruum_core::issues::{CreateRevealRequest, DecideIssueReveal, ResolveReceipt};
use serde_json::Value;
use uuid::Uuid;

const NO_STORE: [(HeaderName, &str); 1] = [(CACHE_CONTROL, "no-store")];

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/issues/{node_id}/reveal-requests",
            post(create_issue_reveal_request),
        )
        .route("/v1/issue-receipts/resolve", post(resolve_issue_receipt))
        .route("/v1/issue-receipts/decision", post(decide_issue_reveal))
}

/// Ask the reporter to reveal fields of their report.
/// `POST /v1/issues/{node_id}/reveal-requests` (operationId `createIssueRevealRequest`).
pub async fn create_issue_reveal_request(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(b): JsonBody<CreateRevealRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = path_id(node)?;
    let s = &state.services;
    let req = s.issues.create_reveal_request(s, &ctx, id, b).await?;
    Ok((StatusCode::CREATED, Json(to_json(&req)?)))
}

/// Read a report's receipt (for the reporter).
/// `POST /v1/issue-receipts/resolve` (operationId `resolveIssueReceipt`). Public; rate limited
/// per client IP (`limits.rs`). Returns `Cache-Control: no-store`.
pub async fn resolve_issue_receipt(
    State(state): State<AppState>,
    JsonBody(b): JsonBody<ResolveReceipt>,
) -> ApiResult<([(HeaderName, &'static str); 1], Json<Value>)> {
    let receipt = state.services.issues.resolve_receipt(&b.token).await?;
    Ok((NO_STORE, Json(to_json(&receipt)?)))
}

/// The reporter allows or refuses fields (and may "allow after all" while the raw copy exists).
/// `POST /v1/issue-receipts/decision` (operationId `decideIssueReveal`). Public; rate limited per
/// client IP (`limits.rs`). Returns `Cache-Control: no-store`.
pub async fn decide_issue_reveal(
    State(state): State<AppState>,
    JsonBody(b): JsonBody<DecideIssueReveal>,
) -> ApiResult<([(HeaderName, &'static str); 1], Json<Value>)> {
    let receipt = state
        .services
        .issues
        .decide_reveal(&state.services, b)
        .await?;
    Ok((NO_STORE, Json(to_json(&receipt)?)))
}
