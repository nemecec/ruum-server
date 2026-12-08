//! Public projects (card V-1a, design 9.9, `docs/STEP3.md` area 7):
//! `getProjectPublication` (`GET /v1/projects/{node_id}/publication`) and
//! `updateProjectPublication` (`PUT /v1/projects/{node_id}/publication`).

use crate::auth::{JsonBody, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{if_match, path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::header::ETAG;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ruum_core::publication::{ProjectPublication, UpdatePublicationRequest};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/v1/projects/{node_id}/publication",
        get(get_project_publication).put(update_project_publication),
    )
}

fn with_etag(publication: &ProjectPublication, revision: i64) -> ApiResult<Response> {
    let mut res = Json(to_json(publication)?).into_response();
    let etag = format!("\"{revision}\"");
    if let Ok(v) = HeaderValue::from_str(&etag) {
        res.headers_mut().insert(ETAG, v);
    }
    Ok(res)
}

/// Read what of a project is public. `GET /v1/projects/{node_id}/publication`
/// (operationId `getProjectPublication`).
pub async fn get_project_publication(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
) -> ApiResult<Response> {
    let id = path_id(node)?;
    let (publication, revision) = state.services.publications.get(&ctx, id).await?;
    with_etag(&publication, revision)
}

/// Make chosen childless items of a project public. `PUT /v1/projects/{node_id}/publication`
/// (operationId `updateProjectPublication`).
pub async fn update_project_publication(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<UpdatePublicationRequest>,
) -> ApiResult<Response> {
    let id = path_id(node)?;
    let (publication, revision) = state
        .services
        .publications
        .update(&ctx, id, body, if_match(&headers)?)
        .await?;
    with_etag(&publication, revision)
}
