//! Card W-4: `listAppSecrets`, `setAppSecret`, `rotateAppSecret`, `deleteAppSecret`. The rules
//! are in `ruum_core::apps::secrets`; these handlers parse the request and render the JSON of
//! `contracts/openapi.yaml`. No answer holds a value: the list and the rotation answer names
//! and state, the writes answer `204`. The body of `setAppSecret` is read as JSON and checked
//! by hand, so no error message quotes it (`SetSecretInput::parse`).

use crate::auth::{JsonBody, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use ruum_core::apps::secrets::SetSecretInput;
use ruum_core::{ApiError, Error, ErrorCode, NodeId};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/apps/{node_id}/secrets", get(list_app_secrets))
        .route(
            "/v1/apps/{node_id}/secrets/{secret_name}",
            put(set_app_secret).delete(delete_app_secret),
        )
        .route(
            "/v1/apps/{node_id}/secrets/{secret_name}/rotate",
            post(rotate_app_secret),
        )
}

/// The app ID and the secret name of the path. A bad ID is `400`; the name is checked by the
/// core (a name outside the rule is `404`).
fn secret_path(p: Result<Path<(Uuid, String)>, PathRejection>) -> Result<(NodeId, String), Error> {
    p.map(|Path((node, name))| (NodeId(node), name))
        .map_err(|_| {
            Error::Api(
                ApiError::new(ErrorCode::BadRequest, "bad path")
                    .with_hint("the app ID is a UUID, the secret name as in app.yaml"),
            )
        })
}

/// The secrets of an app, names and state. `GET /v1/apps/{node_id}/secrets` (operationId
/// `listAppSecrets`).
pub async fn list_app_secrets(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let id = path_id(node)?;
    let items = state.services.apps.list_app_secrets(&ctx, id).await?;
    Ok(Json(json!({ "items": to_json(&items)? })))
}

/// Enter a value, or change the preview flag. `PUT /v1/apps/{node_id}/secrets/{secret_name}`
/// (operationId `setAppSecret`).
pub async fn set_app_secret(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Result<Path<(Uuid, String)>, PathRejection>,
    JsonBody(body): JsonBody<Value>,
) -> ApiResult<StatusCode> {
    let (app, name) = secret_path(path)?;
    let input = SetSecretInput::parse(body)?;
    state
        .services
        .apps
        .set_app_secret(&ctx, app, &name, input)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Delete every value of a secret. `DELETE /v1/apps/{node_id}/secrets/{secret_name}`
/// (operationId `deleteAppSecret`).
pub async fn delete_app_secret(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Result<Path<(Uuid, String)>, PathRejection>,
) -> ApiResult<StatusCode> {
    let (app, name) = secret_path(path)?;
    state
        .services
        .apps
        .delete_app_secret(&ctx, app, &name)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Rotate a generated secret now. `POST /v1/apps/{node_id}/secrets/{secret_name}/rotate`
/// (operationId `rotateAppSecret`).
pub async fn rotate_app_secret(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Result<Path<(Uuid, String)>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let (app, name) = secret_path(path)?;
    let view = state
        .services
        .apps
        .rotate_app_secret(&ctx, app, &name)
        .await?;
    Ok(Json(to_json(&view)?))
}
