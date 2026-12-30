//! Routes of the `sharing` area (`docs/STEP1.md`, area 3). The logic is in
//! `ruum_core::sharing` (the `SharingStore` of the services); these handlers parse the request
//! and render the JSON of `contracts/openapi.yaml`.

use crate::auth::RequestContext;
use crate::error::ApiResult;
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Json, Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, patch, post};
use ruum_core::Context;
use ruum_core::authz::Role;
use ruum_core::identity::idempotency::single_write;
use ruum_core::identity::{AccessClaims, TokenType};
use ruum_core::paging::{Cursor, PageRequest};
use ruum_core::sharing::rules::{self, LINK_ACCESS_TOKEN_SECONDS, link_scope};
use ruum_core::sharing::{Grantee, NewGrant, NewShareLink, ShareLinkRole};
use ruum_core::{ApiError, Error, ErrorCode, GrantId, NodeId, ShareLinkId};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/nodes/{node_id}/grants",
            get(list_grants).post(add_grant),
        )
        .route(
            "/v1/nodes/{node_id}/grants/{grant_id}",
            patch(update_grant).delete(remove_grant),
        )
        .route(
            "/v1/nodes/{node_id}/share-links",
            get(list_share_links).post(create_share_link),
        )
        .route("/v1/nodes/{node_id}/sharing", patch(update_node_sharing))
        .route("/v1/share-links/{link_id}", delete(revoke_share_link))
        .route("/v1/share-links/resolve", post(resolve_share_link))
        .route("/v1/shared-with-me", get(list_shared_with_me))
}

/// The paging query of list operations.
#[derive(Debug, Default, Deserialize)]
pub struct PageParams {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

fn page(q: Result<Query<PageParams>, QueryRejection>) -> Result<PageRequest, Error> {
    let Query(p) = q.map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad query parameters: {e}"))
                .with_hint("see the parameters of this operation in contracts/openapi.yaml"),
        )
    })?;
    Ok(PageRequest {
        cursor: p.cursor.map(Cursor),
        limit: p.limit,
    })
}

fn path<T>(p: Result<Path<T>, PathRejection>) -> Result<T, Error> {
    p.map(|Path(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad path: {e}"))
                .with_hint("IDs are UUIDs"),
        )
    })
}

fn body<T>(b: Result<Json<T>, JsonRejection>) -> Result<T, Error> {
    b.map(|Json(v)| v).map_err(|e| {
        Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                format!("bad request body: {e}"),
            )
            .with_hint("see the request schema of this operation in contracts/openapi.yaml"),
        )
    })
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, Error> {
    serde_json::to_value(v).map_err(|e| Error::Internal(e.to_string()))
}

/// `If-Match`: the expected node revision (`"<revision>"` or `<revision>`).
fn if_match(headers: &HeaderMap) -> Result<Option<i64>, Error> {
    let Some(v) = headers.get(axum::http::header::IF_MATCH) else {
        return Ok(None);
    };
    let s = v.to_str().unwrap_or_default().trim();
    let s = s.strip_prefix("W/").unwrap_or(s).trim_matches('"');
    s.parse().map(Some).map_err(|_| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, "If-Match must be a node revision")
                .with_hint("send the `revision` of the node, for example If-Match: \"3\""),
        )
    })
}

/// Whether the caller may see the emails of the grantees on `node`
/// ([`ruum_core::sharing::rules::may_see_grantee_emails`]).
async fn may_see_grantee_emails(state: &AppState, ctx: &Context, node: NodeId) -> ApiResult<bool> {
    let s = &state.services;
    Ok(rules::may_see_grantee_emails(&*s.authz, &*s.nodes, &*s.tenants, ctx, node).await?)
}

/// List grants. `GET /v1/nodes/{node_id}/grants` (operationId `listGrants`).
pub async fn list_grants(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    q: Result<Query<PageParams>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let node = NodeId(path(node)?);
    let p = state
        .services
        .sharing
        .list_grants(&ctx, node, page(q)?)
        .await?;
    let mut answer = to_json(&p)?;
    if may_see_grantee_emails(&state, &ctx, node).await? {
        crate::names::allow_grantee_emails();
    } else {
        for grant in answer["items"].as_array_mut().into_iter().flatten() {
            rules::hide_pending_email(grant);
        }
    }
    Ok(Json(answer))
}

