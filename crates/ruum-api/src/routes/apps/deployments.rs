//! Card W-2s (W-2 static and the static part of W-3a): `createAppDeployment` (previews),
//! `getAppDeploymentChanges` (publish change summary, backlog S-107), and `publishAppDeployment`
//! (publish and rollback). The rules are in `ruum_core::apps::{deployments, changes}`.

use crate::auth::{JsonBody, RequestContext};
use crate::error::ApiResult;
use crate::routes::changes::bad_query;
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Json, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use ruum_core::apps::deployments::{CreateDeployment, PublishDeployment, Published};
use ruum_core::apps::store::Environment;
use ruum_core::{ApiError, Error, ErrorCode, NodeId};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/apps/{node_id}/deployments",
            post(create_app_deployment),
        )
        .route(
            "/v1/apps/{node_id}/deployments/{deployment_id}/changes",
            get(get_app_deployment_changes),
        )
        .route(
            "/v1/apps/{node_id}/deployments/{deployment_id}/publish",
            post(publish_app_deployment),
        )
}

/// The query parameters of `getAppDeploymentChanges`.
#[derive(Debug, Default, Deserialize)]
pub struct DeploymentChangesParams {
    #[serde(default)]
    pub skip_migrations: bool,
}

/// What publishing this deployment would change against the live deployment.
/// `GET /v1/apps/{node_id}/deployments/{deployment_id}/changes`
/// (operationId `getAppDeploymentChanges`).
pub async fn get_app_deployment_changes(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
    params: Result<Query<DeploymentChangesParams>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let Query(params) = params.map_err(bad_query)?;
    let (node, deployment) = ids.map(|Path(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad path: {e}"))
                .with_hint("IDs are UUIDs"),
        )
    })?;
    let summary = state
        .services
        .apps
        .publish_changes(&ctx, NodeId(node), deployment, params.skip_migrations)
        .await?;
    Ok(Json(to_json(&summary)?))
}

/// Deploy an archive as a preview. `POST /v1/apps/{node_id}/deployments` (operationId
/// `createAppDeployment`): `202` with the deployment; the cheap stages answer directly.
pub async fn create_app_deployment(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(b): JsonBody<CreateDeployment>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let id = path_id(node)?;
    // A space over its usage cap starts no preview (card I-8).
    let usage = &state.services.usage;
    usage.check_cap(ctx.tenant, Environment::Preview)?;
    let d = state.services.apps.create_deployment(&ctx, id, b).await?;
    Ok((StatusCode::ACCEPTED, Json(to_json(&d)?)))
}

/// Make a deployment live (publish or roll back). `POST
/// /v1/apps/{node_id}/deployments/{deployment_id}/publish` (operationId
/// `publishAppDeployment`): `200` with the live deployment for a person, `202` with a pending
/// approval for an agent. The body is optional.
pub async fn publish_app_deployment(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (node, deployment) = ids.map(|Path(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad path: {e}"))
                .with_hint("IDs are UUIDs"),
        )
    })?;
    let req: PublishDeployment = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PublishDeployment::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| {
            Error::Api(
                ApiError::new(
                    ErrorCode::ValidationFailed,
                    format!("the body is not a PublishAppDeploymentRequest: {e}"),
                )
                .with_hint("send {} or {\"force\": true}"),
            )
        })?
    };
    let usage = &state.services.usage;
    usage.check_cap(ctx.tenant, Environment::Live)?;
    let public_url = state.config.public_url.clone();
    match state
        .services
        .apps
        .publish_deployment(&ctx, NodeId(node), deployment, req, &public_url)
        .await?
    {
        Published::Live(d) => Ok((StatusCode::OK, Json(to_json(&d)?))),
        Published::ApprovalRequired(v) => Ok((StatusCode::ACCEPTED, Json(v))),
    }
}
