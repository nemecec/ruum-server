//! Restore points and snapshot restores.
use super::database_write;
use crate::auth::{JsonBody, QueryParams, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::path_id;
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use ruum_core::PageRequest;
use ruum_core::databases::backups::{CreatePoint, RestoreRequest};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/databases/{node_id}/restore-points",
            get(list_database_restore_points).post(create_database_restore_point),
        )
        .route("/v1/databases/{node_id}/restore", post(restore_database))
}

async fn list_database_restore_points(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    QueryParams(page): QueryParams<PageRequest>,
) -> ApiResult<Json<Value>> {
    let p = state
        .services
        .databases
        .list_restore_points(&ctx, path_id(node)?, page)
        .await?;
    Ok(Json(
        json!({"items": p.items, "next_cursor": p.next_cursor, "window": null}),
    ))
}

async fn create_database_restore_point(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(req): JsonBody<CreatePoint>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let w = state
        .services
        .databases
        .create_restore_point(&ctx, path_id(node)?, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"restore_point": w.value, "change": w.change})),
    ))
}

async fn restore_database(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(req): JsonBody<RestoreRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let w = state
        .services
        .databases
        .restore_database(&ctx, path_id(node)?, req, &state.config.public_url)
        .await?;
    Ok((StatusCode::ACCEPTED, database_write(&w)?))
}
