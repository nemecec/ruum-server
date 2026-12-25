//! Routes of the `tenants` area: personal and team tenants, members, invitations, plan limits.
//! See `docs/STEP1.md` for the owner of this file.

use crate::auth::{
    JsonBody, Paging, Principal, QueryParams, refuse_share_link, require_user, tenant_context,
};
use crate::error::{ApiResult, HttpError};
use crate::state::AppState;
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, patch, post};
use ruum_core::apps::plan::AppPlanLimits;
use ruum_core::audit::NewAuditEntry;
use ruum_core::audit::events::actions;
use ruum_core::authz::Role;
use ruum_core::identity::Authenticated;
use ruum_core::identity::idempotency::single_write;
use ruum_core::tenants::{MemberRole, TenantPolicyChange, tenant_limits};
use ruum_core::{
    ApiError, Context, Error, ErrorCode, InvitationId, PrincipalKind, TenantId, UserId,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/tenants", get(list_tenants).post(create_tenant))
        .route(
            "/v1/tenants/{tenant_id}",
            get(get_tenant).patch(update_tenant),
        )
        .route("/v1/tenants/{tenant_id}/members", get(list_members))
        .route(
            "/v1/tenants/{tenant_id}/members/{user_id}",
            patch(update_member).delete(remove_member),
        )
        .route(
            "/v1/tenants/{tenant_id}/invitations",
            get(list_invitations).post(create_invitation),
        )
        .route(
            "/v1/tenants/{tenant_id}/invitations/{invitation_id}",
            delete(revoke_invitation),
        )
        .route("/v1/invitations/accept", post(accept_invitation))
        .route("/v1/invitations/preview", post(preview_invitation))
        .route("/v1/tenants/{tenant_id}/limits", get(get_limits))
}

/// Parses a UUID path parameter; a value that is not a UUID is `not_found`.
fn parse<T: std::str::FromStr>(s: &str, what: &str) -> Result<T, HttpError> {
    s.parse().map_err(|_| HttpError(Error::not_found(what)))
}

/// The context of the caller in the tenant of the path.
async fn ctx_of(
    state: &AppState,
    who: &Authenticated,
    tenant: &str,
    headers: &HeaderMap,
) -> Result<Context, HttpError> {
    refuse_share_link(who)?;
    let tenant: TenantId = parse(tenant, "tenant")?;
    Ok(tenant_context(state, who, tenant, headers).await?)
}

