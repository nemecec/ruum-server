//! Card B-3a (area `apis`): `listAppApiKeys`, `createAppApiKey`, `revokeAppApiKey`.
//!
//! The rules are in `ruum_core::apps::apis`; these handlers parse the request and render the JSON
//! of `contracts/openapi.yaml`. `createAppApiKey` returns `Cache-Control: no-store` because its
//! response carries the one-time partner secret.

use crate::auth::{JsonBody, Paging, QueryParams, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, StatusCode};
use axum::routing::{delete, get};
use ruum_core::apps::apis::CreateAppApiKey;
use ruum_core::{ApiError, Error, ErrorCode, NodeId};
use serde_json::Value;
use uuid::Uuid;

const NO_STORE: [(HeaderName, &str); 1] = [(CACHE_CONTROL, "no-store")];

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/apps/{node_id}/api-keys",
            get(list_app_api_keys).post(create_app_api_key),
        )
        .route(
            "/v1/apps/{node_id}/api-keys/{api_key_id}",
            delete(revoke_app_api_key),
        )
}

/// Lists the partner API keys of an app. `GET /v1/apps/{node_id}/api-keys` (operationId
/// `listAppApiKeys`). Never returns a secret or hash.
pub async fn list_app_api_keys(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    QueryParams(paging): QueryParams<Paging>,
) -> ApiResult<Json<Value>> {
    let id = path_id(node)?;
    let page = paging.page()?;
    let p = state
        .services
        .apps
        .list_app_api_keys(&ctx, id, page)
        .await?;
    Ok(Json(to_json(&p)?))
}

/// Creates a partner API key for an external API of the live manifest.
/// `POST /v1/apps/{node_id}/api-keys` (operationId `createAppApiKey`). Users only; shown once.
pub async fn create_app_api_key(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(body): JsonBody<CreateAppApiKey>,
) -> ApiResult<(StatusCode, [(HeaderName, &'static str); 1], Json<Value>)> {
    let id = path_id(node)?;
    let w = state
        .services
        .apps
        .create_app_api_key(&ctx, id, body)
        .await?;
    Ok((StatusCode::CREATED, NO_STORE, Json(to_json(&w.value)?)))
}

/// Revokes a partner API key. `DELETE /v1/apps/{node_id}/api-keys/{api_key_id}` (operationId
/// `revokeAppApiKey`).
pub async fn revoke_app_api_key(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> ApiResult<StatusCode> {
    let (node, key_id) = ids.map(|Path(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad path: {e}"))
                .with_hint("IDs are UUIDs"),
        )
    })?;
    state
        .services
        .apps
        .revoke_app_api_key(&ctx, NodeId(node), key_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
