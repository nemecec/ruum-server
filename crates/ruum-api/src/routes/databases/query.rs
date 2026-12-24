//! The query API (card Q-1): `getDatabaseSchema`, `queryDatabase` and `listDatabaseQueries`.
//! The logic is in `ruum_core::databases::query`; these handlers parse the request and render
//! the JSON of `contracts/openapi.yaml`.
//!
//! The step 2 error codes of the query API (`query_failed`, `read_only_query`,
//! `statement_not_allowed`, `database_not_ready`, `statement_timeout`, `write_grant_required`,
//! `class_read_required`)
//! are codes of the shared `ErrorCode`; they render with [`crate::error::render`]: the standard
//! error body, the `sqlstate` of a failed statement and the `Retry-After` header of `503
//! database_not_ready`.

use crate::auth::{JsonBody, MaybePrincipal, NothingWritten, RequestContext};
use crate::error::{ApiResult, HttpError};
use crate::limits::{client_ip, rate_limited_response};
use crate::routes::nodes::{path_id, to_json};
use crate::state::AppState;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{ConnectInfo, FromRequestParts, Json, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use ruum_core::databases::engine::StatementMode;
use ruum_core::databases::query::{self, ListQueries, PublicQueryRequest, QueryRequest};
use ruum_core::{
    ApiError, Cursor, Error, ErrorCode, NodeId, PageRequest, PrincipalKind, TenantId, UserId,
};
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::net::SocketAddr;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/databases/{node_id}/schema", get(get_database_schema))
        .route(
            "/v1/databases/{node_id}/query",
            // The whole route, so a refusal of its extractors is marked too.
            post(query_database).layer(axum::middleware::from_fn(refusals_keep_no_key)),
        )
        .route(
            "/v1/public/tenants/{tenant_id}/databases/{node_id}/query",
            // The whole route, its extractors too (the optional sign-in looks up a session),
            // runs in the public core-pool timeout scope (card PUBQ-2, T-247).
            post(query_public_database).layer(axum::middleware::from_fn(public_core_timeouts)),
        )
        .route(
            "/v1/databases/{node_id}/queries",
            get(list_database_queries),
        )
}

/// Marks every answer of `queryDatabase` that is not a success with [`NothingWritten`]: a failed
/// statement is rolled back, and a refused request (also by an extractor: the body, the tenant,
/// the path) ran nothing. Without it the trigger of migration 0076 would turn the stored `4xx`
/// into `409 conflict` for the retry (card IDEMP-1, WEB-2).
async fn refusals_keep_no_key(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let mut res = next.run(req).await;
    if !res.status().is_success() {
        res.extensions_mut().insert(NothingWritten);
    }
    res
}

/// Runs the public query route in [`ruum_core::db_pool::with_public_core_timeouts`]: every
/// core-pool transaction of the request, the session lookup of [`MaybePrincipal`] included,
/// gets the public `statement_timeout` and `lock_timeout`.
async fn public_core_timeouts(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    ruum_core::db_pool::with_public_core_timeouts(next.run(req)).await
}

/// Optional peer address extractor (infallible: `None` in router `oneshot` tests without
/// `ConnectInfo`, `Some(addr)` on real TCP servers and tests that attach `ConnectInfo`).
pub struct OptionalConnectInfo(pub Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for OptionalConnectInfo {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(OptionalConnectInfo(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
        ))
    }
}

fn answer(e: Error) -> Response {
    match e {
        Error::Api(p) => crate::error::render(p),
        e => HttpError(e).into_response(),
    }
}

/// The catalog of a database. `GET /v1/databases/{node_id}/schema` (operationId
/// `getDatabaseSchema`).
pub async fn get_database_schema(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
) -> ApiResult<Response> {
    let id = path_id(node)?;
    Ok(
        match query::schema(&state.services.databases, &ctx, id).await {
            Ok(s) => Json(to_json(&s)?).into_response(),
            Err(e) => answer(e),
        },
    )
}