/// Tenants of the signed-in user. `GET /v1/tenants` (operationId `listTenants`).
pub async fn list_tenants(
    State(state): State<AppState>,
    Principal(who): Principal,
) -> ApiResult<Json<Value>> {
    refuse_share_link(&who)?;
    let user = who.user().ok_or_else(Error::user_required)?;
    let mut list = state.services.tenants.list_for_user(user).await?;
    // An agent sees only the tenant it is bound to.
    if who.actor.actor.kind == PrincipalKind::Agent {
        list.retain(|(t, _)| Some(t.id) == who.bound_tenant);
    }
    let ids: Vec<ruum_core::TenantId> = list.iter().map(|(t, _)| t.id).collect();
    let settings = state
        .services
        .apps
        .store()
        .settings_of_tenants(&ids)
        .await?;
    let items: Vec<Value> = list
        .iter()
        .map(|(tenant, role)| {
            json!({ "tenant": tenant_json(tenant, settings.get(&tenant.id)), "role": role })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
pub struct CreateTenant {
    name: String,
}

/// Create a team tenant. `POST /v1/tenants` (operationId `createTenant`).
pub async fn create_tenant(
    State(state): State<AppState>,
    Principal(who): Principal,
    JsonBody(body): JsonBody<CreateTenant>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = require_user(&who)?;
    // The allow-list of a closed server (staging, review 1 B-5): a user whose address is not
    // (or no longer) on it cannot create tenants.
    if let Some(list) = &state.config.signup {
        let u = state.services.identity.get_user(user).await?;
        if !list.allows(Some(&u.email), u.email_verified) {
            return Err(HttpError(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "this server lets only invited addresses create spaces",
                )
                .with_hint("ask the operator to add your address to the allow-list"),
            )));
        }
    }
    // What follows the commit can fail; a retry with the same key must not make a second team.
    let t = single_write(state.services.tenants.create_team(&who.actor, body.name)).await?;
    Ok((
        StatusCode::CREATED,
        Json(with_app_approval(&state, &t).await?),
    ))
}

/// [`tenant_json`] with the settings of the tenant.
async fn with_app_approval(
    state: &AppState,
    t: &ruum_core::tenants::Tenant,
) -> Result<Value, HttpError> {
    let settings = state.services.apps.store().tenant_settings(t.id).await?;
    Ok(tenant_json(t, settings.as_ref()))
}

/// The `Tenant` JSON with `app_approval` (read-only, what a Ruum platform admin approved for
/// the tenant: card W-1, decision 0006-12; both off until the admin console turns them on) and
/// `app_slug` (the tenant part of app addresses once it is fixed, else `null`; card S-35).
fn tenant_json(
    t: &ruum_core::tenants::Tenant,
    a: Option<&ruum_core::apps::store::TenantAppSettings>,
) -> Value {
    let mut v = json!(t);
    v["app_approval"] = json!({
        "public_apps": a.is_some_and(|a| a.public_apps_approved),
        "custom_domains": a.is_some_and(|a| a.custom_domains_approved),
    });
    v["app_slug"] = json!(a.map(|a| a.slug.as_str()));
    v
}

/// Get a tenant. `GET /v1/tenants/{tenant_id}` (operationId `getTenant`).
pub async fn get_tenant(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    let t = state.services.tenants.get(&ctx).await?;
    Ok(Json(with_app_approval(&state, &t).await?))
}

#[derive(Deserialize)]
pub struct UpdateTenant {
    name: Option<String>,
    policy: Option<TenantPolicyChange>,
    /// The slug of a personal tenant's app addresses, chosen once (card S-35, decision 0008-1).
    app_slug: Option<String>,
}

/// Rename a tenant or change its policy. `PATCH /v1/tenants/{tenant_id}` (operationId `updateTenant`).
pub async fn update_tenant(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<UpdateTenant>,
) -> ApiResult<Json<Value>> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    ruum_core::actor::require_user_actor(&ctx)?;
    if body.name.is_none() && body.policy.is_none() && body.app_slug.is_none() {
        return Err(HttpError(ruum_core::identity::invalid(
            "give name, policy or app_slug",
        )));
    }
    // The slug is chosen for good, so it goes alone: a refusal of the other fields can never
    // follow a choice that was made.
    if let Some(slug) = &body.app_slug {
        if body.name.is_some() || body.policy.is_some() {
            return Err(HttpError(Error::Api(
                ApiError::new(
                    ErrorCode::ValidationFailed,
                    "send app_slug in a request of its own",
                )
                .with_hint("/app_slug"),
            )));
        }
        let (chosen, new) = state.services.apps.choose_tenant_slug(&ctx, slug).await?;
        if new {
            // A public, permanent write by a person: the audit log names the actor (the same
            // action as a rename or a policy change). Not in the transaction of the settings
            // row: when this write fails, the slug stays fixed and the request answers the
            // error, like the sign-in events.
            let c = crate::auth::current_client();
            state
                .services
                .audit
                .record(
                    &ctx,
                    NewAuditEntry::new(actions::TENANT_UPDATED)
                        .target("tenant", ctx.tenant)
                        .client(c.ip, c.user_agent)
                        .data(json!({ "app_slug": chosen.slug })),
                )
                .await?;
        }
        let t = state.services.tenants.get(&ctx).await?;
        return Ok(Json(with_app_approval(&state, &t).await?));
    }
    let tenants = &state.services.tenants;
    let t = single_write(tenants.update(&ctx, body.name, body.policy)).await?;
    Ok(Json(with_app_approval(&state, &t).await?))
}

/// List members and guests. `GET /v1/tenants/{tenant_id}/members` (operationId `listMembers`).
pub async fn list_members(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    QueryParams(paging): QueryParams<Paging>,
) -> ApiResult<Json<Value>> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    let page = state
        .services
        .tenants
        .list_members(&ctx, paging.page()?)
        .await?;
    Ok(Json(json!(page)))
}

#[derive(Deserialize)]
pub struct UpdateMember {
    role: MemberRole,
    /// Only with the role `member` (decision 0003-1).
    content_role: Option<Role>,
}

