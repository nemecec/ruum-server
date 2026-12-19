//! Routes of the Ruum admin console of platform admins (card ADMIN-1). They implement
//! `contracts/admin/openapi.yaml`, a contract of its own (decision 0006-17), not
//! `contracts/openapi.yaml`: the tenant isolation suite does not cover them, because the console
//! spans tenants by design. Who may call them is decided in [`ruum_core::admin`]: a person's web
//! session made by a sign-in with an identity of `RUUM_PLATFORM_ADMINS`. Everyone else gets
//! `403 permission_denied` with the hint `platform_admin_required`, before the request body is
//! read.

use crate::auth::{Principal, QueryParams, current_client};
use crate::error::{ApiResult, HttpError};
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::routing::{get, patch, put};
use ruum_core::admin::{self, AdminTenant, ApprovalRequest, PlanRequest};
use ruum_core::{ApiError, Error, ErrorCode, TenantId};
use serde::{Deserialize, Serialize};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/platform/access", get(get_admin_access))
        .route("/v1/platform/tenants", get(list_admin_tenants))
        .route("/v1/platform/tenants/{tenant_id}", get(get_admin_tenant))
        .route(
            "/v1/platform/tenants/{tenant_id}/app-approval",
            patch(set_tenant_app_approval),
        )
        .route(
            "/v1/platform/tenants/{tenant_id}/plan",
            put(set_tenant_plan),
        )
}

/// Parses the tenant ID of the path; a value that is not a UUID is `not_found`.
fn tenant_id(s: &str) -> Result<TenantId, HttpError> {
    s.parse()
        .map(TenantId)
        .map_err(|_| HttpError(Error::not_found("tenant")))
}

/// Whether the caller is a platform admin. `GET /v1/platform/access` (operationId
/// `getAdminAccess`). Any signed-in caller; the web UI shows the console only when it says yes.
pub async fn get_admin_access(
    State(state): State<AppState>,
    Principal(who): Principal,
) -> ApiResult<Json<admin::Access>> {
    Ok(Json(
        admin::access(&state.services, &state.config.platform_admins, &who).await?,
    ))
}

/// The query of `listAdminTenants`.
#[derive(Debug, Default, Deserialize)]
pub struct TenantsParams {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// `AdminTenantPage` of the admin contract.
#[derive(Debug, Serialize)]
pub struct AdminTenantPage {
    pub items: Vec<AdminTenant>,
    pub next_cursor: Option<String>,
}

/// Every tenant with its approvals. `GET /v1/platform/tenants` (operationId `listAdminTenants`).
pub async fn list_admin_tenants(
    State(state): State<AppState>,
    Principal(who): Principal,
    QueryParams(q): QueryParams<TenantsParams>,
) -> ApiResult<Json<AdminTenantPage>> {
    let a =
        admin::require_platform_admin(&state.services, &state.config.platform_admins, &who).await?;
    let after = match q.cursor.as_deref().filter(|c| !c.is_empty()) {
        None => None,
        Some(c) => Some(c.parse().map(TenantId).map_err(|_| {
            HttpError(Error::Api(
                ApiError::new(ErrorCode::BadRequest, "the cursor is not valid")
                    .with_hint("pass the next_cursor of the last page, or no cursor"),
            ))
        })?),
    };
    let (items, next) = admin::list_tenants(&state.services, &a, after, q.limit).await?;
    Ok(Json(AdminTenantPage {
        items,
        next_cursor: next.map(|t| t.0.to_string()),
    }))
}

/// One tenant with its approvals. `GET /v1/platform/tenants/{tenant_id}` (operationId
/// `getAdminTenant`).
pub async fn get_admin_tenant(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant): Path<String>,
) -> ApiResult<Json<AdminTenant>> {
    let a =
        admin::require_platform_admin(&state.services, &state.config.platform_admins, &who).await?;
    Ok(Json(
        admin::get_tenant(&state.services, &a, tenant_id(&tenant)?).await?,
    ))
}

/// Turns public apps or custom domains on or off for a tenant, with a reason.
/// `PATCH /v1/platform/tenants/{tenant_id}/app-approval` (operationId `setTenantAppApproval`).
pub async fn set_tenant_app_approval(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant): Path<String>,
    request: Request,
) -> ApiResult<Json<AdminTenant>> {
    // The admin check comes first: a caller who is not an admin learns nothing from the body
    // checks, and the body is not read.
    let a =
        admin::require_platform_admin(&state.services, &state.config.platform_admins, &who).await?;
    let tenant = tenant_id(&tenant)?;
    let req: ApprovalRequest = console_body(request, "AppApprovalChange").await?;
    Ok(Json(
        admin::set_app_approval(&state.services, &a, tenant, req, &current_client()).await?,
    ))
}

/// The largest body of a console write. The bodies are a few hundred bytes.
const CONSOLE_BODY_MAX: usize = 16 * 1024;

/// Reads the JSON body of a console write. The handlers call it only after the platform admin
/// check (Kimi review of PLAN-ADMIN, finding 1: a `Bytes` extractor reads the body before the
/// handler runs, so a caller who is not an admin could make the server buffer a body or get
/// another answer than `403`). `413` above [`CONSOLE_BODY_MAX`], `400` when it is not JSON,
/// `422` when it does not fit `T` (`schema` names the contract schema in the hint).
async fn console_body<T: serde::de::DeserializeOwned>(
    request: Request,
    schema: &str,
) -> Result<T, HttpError> {
    let body = axum::body::to_bytes(request.into_body(), CONSOLE_BODY_MAX)
        .await
        .map_err(|_| {
            HttpError(Error::Api(
                ApiError::new(ErrorCode::PayloadTooLarge, "the body is too large")
                    .with_hint(format!("send at most {CONSOLE_BODY_MAX} bytes")),
            ))
        })?;
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|e| {
        HttpError(Error::Api(
            ApiError::new(
                ErrorCode::BadRequest,
                format!("the body is not valid JSON: {e}"),
            )
            .with_hint("send a JSON object with Content-Type: application/json"),
        ))
    })?;
    serde_json::from_value(value).map_err(|e| {
        HttpError(Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                format!("the body is not valid: {e}"),
            )
            .with_hint(format!("see {schema} in contracts/admin/openapi.yaml")),
        ))
    })
}

/// Sets the plan of a tenant, with a reason (card PLAN-ADMIN).
/// `PUT /v1/platform/tenants/{tenant_id}/plan` (operationId `setTenantPlan`).
pub async fn set_tenant_plan(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant): Path<String>,
    request: Request,
) -> ApiResult<Json<AdminTenant>> {
    // The admin check comes first: a caller who is not an admin learns nothing from the body
    // checks or from the tenant ID, and the body is not read.
    let a =
        admin::require_platform_admin(&state.services, &state.config.platform_admins, &who).await?;
    let tenant = tenant_id(&tenant)?;
    let req: PlanRequest = console_body(request, "PlanChange").await?;
    Ok(Json(
        admin::set_plan(&state.services, &a, tenant, req, &current_client()).await?,
    ))
}

#[cfg(test)]
mod tests;