/// Runs one statement. `POST /v1/databases/{node_id}/query` (operationId `queryDatabase`):
/// `200` with the result, or `202` with a pending approval for an agent's destructive statement
/// or schema change (card A-2W).
///
/// The rows belong to the tenant's own database, so the idempotency layer keeps none of them
/// (card IDEMP-1, WEB-2): a read, and a statement that was refused or failed
/// ([`refusals_keep_no_key`]), gives the key up ([`NothingWritten`]); a write that returned rows
/// says `Cache-Control: no-store`, so a retry gets `409 conflict` and does not write again. A
/// write without rows is answered again. A `202` ran nothing and gives the key up too: the retry
/// finds the request that waits. A call that fails after its commit (the query log) keeps the key
/// (`ruum_core::identity::idempotency::write_committed`).
pub async fn query_database(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    JsonBody(b): JsonBody<QueryRequest>,
) -> ApiResult<Response> {
    let id = path_id(node)?;
    let read = b.mode.unwrap_or(StatementMode::Read) == StatementMode::Read;
    let result = query::query_at(
        &state.services.databases,
        &ctx,
        id,
        b,
        &state.config.public_url,
    )
    .await;
    let mut res = match result {
        Ok(query::QueryAnswer::Approval(a)) => (
            StatusCode::ACCEPTED,
            Extension(NothingWritten),
            Json(json!({
                "approval": a.view(&state.config.public_url, ruum_core::now()),
            })),
        )
            .into_response(),
        Ok(query::QueryAnswer::Ran(r)) => {
            let mut res = Json(to_json(&r)?).into_response();
            if !r.rows.is_empty() {
                res.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            res
        }
        Err(e) => answer(e),
    };
    if read {
        res.extensions_mut().insert(NothingWritten);
    }
    Ok(res)
}

/// Runs one read-only SQL query against a published database's public schema (card V-1b).
/// `POST /v1/public/tenants/{tenant_id}/databases/{node_id}/query`
/// (operationId `queryPublicDatabase`).
pub async fn query_public_database(
    State(state): State<AppState>,
    MaybePrincipal(who): MaybePrincipal,
    OptionalConnectInfo(peer): OptionalConnectInfo,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, PathRejection>,
    JsonBody(body): JsonBody<PublicQueryRequest>,
) -> ApiResult<Response> {
    let Path((tenant_raw, node_raw)) = path.map_err(|_| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, "the path IDs must be UUIDs")
                .with_hint("send valid tenant_id and node_id UUIDs in the path"),
        )
    })?;
    let tenant = TenantId(tenant_raw);
    let node_id = NodeId(node_raw);

    // Only a signed-in `user` principal qualifies for `audience: signed_in` (matching
    // `node#public_schema_reader@user:*`); anonymous visitors, agents and share links match
    // `audience: public` only.
    let caller_user = who.as_ref().and_then(|w| {
        (w.actor.actor.kind == PrincipalKind::User).then_some(UserId(w.actor.actor.id.0))
    });
    let visitor_ip = peer.map(|p| client_ip(p.ip(), &headers));

    // The visitor's pre-check first, for every request (local anti-probing guard so random
    // tenant/node pairs never write to Postgres); then `authorize_public`; then the authoritative
    // shared check (`public_query_limits` in Postgres across all server replicas, card PUBQ-2 /
    // T-250) enforcing both visitor and per-database windows atomically.
    let cfg = &state.config.public_query;
    let limiter = &state.services.public_query_limiter;
    match limiter
        .check_visitor_pre(visitor_ip, caller_user, cfg.per_visitor_per_minute)
        .await
    {
        Ok(Ok(())) => {}
        Ok(Err(refused)) => {
            return Ok(rate_limited_response(refused.wait_seconds, refused.message));
        }
        Err(e) => return Ok(answer(e)),
    }
    let access = match query::authorize_public(&state.services, tenant, node_id, caller_user).await
    {
        Ok(a) => a,
        Err(e) => return Ok(answer(e)),
    };
    match limiter
        .check_authorized(
            access.tenant(),
            access.database(),
            visitor_ip,
            caller_user,
            cfg.per_visitor_per_minute,
            cfg.per_database_per_minute,
        )
        .await
    {
        Ok(Ok(())) => {}
        Ok(Err(refused)) => {
            return Ok(rate_limited_response(refused.wait_seconds, refused.message));
        }
        Err(e) => return Ok(answer(e)),
    }

    Ok(
        match query::query_public_authorized(
            &state.services,
            &access,
            body,
            cfg,
            &state.public_query_cache,
        )
        .await
        {
            Ok(ans) => {
                let mut res = Json(to_json(&ans.result)?).into_response();
                let secs = ans.cache_ttl.as_secs();
                let cc = if secs == 0 {
                    "no-store".to_string()
                } else if ans.cache_public {
                    format!("public, max-age={secs}")
                } else {
                    format!("private, max-age={secs}")
                };
                if let Ok(v) = HeaderValue::from_str(&cc) {
                    res.headers_mut().insert(header::CACHE_CONTROL, v);
                }
                res
            }
            Err(e) => answer(e),
        },
    )
}

/// The query parameters of `listDatabaseQueries`.
#[derive(Debug, Default, Deserialize)]
pub struct QueriesParams {
    pub actor: Option<Uuid>,
    pub mode: Option<StatementMode>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// The query log of a database. `GET /v1/databases/{node_id}/queries` (operationId
/// `listDatabaseQueries`).
pub async fn list_database_queries(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    params: Result<Query<QueriesParams>, QueryRejection>,
) -> ApiResult<Json<serde_json::Value>> {
    let id = path_id(node)?;
    let Query(p) = params.map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad query parameters: {e}"))
                .with_hint("actor is a UUID, mode is read or write, limit is 1 to 1000"),
        )
    })?;
    if p.limit.is_some_and(|l| !(1..=1000).contains(&l)) {
        return Err(Error::Api(
            ApiError::new(ErrorCode::ValidationFailed, "limit is 1 to 1000").with_hint("/limit"),
        )
        .into());
    }
    let page = query::list_queries(
        &state.services.databases,
        &ctx,
        id,
        ListQueries {
            actor: p.actor,
            mode: p.mode,
        },
        PageRequest {
            cursor: p.cursor.filter(|c| !c.is_empty()).map(Cursor),
            limit: p.limit,
        },
    )
    .await?;
    let items = page
        .items
        .iter()
        .map(|e| to_json(&e.view()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(
        json!({ "items": items, "next_cursor": page.next_cursor }),
    ))
}