/// The body of `addGrant`.
#[derive(Debug, Deserialize)]
pub struct AddGrantBody {
    pub grantee: Grantee,
    pub role: Role,
    /// Queue a share email to the grantee (decision 0003-3). Default `true`.
    #[serde(default)]
    pub notify: Option<bool>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Add a grant. `POST /v1/nodes/{node_id}/grants` (operationId `addGrant`).
pub async fn add_grant(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    b: Result<Json<AddGrantBody>, JsonRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let node = NodeId(path(node)?);
    let b = body(b)?;
    if b.message.as_ref().is_some_and(|m| m.chars().count() > 1000) {
        return Err(Error::api(
            ErrorCode::ValidationFailed,
            "message has more than 1000 characters",
        )
        .into());
    }
    let grant = NewGrant {
        grantee: b.grantee,
        role: b.role,
        notify: b.notify.unwrap_or(true),
        message: b.message,
    };
    let added = single_write(state.services.sharing.share(&ctx, node, grant)).await?;
    let sees_emails = may_see_grantee_emails(&state, &ctx, node).await?;
    if sees_emails {
        crate::names::allow_grantee_emails();
    }
    let w = added.written;
    let mut answer = json!({ "grant": to_json(&w.value)?, "change": to_json(&w.change)? });
    // Whether a person has an address for mail, or got a mail, is part of what others do not see.
    if sees_emails {
        answer["notified"] = added.notified.into();
    }
    Ok((StatusCode::CREATED, Json(answer)))
}

/// The body of `updateGrant`.
#[derive(Debug, Deserialize)]
pub struct RoleBody {
    pub role: Role,
}

/// Change the role of a grant. `PATCH /v1/nodes/{node_id}/grants/{grant_id}` (operationId
/// `updateGrant`).
pub async fn update_grant(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
    b: Result<Json<RoleBody>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let (node, grant) = path(ids)?;
    let b = body(b)?;
    let sharing = &state.services.sharing;
    let w = single_write(sharing.update_grant(&ctx, NodeId(node), GrantId(grant), b.role)).await?;
    let mut value = to_json(&w.value)?;
    if may_see_grantee_emails(&state, &ctx, NodeId(node)).await? {
        crate::names::allow_grantee_emails();
    } else {
        rules::hide_pending_email(&mut value);
    }
    Ok(Json(
        json!({ "grant": value, "change": to_json(&w.change)? }),
    ))
}

/// Remove a grant. `DELETE /v1/nodes/{node_id}/grants/{grant_id}` (operationId `removeGrant`).
pub async fn remove_grant(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    ids: Result<Path<(Uuid, Uuid)>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let (node, grant) = path(ids)?;
    let w = state
        .services
        .sharing
        .remove_grant(&ctx, NodeId(node), GrantId(grant))
        .await?;
    Ok(Json(json!({ "change": to_json(&w.change)? })))
}

/// The body of `updateNodeSharing`. `editors_can_share` is required; `null` inherits.
#[derive(Debug, Deserialize)]
pub struct NodeSharingBody {
    #[serde(default, deserialize_with = "present")]
    pub editors_can_share: Option<Option<bool>>,
}

/// `Some(None)` for `null`, `None` when the key is missing.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<bool>>, D::Error> {
    Option::<bool>::deserialize(d).map(Some)
}

/// Change the sharing settings of a node (`editors_can_share`). `PATCH /v1/nodes/{node_id}/sharing`
/// (operationId `updateNodeSharing`).
pub async fn update_node_sharing(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    headers: HeaderMap,
    b: Result<Json<NodeSharingBody>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    let node = NodeId(path(node)?);
    let b = body(b)?;
    let Some(value) = b.editors_can_share else {
        return Err(Error::api(
            ErrorCode::ValidationFailed,
            "editors_can_share is required (true, false or null)",
        )
        .into());
    };
    let sharing = &state.services.sharing;
    let revision = if_match(&headers)?;
    let w = single_write(sharing.update_node_sharing(&ctx, node, value, revision)).await?;
    Ok(Json(
        json!({ "node": to_json(&w.value)?, "change": to_json(&w.change)? }),
    ))
}

