//! Routes of the `audit` area (journal and audit, `docs/STEP1.md` area 5).

use crate::auth::{Principal, tenant_context};
use crate::error::ApiResult;
use crate::routes::changes::bad_query;
use crate::state::AppState;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ruum_core::audit::{self, AuditEntry, AuditLog, AuditQuery};
use ruum_core::tenants::TenantStore;
use ruum_core::{ApiError, Context, Cursor, Error, ErrorCode, Page, PageRequest, TenantId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

/// The media type of the NDJSON export.
pub const NDJSON: &str = "application/x-ndjson";

/// The page size of the export, per store call.
const EXPORT_PAGE: u32 = 1000;

/// The longest time of one export: after it the stream ends with an error, and the client goes on with
/// `until` at its last entry. Provisional: not measured.
const EXPORT_TIME: Duration = Duration::from_secs(600);

pub fn router() -> Router<AppState> {
    Router::new().route("/v1/tenants/{tenant_id}/audit", get(list_audit))
}

/// The query parameters of `listAudit`.
#[derive(Debug, Default, Deserialize)]
pub struct AuditParams {
    pub since: Option<String>,
    pub until: Option<String>,
    pub actor: Option<Uuid>,
    pub action: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// `AuditPage` of the contract.
#[derive(Debug, Serialize)]
pub struct AuditPage {
    pub items: Vec<AuditEntry>,
    pub next_cursor: Option<String>,
}

fn timestamp(name: &str, v: Option<String>) -> Result<Option<OffsetDateTime>, Error> {
    v.filter(|s| !s.is_empty())
        .map(|s| {
            OffsetDateTime::parse(&s, &Rfc3339).map_err(|_| {
                Error::Api(
                    ApiError::new(
                        ErrorCode::BadRequest,
                        format!("{name} is not an RFC 3339 time"),
                    )
                    .with_hint("for example 2026-11-06T10:15:00Z"),
                )
            })
        })
        .transpose()
}

impl AuditParams {
    fn into_query(self) -> Result<AuditQuery, Error> {
        Ok(AuditQuery {
            since: timestamp("since", self.since)?,
            until: timestamp("until", self.until)?,
            actor: self.actor,
            action: self.action.filter(|a| !a.is_empty()),
            page: PageRequest {
                cursor: self.cursor.filter(|c| !c.is_empty()).map(Cursor),
                limit: self.limit,
            },
        })
    }
}

/// Whether the client asked for the NDJSON export.
fn wants_ndjson(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().split(';').next().map(str::trim) == Some(NDJSON))
}

/// The audit log of a tenant. `GET /v1/tenants/{tenant_id}/audit` (operationId `listAudit`).
///
/// Users only; needs the tenant role `admin`. With `Accept: application/x-ndjson` the answer
/// streams every matching entry, one JSON object per line, newest first.
pub async fn list_audit(
    State(state): State<AppState>,
    Principal(who): Principal,
    tenant: Result<Path<Uuid>, PathRejection>,
    headers: HeaderMap,
    params: Result<Query<AuditParams>, QueryRejection>,
) -> ApiResult<Response> {
    // The tenant is the one in the path (no `Ruum-Tenant` header needed); a caller that is not
    // in it gets `not_found`.
    let Path(id) = tenant.map_err(|_| Error::not_found("tenant"))?;
    let ctx = tenant_context(&state, &who, TenantId(id), &headers).await?;
    audit_answer(&state, ctx, Ok(Path(id)), &headers, params).await
}

/// The answer of `listAudit` for an authenticated caller.
pub(crate) async fn audit_answer(
    state: &AppState,
    ctx: Context,
    tenant: Result<Path<Uuid>, PathRejection>,
    headers: &HeaderMap,
    params: Result<Query<AuditParams>, QueryRejection>,
) -> ApiResult<Response> {
    let Path(tenant) = tenant.map_err(|_| Error::not_found("tenant"))?;
    // The tenant of this call is the one in the path. Only signed-in users pass
    // `require_admin`, and it checks their role in this tenant.
    let ctx = Context {
        tenant: TenantId(tenant),
        ..ctx
    };
    audit::require_admin(state.services.tenants.as_ref(), &ctx).await?;
    let Query(p) = params.map_err(bad_query)?;
    let query = p.into_query()?;
    if wants_ndjson(headers) {
        let s = &state.services;
        return Ok(export(s.audit.clone(), s.tenants.clone(), ctx, query, EXPORT_TIME).await?);
    }
    let page = state.services.audit.list(&ctx, query).await?;
    Ok(axum::Json(page_body(page)).into_response())
}

fn page_body(page: Page<AuditEntry>) -> AuditPage {
    AuditPage {
        items: page.items,
        next_cursor: page.next_cursor.map(|c| c.0),
    }
}

/// The NDJSON export: every matching entry from the cursor on, page by page. The first page is read
/// before the answer begins, so a query that cannot be answered (a cursor that this server did not
/// make) gets its error and no `200`. Before each later page the caller must still be an admin. The
/// whole export ends within `time`.
async fn export(
    log: Arc<dyn AuditLog>,
    tenants: Arc<dyn TenantStore>,
    ctx: Context,
    mut query: AuditQuery,
    time: Duration,
) -> Result<Response, Error> {
    struct Export {
        log: Arc<dyn AuditLog>,
        tenants: Arc<dyn TenantStore>,
        ctx: Context,
        query: AuditQuery,
        until: tokio::time::Instant,
        first: Option<Page<AuditEntry>>,
        done: bool,
    }
    impl Export {
        /// The next page as lines; `done` once it was the last one.
        async fn next(&mut self) -> Result<Bytes, Error> {
            // Also for the first page: the client may take it late.
            if tokio::time::Instant::now() >= self.until {
                return Err(too_long());
            }
            let page = match self.first.take() {
                Some(p) => p,
                None => {
                    let read = async {
                        audit::require_admin(self.tenants.as_ref(), &self.ctx).await?;
                        self.log.list(&self.ctx, self.query.clone()).await
                    };
                    tokio::time::timeout_at(self.until, read)
                        .await
                        .map_err(|_| too_long())??
                }
            };
            let mut chunk = Vec::new();
            for e in &page.items {
                serde_json::to_writer(&mut chunk, e).map_err(|e| Error::Internal(e.to_string()))?;
                chunk.push(b'\n');
            }
            match page.next_cursor {
                Some(c) => self.query.page.cursor = Some(c),
                None => self.done = true,
            }
            Ok(Bytes::from(chunk))
        }
    }
    let until = tokio::time::Instant::now() + time;
    query.page.limit = Some(EXPORT_PAGE);
    let first = tokio::time::timeout_at(until, log.list(&ctx, query.clone()))
        .await
        .map_err(|_| too_long())??;
    let start = Export {
        log,
        tenants,
        ctx,
        query,
        until,
        first: Some(first),
        done: false,
    };
    let stream = futures::stream::unfold(start, |mut s| async move {
        if s.done {
            return None;
        }
        let chunk = s.next().await.map_err(|err| {
            // The status line is sent already; end the stream so the client sees a cut.
            match &err {
                Error::Api(e) => tracing::warn!(code = ?e.code, "audit export ended early"),
                _ => tracing::error!(error = %err, "audit export failed"),
            }
            s.done = true;
            std::io::Error::other(err.to_string())
        });
        Some((chunk, s))
    });
    let mut res = Body::from_stream(stream).into_response();
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(NDJSON));
    Ok(res)
}

fn too_long() -> Error {
    Error::api(
        ErrorCode::Unavailable,
        "the export took too long; ask for a shorter time",
    )
}

#[cfg(test)]
mod tests;
