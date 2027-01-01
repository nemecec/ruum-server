//! Card R-6d1 (area `events`): `listAppEventSubscriptions`, `listAppEventDeliveries`,
//! `redeliverAppEvents`, `replayAppEvents`, `discardAppEvents`.
//!
//! The rules are in `ruum_core::apps::events::resend`; these handlers parse the request and render the
//! JSON of `contracts/openapi.yaml`. No answer has the content of an event.

use crate::auth::{JsonBody, Paging, QueryParams, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::routing::{get, post};
use ruum_core::apps::events::resend::{AppEventSelection, ListedState, ReplayAppEvents};
use ruum_core::{ApiError, Error, ErrorCode, NodeId};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    let one = "/v1/apps/{node_id}/event-subscriptions/{subscription_id}";
    Router::new()
        .route(
            "/v1/apps/{node_id}/event-subscriptions",
            get(list_app_event_subscriptions),
        )
        .route(&format!("{one}/deliveries"), get(list_app_event_deliveries))
        .route(&format!("{one}/redeliver"), post(redeliver_app_events))
        .route(&format!("{one}/replay"), post(replay_app_events))
        .route(&format!("{one}/discard"), post(discard_app_events))
}

/// The query of `listAppEventDeliveries`.
#[derive(Debug, Deserialize)]
pub struct DeliveriesQuery {
    pub state: Option<ListedState>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

type Ids = Result<Path<(Uuid, Uuid)>, PathRejection>;

/// The app and the subscription of the path.
fn ids(path: Ids) -> Result<(NodeId, Uuid), Error> {
    let (app, subscription) = path.map(|Path(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad path: {e}"))
                .with_hint("IDs are UUIDs"),
        )
    })?;
    Ok((NodeId(app), subscription))
}

/// `GET /v1/apps/{node_id}/event-subscriptions` (operationId `listAppEventSubscriptions`).
pub async fn list_app_event_subscriptions(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    QueryParams(paging): QueryParams<Paging>,
) -> ApiResult<Json<Value>> {
    let app = path_id(node)?;
    let apps = &state.services.apps;
    let page = paging.page()?;
    let p = apps.list_app_event_subscriptions(&ctx, app, page).await?;
    Ok(Json(to_json(&p)?))
}

/// `GET /v1/apps/{node_id}/event-subscriptions/{subscription_id}/deliveries` (operationId
/// `listAppEventDeliveries`).
pub async fn list_app_event_deliveries(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Ids,
    QueryParams(q): QueryParams<DeliveriesQuery>,
) -> ApiResult<Json<Value>> {
    let (app, subscription) = ids(path)?;
    let paging = Paging {
        cursor: q.cursor,
        limit: q.limit,
    };
    let apps = &state.services.apps;
    let p = apps
        .list_app_event_deliveries(&ctx, app, subscription, q.state, paging.page()?)
        .await?;
    Ok(Json(to_json(&p)?))
}

/// `POST /v1/apps/{node_id}/event-subscriptions/{subscription_id}/redeliver` (operationId
/// `redeliverAppEvents`). Users only.
pub async fn redeliver_app_events(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Ids,
    JsonBody(body): JsonBody<AppEventSelection>,
) -> ApiResult<Json<Value>> {
    let (app, subscription) = ids(path)?;
    let apps = &state.services.apps;
    let done = apps
        .redeliver_app_events(&ctx, app, subscription, body)
        .await?;
    Ok(Json(to_json(&done)?))
}

/// `POST /v1/apps/{node_id}/event-subscriptions/{subscription_id}/replay` (operationId
/// `replayAppEvents`). Users only.
pub async fn replay_app_events(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Ids,
    JsonBody(body): JsonBody<ReplayAppEvents>,
) -> ApiResult<Json<Value>> {
    let (app, subscription) = ids(path)?;
    let apps = &state.services.apps;
    let done = apps
        .replay_app_events(&ctx, app, subscription, body)
        .await?;
    Ok(Json(to_json(&done)?))
}

/// `POST /v1/apps/{node_id}/event-subscriptions/{subscription_id}/discard` (operationId
/// `discardAppEvents`). Users only.
pub async fn discard_app_events(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    path: Ids,
    JsonBody(body): JsonBody<AppEventSelection>,
) -> ApiResult<Json<Value>> {
    let (app, subscription) = ids(path)?;
    let apps = &state.services.apps;
    let done = apps
        .discard_app_events(&ctx, app, subscription, body)
        .await?;
    Ok(Json(to_json(&done)?))
}