/// List share links. `GET /v1/nodes/{node_id}/share-links` (operationId `listShareLinks`).
pub async fn list_share_links(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    q: Result<Query<PageParams>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let node = NodeId(path(node)?);
    let p = state
        .services
        .sharing
        .list_share_links(&ctx, node, page(q)?)
        .await?;
    Ok(Json(to_json(&p)?))
}

/// The page that opens a share link. The token is in the URL fragment, so it never reaches a
/// server log; the web UI reads it and calls `resolveShareLink`.
pub fn share_link_url(public_url: &str, token: &str) -> String {
    format!("{}/s#{token}", public_url.trim_end_matches('/'))
}

/// The header of answers that carry a secret (the link token, a share-link access token): no
/// cache keeps them, and the idempotency layer never stores them (decision 0001-7).
const NO_STORE: [(axum::http::HeaderName, &str); 1] = [(CACHE_CONTROL, "no-store")];

/// Create a share link. `POST /v1/nodes/{node_id}/share-links` (operationId `createShareLink`).
/// The answer holds the token once, so it says `Cache-Control: no-store`.
pub async fn create_share_link(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    node: Result<Path<Uuid>, PathRejection>,
    b: Result<Json<NewShareLink>, JsonRejection>,
) -> ApiResult<(
    StatusCode,
    [(axum::http::HeaderName, &'static str); 1],
    Json<Value>,
)> {
    let node = NodeId(path(node)?);
    let req = body(b)?;
    let w = state
        .services
        .sharing
        .create_share_link(&ctx, node, req)
        .await?;
    let mut link = w.value;
    link.url = link
        .token
        .as_deref()
        .map(|t| share_link_url(&state.config.public_url, t));
    Ok((
        StatusCode::CREATED,
        NO_STORE,
        Json(json!({ "share_link": to_json(&link)?, "change": to_json(&w.change)? })),
    ))
}

/// Revoke a share link. `DELETE /v1/share-links/{link_id}` (operationId `revokeShareLink`).
pub async fn revoke_share_link(
    State(state): State<AppState>,
    RequestContext(ctx): RequestContext,
    link: Result<Path<Uuid>, PathRejection>,
) -> ApiResult<Json<Value>> {
    let link = ShareLinkId(path(link)?);
    let w = state.services.sharing.revoke_share_link(&ctx, link).await?;
    Ok(Json(json!({ "change": to_json(&w.change)? })))
}

/// The body of `resolveShareLink`.
#[derive(Debug, Deserialize)]
pub struct ResolveBody {
    pub token: String,
    #[serde(default)]
    pub password: Option<String>,
}

/// Open a share link. `POST /v1/share-links/resolve` (operationId `resolveShareLink`). No
/// sign-in. Returns the node and a short-lived access token (`typ` `share_link`) whose scope is
/// the link's node, role and expiry. The access token is a bearer secret, so the answer says
/// `Cache-Control: no-store`.
pub async fn resolve_share_link(
    State(state): State<AppState>,
    b: Result<Json<ResolveBody>, JsonRejection>,
) -> ApiResult<([(axum::http::HeaderName, &'static str); 1], Json<Value>)> {
    let b = body(b)?;
    let (tenant, node, link) = state
        .services
        .sharing
        .resolve_share_link(&b.token, b.password.as_deref())
        .await?;
    let now = ruum_core::now();
    let mut exp = now.unix_timestamp() + LINK_ACCESS_TOKEN_SECONDS;
    if let Some(t) = link.expires_at {
        exp = exp.min(t.unix_timestamp());
    }
    let expires_in = (exp - now.unix_timestamp()).max(1);
    let claims = AccessClaims {
        iss: state.services.tokens.issuer().to_string(),
        aud: state.services.tokens.audience().to_string(),
        typ: TokenType::ShareLink,
        sub: link.id.0,
        tid: Some(tenant),
        obo: None,
        agent: None,
        share_link: Some(link.id),
        scope: Some(link_scope(&link)),
        iat: now.unix_timestamp(),
        exp,
        jti: Uuid::now_v7(),
    };
    let access_token = state.services.tokens.issue(&claims)?;
    let role: ShareLinkRole = link.role;
    Ok((
        NO_STORE,
        Json(json!({
            "tenant_id": tenant,
            "node": to_json(&node)?,
            "role": role,
            "access_token": access_token,
            "expires_in": expires_in,
        })),
    ))
}

/// The query of `listSharedWithMe`.
#[derive(Debug, Default, Deserialize)]
pub struct SharedParams {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    /// Check for email grants to bind now, also within the 60 seconds after the last check
    /// (the item page of a share email; decision 0003-2). Web sessions only.
    #[serde(default)]
    pub check_email_grants: bool,
}

/// Shared with me. `GET /v1/shared-with-me` (operationId `listSharedWithMe`).
pub async fn list_shared_with_me(
    State(state): State<AppState>,
    crate::auth::Principal(who): crate::auth::Principal,
    q: Result<Query<SharedParams>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let Query(params) = q.map_err(|e| {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, format!("bad query parameters: {e}"))
                .with_hint("see the parameters of this operation in contracts/openapi.yaml"),
        )
    })?;
    // A web session binds pending email grants first (decision 0003-2 (b)); agents, app
    // passwords and tokens never do.
    crate::routes::auth::bind_for_session(&state, &who, params.check_email_grants).await;
    let page_req = PageRequest {
        cursor: params.cursor.map(Cursor),
        limit: params.limit,
    };
    // No `Ruum-Tenant` header (the list spans every tenant of the user). Bound credentials
    // (agents) use their tenant; for a user the context tenant is not read (the user's
    // memberships decide), so the nil tenant stands in.
    let ctx = match who.bound_tenant {
        Some(_) => {
            ruum_core::identity::auth::context_for(&state.services, &who, None, None).await?
        }
        None => Context {
            tenant: ruum_core::TenantId(uuid::Uuid::nil()),
            actor: who.actor,
            scope: who.scope.clone(),
            idempotency_key: None,
        },
    };
    let p = state
        .services
        .sharing
        .shared_with_me(&ctx, page_req)
        .await?;
    Ok(Json(to_json(&p)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_reads_revisions() {
        let mut h = HeaderMap::new();
        assert_eq!(if_match(&h).unwrap(), None);
        h.insert(axum::http::header::IF_MATCH, "\"7\"".parse().unwrap());
        assert_eq!(if_match(&h).unwrap(), Some(7));
        h.insert(axum::http::header::IF_MATCH, "W/\"8\"".parse().unwrap());
        assert_eq!(if_match(&h).unwrap(), Some(8));
        h.insert(axum::http::header::IF_MATCH, "x".parse().unwrap());
        assert!(if_match(&h).is_err());
    }

    #[test]
    fn link_urls_keep_the_token_out_of_the_path() {
        assert_eq!(
            share_link_url("https://ruum.localhost/", "ruum_link_abc"),
            "https://ruum.localhost/s#ruum_link_abc"
        );
    }

    /// `createShareLink` with an `Idempotency-Key`: the answer holds the link token, so it says
    /// `Cache-Control: no-store`, the `idempotency_keys` row keeps no `ruum_link_` token, and the
    /// retry gets `409 conflict` (decision 0001-7). Postgres stores; the nodes area is not
    /// needed, because the personal tenant's root row exists.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_share_link_token_is_never_kept_for_a_retry(pool: sqlx::PgPool) {
        use crate::routes::auth::tests::{call, sign_in};
        use axum::http::Method;
        use ruum_core::identity::memory::MemoryOidcClient;
        use ruum_core::identity::setup::{IdentitySettings, install};
        use std::sync::Arc;

        let mut s = ruum_core::Services::in_memory();
        let settings = IdentitySettings {
            public_url: "https://ruum.localhost".into(),
            ..IdentitySettings::default()
        };
        install(&mut s, &settings, Some(pool.clone())).unwrap();
        let oidc = Arc::new(MemoryOidcClient::default());
        s.oidc = oidc.clone();
        s.journal = Arc::new(ruum_core::journal::postgres::PgJournal::new(pool.clone()));
        s.sharing = Arc::new(ruum_core::sharing::postgres::PgSharingStore::new(
            pool.clone(),
            s.authz.clone(),
            s.nodes.clone(),
        ));
        let app = crate::router(AppState::new(s, crate::ApiConfig::default()));
        let (session, csrf) = sign_in(&app, &oidc, "links@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let tenants = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let tenant = &tenants.body["items"][0]["tenant"];
        let tid = tenant["id"].as_str().unwrap().to_string();
        let root = tenant["root_node_id"].as_str().unwrap().to_string();
        let headers = [
            ("cookie", cookie.as_str()),
            ("ruum-csrf", csrf.as_str()),
            ("ruum-tenant", tid.as_str()),
            ("idempotency-key", "create-link-0001"),
        ];
        let uri = format!("/v1/nodes/{root}/share-links");
        let body = json!({ "role": "view" });
        let first = call(&app, Method::POST, &uri, &headers, Some(body.clone())).await;
        assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
        assert_eq!(first.headers["cache-control"], "no-store");
        let token = first.body["share_link"]["token"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(token.starts_with(ruum_core::sharing::rules::LINK_TOKEN_PREFIX));
        // The retry does not see the token again.
        let retry = call(&app, Method::POST, &uri, &headers, Some(body)).await;
        assert_eq!(retry.status, StatusCode::CONFLICT, "{}", retry.body);
        assert_eq!(retry.body["error"]["code"], "conflict");
        assert!(!retry.body.to_string().contains("ruum_link_"));
        // No row of the table holds the token.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let rows: Vec<(Option<i16>, Option<Vec<u8>>)> =
            sqlx::query_as("select status_code, response_body from idempotency_keys")
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, Some(409));
        let stored = String::from_utf8_lossy(rows[0].1.as_deref().unwrap_or_default());
        assert!(!stored.contains("ruum_link_"), "{stored}");
        assert!(!stored.contains(&token));
    }

    /// Card IDEMP-1 (WEB-3): a share link without a password opens in a browser that still holds
    /// the cookie of an ended session, also with an `Idempotency-Key`.
    #[tokio::test]
    async fn a_share_link_opens_with_an_ended_session() {
        use crate::routes::auth::tests::{call, sign_in};
        use axum::http::Method;
        use ruum_core::identity::memory::MemoryOidcClient;
        use std::sync::Arc;

        let mut s = ruum_core::Services::in_memory();
        let oidc = Arc::new(MemoryOidcClient::default());
        s.oidc = oidc.clone();
        let app = crate::router(AppState::new(s, crate::ApiConfig::default()));
        let (session, csrf) = sign_in(&app, &oidc, "mari@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let mut headers = vec![("cookie", cookie.as_str()), ("ruum-csrf", csrf.as_str())];
        let tenants = call(&app, Method::GET, "/v1/tenants", &headers, None).await;
        let tenant = &tenants.body["items"][0]["tenant"];
        let tid = tenant["id"].as_str().unwrap();
        let root = tenant["root_node_id"].as_str().unwrap();
        headers.push(("ruum-tenant", tid));
        let made = call(
            &app,
            Method::POST,
            &format!("/v1/nodes/{root}/share-links"),
            &headers,
            Some(json!({ "role": "view" })),
        )
        .await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let token = made.body["share_link"]["token"].as_str().unwrap();
        headers.pop();
        let out = call(&app, Method::POST, "/v1/auth/logout", &headers, None).await;
        assert_eq!(out.status, StatusCode::OK, "{}", out.body);
        let me = call(&app, Method::GET, "/v1/me", &headers, None).await;
        assert_eq!(me.status, StatusCode::UNAUTHORIZED, "the session has ended");
        headers.push(("idempotency-key", "resolve-key-0001"));
        let opened = call(
            &app,
            Method::POST,
            "/v1/share-links/resolve",
            &headers,
            Some(json!({ "token": token })),
        )
        .await;
        assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
        assert!(opened.body["access_token"].is_string());
    }

    /// Share-link access tokens take `iss` and `aud` from the token issuer, so a trailing slash
    /// in `ApiConfig::public_url` still produces a bearer token accepted by authenticated routes.
    #[tokio::test]
    async fn share_link_token_works_when_public_url_has_trailing_slash() {
        use crate::routes::auth::tests::{call, sign_in};
        use axum::http::Method;
        use ruum_core::identity::memory::MemoryOidcClient;
        use ruum_core::identity::tokens::JwtTokenIssuer;
        use std::sync::Arc;

        let mut s = ruum_core::Services::in_memory();
        let oidc = Arc::new(MemoryOidcClient::default());
        s.oidc = oidc.clone();
        s.tokens = Arc::new(JwtTokenIssuer::generate(
            "https://ruum.localhost/",
            "https://ruum.localhost/",
        ));
        let cfg = crate::ApiConfig {
            public_url: "https://ruum.localhost/".into(),
            ..crate::ApiConfig::default()
        };
        let app = crate::router(AppState::new(s, cfg));
        let (session, csrf) = sign_in(&app, &oidc, "slash@example.test").await;
        let cookie = format!("ruum_session={session}; ruum_csrf={csrf}");
        let tenants = call(
            &app,
            Method::GET,
            "/v1/tenants",
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
        let tenant = &tenants.body["items"][0]["tenant"];
        let tid = tenant["id"].as_str().unwrap().to_string();
        let root = tenant["root_node_id"].as_str().unwrap().to_string();
        let made = call(
            &app,
            Method::POST,
            &format!("/v1/nodes/{root}/share-links"),
            &[
                ("cookie", cookie.as_str()),
                ("ruum-csrf", csrf.as_str()),
                ("ruum-tenant", tid.as_str()),
            ],
            Some(json!({ "role": "view" })),
        )
        .await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let token = made.body["share_link"]["token"].as_str().unwrap();

        let resolved = call(
            &app,
            Method::POST,
            "/v1/share-links/resolve",
            &[],
            Some(json!({ "token": token })),
        )
        .await;
        assert_eq!(resolved.status, StatusCode::OK, "{}", resolved.body);
        let bearer = format!("Bearer {}", resolved.body["access_token"].as_str().unwrap());

        let node = call(
            &app,
            Method::GET,
            &format!("/v1/nodes/{root}"),
            &[
                ("authorization", bearer.as_str()),
                ("ruum-tenant", tid.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(node.status, StatusCode::OK, "{}", node.body);
    }

    /// Card SHAREADDR: the answers to a guest who shares, by ID or by address, do not say whether a
    /// mail was queued; the answers to a member do.
    #[tokio::test]
    async fn a_guest_does_not_learn_whether_a_person_gets_mail() {
        use crate::routes::auth::tests::{call, sign_in};
        use axum::http::Method;
        use ruum_core::identity::memory::MemoryOidcClient;
        use std::sync::Arc;

        let mut s = ruum_core::Services::in_memory();
        let oidc = Arc::new(MemoryOidcClient::default());
        s.oidc = oidc.clone();
        let app = crate::router(AppState::new(s, crate::ApiConfig::default()));
        let (sa, ca) = sign_in(&app, &oidc, "ann@example.test").await;
        let ann = format!("ruum_session={sa}; ruum_csrf={ca}");
        let me = call(&app, Method::GET, "/v1/me", &[("cookie", &ann)], None).await;
        let ann_id = me.body["user"]["id"].clone();
        let tenants = call(&app, Method::GET, "/v1/tenants", &[("cookie", &ann)], None).await;
        let tenant = &tenants.body["items"][0]["tenant"];
        let tid = tenant["id"].as_str().unwrap();
        let uri = format!(
            "/v1/nodes/{}/grants",
            tenant["root_node_id"].as_str().unwrap()
        );
        let share = async |cookie: &str, csrf: &str, grantee: Value| {
            let headers = [
                ("cookie", cookie),
                ("ruum-csrf", csrf),
                ("ruum-tenant", tid),
            ];
            let body = json!({ "grantee": grantee, "role": "manage" });
            let r = call(&app, Method::POST, &uri, &headers, Some(body)).await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
            r.body
        };
        let to_ben = json!({ "type": "email", "email": "ben@example.test" });
        assert!(share(&ann, &ca, to_ben).await["notified"].is_boolean());
        let (sb, cb) = sign_in(&app, &oidc, "ben@example.test").await;
        let ben = format!("ruum_session={sb}; ruum_csrf={cb}");
        let by_id = json!({ "type": "user", "id": ann_id });
        let answer = share(&ben, &cb, by_id).await;
        assert!(answer.get("notified").is_none(), "{answer}");
        assert_eq!(answer["grant"]["grantee"]["id"], ann_id);
        let typed = json!({ "type": "email", "email": "eve@example.test" });
        let answer = share(&ben, &cb, typed).await;
        assert!(answer.get("notified").is_none(), "{answer}");
    }

    /// Email grants that bind (decision 0003-2) over HTTP, on the in-memory services: a share
    /// by email answers `notified`; the next sign-in binds it and makes the person a guest; a
    /// guest's share to a signed-in person waits for the 60-second throttle of `getMe`, which
    /// `listSharedWithMe?check_email_grants=true` skips; a bearer token never binds.
    #[tokio::test]
    async fn email_grants_bind_in_web_sessions_only() {
        use crate::routes::auth::tests::{call, sign_in};
        use axum::http::Method;
        use ruum_core::identity::memory::MemoryOidcClient;
        use std::sync::Arc;

        let mut s = ruum_core::Services::in_memory();
        let oidc = Arc::new(MemoryOidcClient::default());
        s.oidc = oidc.clone();
        let tokens = s.tokens.clone();
        let app = crate::router(AppState::new(s, crate::ApiConfig::default()));
        let session = |sess: &str, csrf: &str| {
            (
                format!("ruum_session={sess}; ruum_csrf={csrf}"),
                csrf.to_string(),
            )
        };

        // Ann shares her root with Ben's email; Ben has no account yet.
        let (sa, ca) = sign_in(&app, &oidc, "ann@example.test").await;
        let (ann, ann_csrf) = session(&sa, &ca);
        let tenants = call(&app, Method::GET, "/v1/tenants", &[("cookie", &ann)], None).await;
        let tenant = &tenants.body["items"][0]["tenant"];
        let tid = tenant["id"].as_str().unwrap().to_string();
        let root = tenant["root_node_id"].as_str().unwrap().to_string();
        let ann_h = [
            ("cookie", ann.as_str()),
            ("ruum-csrf", ann_csrf.as_str()),
            ("ruum-tenant", tid.as_str()),
        ];
        let r = call(
            &app,
            Method::POST,
            &format!("/v1/nodes/{root}/grants"),
            &ann_h,
            Some(json!({ "grantee": { "type": "email", "email": "ben@example.test" }, "role": "view" })),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        assert_eq!(r.body["grant"]["grantee"]["type"], "email");
        assert_eq!(r.body["notified"], true);
        let r = call(
            &app,
            Method::POST,
            &format!("/v1/nodes/{root}/grants"),
            &ann_h,
            Some(json!({ "grantee": { "type": "email", "email": "eve@example.test" }, "role": "view", "notify": false })),
        )
        .await;
        assert_eq!(r.body["notified"], false);

        // Ben signs in: the grant binds and Ben is a guest of Ann's space.
        let (sb, cb) = sign_in(&app, &oidc, "ben@example.test").await;
        let (ben, ben_csrf) = session(&sb, &cb);
        let ben_h = [
            ("cookie", ben.as_str()),
            ("ruum-csrf", ben_csrf.as_str()),
            ("ruum-tenant", tid.as_str()),
        ];
        let r = call(
            &app,
            Method::GET,
            &format!("/v1/nodes/{root}"),
            &ben_h,
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);

        // Ann makes a folder and gives Ben (a guest now) manage on it: by email, Ann gets a
        // user grant, because Ben is a person of the space (rule (a)).
        let r = call(
            &app,
            Method::POST,
            "/v1/nodes",
            &ann_h,
            Some(json!({ "parent_id": root, "name": "Plans", "kind": "folder" })),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        let folder = r.body["node"]["id"].as_str().unwrap().to_string();
        let r = call(
            &app,
            Method::POST,
            &format!("/v1/nodes/{folder}/grants"),
            &ann_h,
            Some(json!({ "grantee": { "type": "email", "email": "BEN@example.test" }, "role": "manage", "notify": false })),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        assert_eq!(r.body["grant"]["grantee"]["type"], "user");

        // Dan signs in (no grant yet). Then Ben, a guest, shares the folder with Dan's email:
        // always an email grant (rule (a')).
        let (sd, cd) = sign_in(&app, &oidc, "dan@example.test").await;
        let (dan, dan_csrf) = session(&sd, &cd);
        let r = call(
            &app,
            Method::POST,
            &format!("/v1/nodes/{folder}/grants"),
            &ben_h,
            Some(json!({ "grantee": { "type": "email", "email": "dan@example.test" }, "role": "view" })),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        assert_eq!(r.body["grant"]["grantee"]["type"], "email");
        let dan_h = [
            ("cookie", dan.as_str()),
            ("ruum-csrf", dan_csrf.as_str()),
            ("ruum-tenant", tid.as_str()),
        ];
        // getMe within 60 seconds of the sign-in does not check again.
        let me = call(
            &app,
            Method::GET,
            "/v1/me",
            &[("cookie", dan.as_str())],
            None,
        )
        .await;
        assert_eq!(me.status, StatusCode::OK);
        let dan_id = me.body["user"]["id"].as_str().unwrap().to_string();
        let r = call(
            &app,
            Method::GET,
            &format!("/v1/nodes/{folder}"),
            &dan_h,
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
        // A bearer token never binds, also with the parameter.
        let token = ruum_core::identity::issue_user_token(
            tokens.as_ref(),
            ruum_core::UserId(dan_id.parse().unwrap()),
            600,
        )
        .unwrap();
        let bearer = format!("Bearer {token}");
        let r = call(
            &app,
            Method::GET,
            "/v1/shared-with-me?check_email_grants=true",
            &[("authorization", bearer.as_str())],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.body["items"].as_array().unwrap().len(), 0);
        let r = call(
            &app,
            Method::GET,
            "/v1/me",
            &[("authorization", bearer.as_str())],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        let r = call(
            &app,
            Method::GET,
            &format!("/v1/nodes/{folder}"),
            &dan_h,
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
        // The item page of the share email forces the check: Dan gets the folder.
        let r = call(
            &app,
            Method::GET,
            "/v1/shared-with-me?check_email_grants=true",
            &[("cookie", dan.as_str())],
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.body["items"][0]["node"]["id"], folder.as_str());
        let r = call(
            &app,
            Method::GET,
            &format!("/v1/nodes/{folder}"),
            &dan_h,
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }

    #[test]
    fn sharing_body_tells_null_from_missing() {
        let b: NodeSharingBody = serde_json::from_str(r#"{"editors_can_share":null}"#).unwrap();
        assert_eq!(b.editors_can_share, Some(None));
        let b: NodeSharingBody = serde_json::from_str("{}").unwrap();
        assert_eq!(b.editors_can_share, None);
        let b: NodeSharingBody = serde_json::from_str(r#"{"editors_can_share":false}"#).unwrap();
        assert_eq!(b.editors_can_share, Some(Some(false)));
    }
}
