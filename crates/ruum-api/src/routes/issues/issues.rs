//! Card X-1: `listIssues`, `createIssue`, `getIssue`, `updateIssue`, `listIssueEvents`.

use crate::auth::{JsonBody, Paging, QueryParams, RequestContext};
use crate::error::ApiResult;
use crate::routes::nodes::{if_match, path_id, to_json};
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Json, Path, State};
use axum::http::header::ETAG;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ruum_core::identity::idempotency::single_write;
use ruum_core::issues::{
    CreateIssue, Issue, IssueFilter, IssueSort, IssueSource, IssueStatus, ListIssues, UpdateIssue,
};
use ruum_core::journal::Written;
use ruum_core::{ApiError, Error, ErrorCode, NodeId};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/issues", get(list_issues).post(create_issue))
        .route("/v1/issues/{node_id}", get(get_issue).patch(update_issue))
        .route("/v1/issues/{node_id}/events", get(list_issue_events))
}

fn invalid(message: &str, field: &str) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message).with_hint(field))
}

/// `{ "issue": ..., "change": ... }` (`IssueWrite`).
fn issue_write(w: &Written<Issue>) -> Result<Json<Value>, Error> {
    Ok(Json(
        json!({ "issue": to_json(&w.value)?, "change": to_json(&w.change)? }),
    ))
}

/// The query of `listIssues`. Not flattened: a flattened query reads every value as a string.
#[derive(Debug, Deserialize)]
pub struct ListIssuesQuery {
    pub within: Option<Uuid>,
    pub app_id: Option<Uuid>,
    pub status: Option<String>,
    pub source: Option<String>,
    pub assignee: Option<Uuid>,
    pub sort: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// The issues the caller can see. `GET /v1/issues` (operationId `listIssues`).
pub async fn list_issues(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    QueryParams(q): QueryParams<ListIssuesQuery>,
) -> ApiResult<Json<Value>> {
    let status = match q.status.as_deref() {
        None => None,
        Some(s) => Some(IssueStatus::parse(s).ok_or_else(|| {
            invalid("status is open, in_progress, closed or regressed", "status")
        })?),
    };
    let source =
        match q.source.as_deref() {
            None => None,
            Some(s) => Some(IssueSource::parse(s).ok_or_else(|| {
                invalid("source is person, agent, monitoring or report", "source")
            })?),
        };
    let sort = match q.sort.as_deref() {
        None => IssueSort::default(),
        Some(s) => IssueSort::parse(s)
            .ok_or_else(|| invalid("sort is updated, last_seen, count or users", "sort"))?,
    };
    let page = Paging {
        cursor: q.cursor,
        limit: q.limit,
    }
    .page()?;
    let s = &state.services;
    let p = s
        .issues
        .list(
            s,
            &ctx,
            ListIssues {
                within: q.within.map(NodeId),
                filter: IssueFilter {
                    app: q.app_id.map(NodeId),
                    status,
                    source,
                    assignee: q.assignee,
                },
                sort,
                page,
            },
        )
        .await?;
    Ok(Json(to_json(&p)?))
}

/// File an issue. `POST /v1/issues` (operationId `createIssue`).
pub async fn create_issue(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    JsonBody(b): JsonBody<CreateIssue>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let s = &state.services;
    let w = single_write(s.issues.create(s, &ctx, b)).await?;
    Ok((StatusCode::CREATED, issue_write(&w)?))
}

/// Read an issue. `GET /v1/issues/{node_id}` (operationId `getIssue`).
pub async fn get_issue(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
) -> ApiResult<Response> {
    let id = path_id(node)?;
    let s = &state.services;
    let issue = s.issues.get(s, &ctx, id).await?;
    let etag = issue.node.etag();
    let mut res = Json(to_json(&issue)?).into_response();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        res.headers_mut().insert(ETAG, v);
    }
    Ok(res)
}

/// Change an issue. `PATCH /v1/issues/{node_id}` (operationId `updateIssue`).
pub async fn update_issue(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    headers: HeaderMap,
    JsonBody(b): JsonBody<UpdateIssue>,
) -> ApiResult<Json<Value>> {
    let id = path_id(node)?;
    let s = &state.services;
    let w = s.issues.update(s, &ctx, id, b, if_match(&headers)?).await?;
    Ok(issue_write(&w)?)
}

/// The query of `listIssueEvents`.
#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// The error occurrences of an issue. `GET /v1/issues/{node_id}/events` (operationId
/// `listIssueEvents`).
pub async fn list_issue_events(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    QueryParams(q): QueryParams<EventsQuery>,
) -> ApiResult<Json<Value>> {
    let id = path_id(node)?;
    let page = Paging {
        cursor: q.cursor,
        limit: q.limit,
    }
    .page()?;
    let s = &state.services;
    let p = s.issues.events_of(s, &ctx, id, page).await?;
    Ok(Json(json!({
        "items": p.items,
        "next_cursor": p.next_cursor,
        "content_trust": "untrusted",
    })))
}
