//! Card W-5: `listAppDomains`, `addAppDomain`, `removeAppDomain`.
//!
//! The rules live in `ruum_core::apps::domains`; these handlers parse the request and render the
//! JSON of `contracts/openapi.yaml`.

use crate::auth::{JsonBody, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use ruum_core::apps::domains::AddAppDomain;
use ruum_core::{ApiError, Error, ErrorCode, NodeId};
use serde_json::Value;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/apps/{node_id}/domains",
            get(list_app_domains).post(add_app_domain),
        )
        .route(
            "/v1/apps/{node_id}/domains/{domain_id}",
            delete(remove_app_domain),
        )
}

/// Lists the default address and custom domains of an app. `GET /v1/apps/{node_id}/domains`
/// (operationId `listAppDomains`).
pub async fn list_app_domains(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let id = path_id(node)?;
    let list = state.services.apps.list_app_domains(&ctx, id).await?;
    Ok(Json(to_json(&list)?))
}

/// Adds a custom domain to an app. `POST /v1/apps/{node_id}/domains` (operationId `addAppDomain`).
pub async fn add_app_domain(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(body): JsonBody<AddAppDomain>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = path_id(node)?;
    let domain = state.services.apps.add_app_domain(&ctx, id, body).await?;
    Ok((StatusCode::CREATED, Json(to_json(&domain)?)))
}

/// Removes a custom domain from an app. `DELETE /v1/apps/{node_id}/domains/{domain_id}`
/// (operationId `removeAppDomain`).
pub async fn remove_app_domain(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> ApiResult<StatusCode> {
    let (node, domain_id) = ids.map(|Path(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad path: {e}"))
                .with_hint("IDs are UUIDs"),
        )
    })?;
    state
        .services
        .apps
        .remove_app_domain(&ctx, NodeId(node), domain_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