/// Change the role of a member. `PATCH /v1/tenants/{tenant_id}/members/{user_id}` (operationId `updateMember`).
pub async fn update_member(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path((tenant_id, user_id)): Path<(String, String)>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<UpdateMember>,
) -> ApiResult<Json<Value>> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    ruum_core::actor::require_user_actor(&ctx)?;
    let user: UserId = parse(&user_id, "member")?;
    let m = state
        .services
        .tenants
        .update_member(&ctx, user, body.role, body.content_role)
        .await?;
    Ok(Json(json!(m)))
}

/// Remove a member. `DELETE /v1/tenants/{tenant_id}/members/{user_id}` (operationId `removeMember`).
pub async fn remove_member(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path((tenant_id, user_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    ruum_core::actor::require_user_actor(&ctx)?;
    let user: UserId = parse(&user_id, "member")?;
    state.services.tenants.remove_member(&ctx, user).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// List open invitations. `GET /v1/tenants/{tenant_id}/invitations` (operationId `listInvitations`).
pub async fn list_invitations(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    QueryParams(paging): QueryParams<Paging>,
) -> ApiResult<Json<Value>> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    ruum_core::actor::require_user_actor(&ctx)?;
    let page = state
        .services
        .tenants
        .list_invitations(&ctx, paging.page()?)
        .await?;
    Ok(Json(json!(page)))
}

#[derive(Deserialize)]
pub struct CreateInvitation {
    email: String,
    role: MemberRole,
    /// Only with the role `member` (decision 0003-1).
    content_role: Option<Role>,
    message: Option<String>,
}

/// Invite a person. `POST /v1/tenants/{tenant_id}/invitations` (operationId `createInvitation`).
pub async fn create_invitation(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CreateInvitation>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    ruum_core::actor::require_user_actor(&ctx)?;
    let (inv, _token) = state
        .services
        .tenants
        .invite_as(&ctx, body.email, body.role, body.content_role, body.message)
        .await?;
    Ok((StatusCode::CREATED, Json(json!(inv))))
}

/// Revoke an invitation. `DELETE /v1/tenants/{tenant_id}/invitations/{invitation_id}` (operationId `revokeInvitation`).
pub async fn revoke_invitation(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path((tenant_id, invitation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    ruum_core::actor::require_user_actor(&ctx)?;
    let id: InvitationId = parse(&invitation_id, "invitation")?;
    state.services.tenants.revoke_invitation(&ctx, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct AcceptInvitation {
    token: String,
}

/// Accept an invitation. `POST /v1/invitations/accept` (operationId `acceptInvitation`).
pub async fn accept_invitation(
    State(state): State<AppState>,
    Principal(who): Principal,
    JsonBody(body): JsonBody<AcceptInvitation>,
) -> ApiResult<Json<Value>> {
    require_user(&who)?;
    let m = state
        .services
        .tenants
        .accept_invitation(&who.actor, &body.token)
        .await?;
    Ok(Json(json!(m)))
}

/// What an invitation is for. `POST /v1/invitations/preview` (operationId
/// `previewInvitation`, C-9, decision 0003-6). No sign-in: the token in the body is the
/// credential. Limited per client IP (`limits.rs`). Nothing changes.
pub async fn preview_invitation(
    State(state): State<AppState>,
    JsonBody(body): JsonBody<AcceptInvitation>,
) -> ApiResult<([(axum::http::HeaderName, &'static str); 1], Json<Value>)> {
    let p = state
        .services
        .tenants
        .preview_invitation(&body.token)
        .await?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!(p)),
    ))
}

/// Plan limits and usage. `GET /v1/tenants/{tenant_id}/limits` (operationId `getLimits`).
pub async fn get_limits(
    State(state): State<AppState>,
    Principal(who): Principal,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let ctx = ctx_of(&state, &who, &tenant_id, &headers).await?;
    let mut usage = state.services.tenants.usage(&ctx).await?;
    // C-21: the databases of the tenant, from the databases area.
    usage.databases = Some(state.services.databases.usage(ctx.tenant).await?);
    // Card I-8: the use of the apps in the current month.
    usage.apps = Some(state.services.usage.app_usage(ctx.tenant).await?);
    let tenant = state.services.tenants.get(&ctx).await?;
    let mut limits = json!(tenant_limits(tenant.plan, usage.members));
    limits["apps"] = json!(AppPlanLimits::of(tenant.plan));
    Ok(Json(json!({
        "plan": tenant.plan,
        "limits": limits,
        "usage": usage,
    })))
}
