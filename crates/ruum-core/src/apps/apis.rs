//! Partner API keys for external app APIs (card B-3a; design 9.10; `docs/STEP3.md` "Apps calling
//! apps" and "Partner API keys"; decision 0006-10 and 0006-19): `listAppApiKeys`,
//! `createAppApiKey`, `revokeAppApiKey`, and the live-manifest API checks that the gateway uses.
//!
//! # Rules
//!
//! - **Creation (`createAppApiKey`)**: users only (`403 user_required` for agents and share
//!   links), `manage` on the app node. The target API must be declared in the **live** manifest
//!   with `visibility: external`, `protocol: http` and `"partners"` in `audience`. Every requested
//!   scope must belong to that API's `scopes`. Rate limit: 1 to 6,000 requests per minute (default
//!   60). Expiry: 1 to 365 days (default 90).
//! - **Key format and hashing**: `ruum_appkey_` followed by 52 lower-case RFC 4648 base32
//!   characters (`[a-z2-7]`, encoding 256 random bits from the OS CSPRNG — well above the 128-bit
//!   minimum). Because the key has 256 bits of high-entropy randomness, storing its unsalted
//!   SHA-256 digest (`app_api_keys.key_hash`) is safe against offline brute force. The full secret
//!   is returned once in `AppApiKeyCreated.secret`; only the hash and the 18-character display
//!   prefix (`ruum_appkey_` + 6 characters, which matches the table check and does not trip the
//!   `.gitleaks.toml` rule `ruum_appkey_[A-Za-z0-9]{22,}`) are stored.
//! - **Listing (`listAppApiKeys`)**: `manage` on the app (agents with `manage` may list; share
//!   links get `403 user_required`). Never returns the secret or its hash.
//! - **Revocation (`revokeAppApiKey`)**: `manage` on the app (agents with `manage` may revoke;
//!   share links get `403 user_required`). Idempotent on an already-revoked key (no duplicate
//!   journal entry). Writes `app.api_key_revoked` on transition.
//! - **Last use (`last_used_at`)**: updated at most once per minute per key
//!   ([`LAST_USED_MIN_INTERVAL`]), never on every request.
//! - **Purge ([`ApiKeyPurge`])**: deletes all key rows of an app before the provider deletes the
//!   app row (`app_api_keys` references `apps`).

pub mod memory;
pub mod postgres;

#[cfg(test)]
pub(crate) mod conformance;
#[cfg(test)]
mod tests;

use super::{AppService, refuse_share_link};
use crate::actor::{Actor, Context};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId};
use crate::journal::Written;
use crate::paging::{Cursor, Page, PageRequest};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use uuid::Uuid;

/// The visible prefix of every partner API key (decision 0006-19, `.gitleaks.toml`).
pub const PARTNER_KEY_PREFIX: &str = "ruum_appkey_";

/// How many random characters follow [`PARTNER_KEY_PREFIX`] in the stored display prefix
/// (`app_api_keys.prefix` check: `^ruum_appkey_[A-Za-z0-9]{6}$`).
pub const DISPLAY_PREFIX_RANDOM_LEN: usize = 6;

/// Random bytes in each generated partner key (256 random bits >= 128-bit requirement).
pub const SECRET_RANDOM_BYTES: usize = 32;

/// Default rate limit per minute (`CreateAppApiKeyRequest.rate_limit_per_minute`).
pub const DEFAULT_RATE_LIMIT_PER_MINUTE: i32 = 60;
/// Minimum rate limit per minute.
pub const MIN_RATE_LIMIT_PER_MINUTE: i32 = 1;
/// Maximum rate limit per minute.
pub const MAX_RATE_LIMIT_PER_MINUTE: i32 = 6000;

/// Default key expiry in days (`CreateAppApiKeyRequest.expires_in_days`).
pub const DEFAULT_EXPIRES_IN_DAYS: i32 = 90;
/// Minimum key expiry in days.
pub const MIN_EXPIRES_IN_DAYS: i32 = 1;
/// Maximum key expiry in days.
pub const MAX_EXPIRES_IN_DAYS: i32 = 365;

/// Maximum character length of a partner key name.
pub const MAX_NAME_LEN: usize = 100;

/// Maximum number of active (non-revoked, unexpired) partner API keys per app.
/// Apps that already have more keep their existing keys; only creating a new key is refused.
pub const MAX_ACTIVE_API_KEYS_PER_APP: usize = 50;

pub(crate) fn active_key_limit_error() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::QuotaExceeded,
            format!(
                "this app already has the maximum of {MAX_ACTIVE_API_KEYS_PER_APP} active \
                 partner API keys"
            ),
        )
        .with_hint("revoke an unused partner API key before creating a new one"),
    )
}

/// Minimum interval between `last_used_at` updates for one key (at most once a minute).
pub const LAST_USED_MIN_INTERVAL: time::Duration = time::Duration::minutes(1);

/// Maximum entries in the in-process `last_used_at` throttle map before pruning.
const TOUCH_CACHE_MAX: usize = 50_000;

/// Lower-case RFC 4648 base32 alphabet (`[a-z2-7]`, a subset of `[A-Za-z0-9]`).
const BASE32_LOWER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// Encodes `bytes` in unpadded lower-case RFC 4648 base32 (`[a-z2-7]`).
/// For 32 bytes (256 bits) this produces 52 characters, every one in `[A-Za-z0-9]`.
pub fn encode_base32_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buf >> bits) & 0x1f) as usize;
            out.push(BASE32_LOWER[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buf << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_LOWER[idx] as char);
    }
    out
}

/// A freshly generated partner API key: the one-time secret, its display prefix, and its SHA-256.
/// Its `Debug` output never shows the secret (Kimi review of B-3a, finding 4).
#[derive(Clone)]
pub struct GeneratedKey {
    pub secret: String,
    pub prefix: String,
    pub key_hash: [u8; 32],
}

impl std::fmt::Debug for GeneratedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedKey")
            .field("secret", &"[redacted]")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// Generates a new partner API key with 256 random bits from the OS CSPRNG.
///
/// The secret is `ruum_appkey_` + 52 lower-case base32 characters (`[a-z2-7]`), so:
/// - It carries 256 random bits (above the 128-bit minimum; SHA-256 is enough to store it).
/// - It always matches `.gitleaks.toml` (`ruum_appkey_[A-Za-z0-9]{22,}`).
/// - Its stored display prefix (`ruum_appkey_` + 6 characters) always satisfies the Postgres check
///   `^ruum_appkey_[A-Za-z0-9]{6}$` and does not match the gitleaks rule.
pub fn generate_partner_key() -> GeneratedKey {
    let random = crate::identity::secret::random_bytes();
    let encoded = encode_base32_lower(&random);
    let secret = format!("{PARTNER_KEY_PREFIX}{encoded}");
    let prefix = format!(
        "{PARTNER_KEY_PREFIX}{}",
        &encoded[..DISPLAY_PREFIX_RANDOM_LEN]
    );
    let key_hash = crate::identity::secret::sha256(&secret);
    GeneratedKey {
        secret,
        prefix,
        key_hash,
    }
}

// ---------------------------------------------------------------------------- manifest APIs

/// One API declared in `app.yaml` (`apis.<name>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestApi {
    pub name: String,
    pub visibility: String,
    pub protocol: String,
    pub scopes: Vec<String>,
    /// Scopes granted to a preview of a calling app (`app.schema.json`: empty when omitted).
    pub preview_scopes: Vec<String>,
    /// Optional app role whose active holders may grant scopes besides `manage`.
    pub granted_by: Option<String>,
    /// Audience of an `external` API (`app.schema.json`: defaults to `["users"]`).
    pub audience: Vec<String>,
}

impl ManifestApi {
    /// Whether partners with API keys may call this API.
    pub fn allows_partners(&self) -> bool {
        self.visibility == "external"
            && self.protocol == "http"
            && self.audience.iter().any(|a| a == "partners")
    }

    /// Whether bound apps of the same tenant may call this API over HTTP (internal gateway).
    pub fn allows_app_bindings(&self) -> bool {
        self.protocol == "http" && matches!(self.visibility.as_str(), "internal" | "external")
    }

    /// Whether bound apps may mint a short-lived `app_binding` token for this API at the gateway.
    pub fn allows_external_binding_tokens(&self) -> bool {
        self.visibility == "external" && self.protocol == "http"
    }
}

/// `^[a-z][a-z0-9_]{0,31}$` (API name pattern of `app.schema.json` and `openapi.yaml`).
pub fn valid_api_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `^[a-z][a-z0-9_.]{0,63}$` (scope pattern of `app.schema.json` and `openapi.yaml`).
pub fn valid_scope_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'.')
}

/// Parses all declared APIs of a manifest, sorted by name.
pub fn manifest_apis(manifest: &Value) -> Vec<ManifestApi> {
    let Some(apis) = manifest.get("apis").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out: Vec<ManifestApi> = apis
        .iter()
        .filter(|(name, _)| valid_api_name(name))
        .map(|(name, a)| {
            let visibility = a
                .get("visibility")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let protocol = a
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let scopes = a
                .get("scopes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let preview_scopes = a
                .get("preview_scopes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let granted_by = a
                .get("granted_by")
                .and_then(Value::as_str)
                .map(str::to_string);
            let audience = a
                .get("audience")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_else(|| vec!["users".to_string()]);
            ManifestApi {
                name: name.clone(),
                visibility,
                protocol,
                scopes,
                preview_scopes,
                granted_by,
                audience,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Finds a declared API by name in `manifest`.
pub fn find_manifest_api(manifest: &Value, api: &str) -> Option<ManifestApi> {
    manifest_apis(manifest).into_iter().find(|a| a.name == api)
}

// ---------------------------------------------------------------------------- rows & views

/// A stored row of `app_api_keys`. Never serialized directly to API callers (holds `key_hash`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKeyRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub app_id: NodeId,
    pub name: String,
    pub prefix: String,
    pub key_hash: [u8; 32],
    pub api: String,
    pub scopes: Vec<String>,
    pub rate_limit_per_minute: i32,
    pub expires_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
    pub created_by: UserId,
    pub created_at: OffsetDateTime,
    pub revoked_at: Option<OffsetDateTime>,
    pub revoked_by: Option<Actor>,
}

impl ApiKeyRow {
    /// Renders the public API view (`AppApiKey`), without the hash.
    pub fn view(&self) -> AppApiKeyView {
        AppApiKeyView {
            id: self.id,
            name: self.name.clone(),
            prefix: self.prefix.clone(),
            api: self.api.clone(),
            scopes: self.scopes.clone(),
            rate_limit_per_minute: self.rate_limit_per_minute,
            expires_at: self.expires_at,
            last_used_at: self.last_used_at,
            created_by: Actor::user(self.created_by),
            created_at: self.created_at,
            revoked_at: self.revoked_at,
        }
    }
}

/// A new partner API key row to insert.
#[derive(Clone, Debug)]
pub struct NewApiKey {
    pub id: Uuid,
    pub app_id: NodeId,
    pub name: String,
    pub prefix: String,
    pub key_hash: [u8; 32],
    pub api: String,
    pub scopes: Vec<String>,
    pub rate_limit_per_minute: i32,
    pub created_at: OffsetDateTime,
    pub expires_at: OffsetDateTime,
    pub created_by: UserId,
}

/// `AppApiKey` of `contracts/openapi.yaml`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppApiKeyView {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    pub api: String,
    pub scopes: Vec<String>,
    pub rate_limit_per_minute: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    pub created_by: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

/// `AppApiKeyCreated` of `contracts/openapi.yaml`. Its `Debug` output never shows the secret.
#[derive(Clone, PartialEq, Serialize)]
pub struct AppApiKeyCreated {
    pub key: AppApiKeyView,
    pub secret: String,
}

impl std::fmt::Debug for AppApiKeyCreated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppApiKeyCreated")
            .field("key", &self.key)
            .field("secret", &"[redacted]")
            .finish()
    }
}

fn default_rate_limit() -> i32 {
    DEFAULT_RATE_LIMIT_PER_MINUTE
}

fn default_expires_in_days() -> i32 {
    DEFAULT_EXPIRES_IN_DAYS
}

/// `CreateAppApiKeyRequest` of `contracts/openapi.yaml`.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateAppApiKey {
    pub name: String,
    pub api: String,
    pub scopes: Vec<String>,
    #[serde(default = "default_rate_limit")]
    pub rate_limit_per_minute: i32,
    #[serde(default = "default_expires_in_days")]
    pub expires_in_days: i32,
}

/// The journal payload of `app.api_key_created` (`contracts/events/app.api_key_created.schema.json`).
pub fn created_event_data(row: &ApiKeyRow) -> Value {
    let expires_at = row
        .expires_at
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    serde_json::json!({
        "credential_id": row.id,
        "api": row.api,
        "scopes": row.scopes,
        "expires_at": expires_at,
    })
}

/// The journal payload of `app.api_key_revoked` (`contracts/events/app.api_key_revoked.schema.json`).
pub fn revoked_event_data(row: &ApiKeyRow) -> Value {
    serde_json::json!({
        "credential_id": row.id,
        "api": row.api,
    })
}

/// The cursor of an API key page: the ID of the last key.
pub fn key_cursor(id: Uuid) -> Cursor {
    crate::sharing::rules::id_cursor(id)
}

/// The position of an API key cursor.
pub fn parse_key_cursor(c: &Cursor) -> Result<Uuid> {
    crate::sharing::rules::parse_id_cursor(c)
}

// ---------------------------------------------------------------------------- store trait

/// Tenant-scoped storage of `app_api_keys` (migration 0011).
///
/// Every method takes a `TenantId` (or `Context`) and filters by `tenant_id` inside a tenant
/// transaction (forced row-level security). Cross-tenant lookup by hash lives exclusively in
/// migration 0034's `ruum_partner_key_lookup`, executed only by the gateway.
#[async_trait]
pub trait ApiKeyStore: Send + Sync {
    /// Inserts a partner API key and writes `app.api_key_created` in the same transaction.
    async fn insert(&self, ctx: &Context, key: NewApiKey) -> Result<Written<ApiKeyRow>>;

    /// Reads one key in `tenant` by ID (for the core's internal gateway API).
    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<ApiKeyRow>>;

    /// Lists all keys of `app` in `tenant` (active and revoked), oldest first, paged by ID.
    async fn list(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<ApiKeyRow>>;

    /// Revokes key `id` of `app` in `ctx.tenant`.
    ///
    /// - `Ok(None)`: no key with `(ctx.tenant, app, id)`.
    /// - `Ok(Some(None))`: already revoked (idempotent; no duplicate journal entry).
    /// - `Ok(Some(Some(written)))`: revoked now, with its `app.api_key_revoked` journal entry.
    async fn revoke(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<Option<Written<ApiKeyRow>>>>;

    /// Updates `last_used_at` to `at` only when it is null or at least [`LAST_USED_MIN_INTERVAL`]
    /// older than `at`. Returns whether the row was updated.
    async fn touch_last_used(&self, tenant: TenantId, id: Uuid, at: OffsetDateTime)
    -> Result<bool>;

    /// Deletes all partner API keys of `app` in `tenant` (app purge).
    async fn remove_app(&self, tenant: TenantId, app: NodeId) -> Result<usize>;
}

/// Purge hook that removes an app's partner API keys before the provider deletes the app row.
pub struct ApiKeyPurge {
    store: Arc<dyn ApiKeyStore>,
}

impl ApiKeyPurge {
    pub fn new(store: Arc<dyn ApiKeyStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl super::provider::PurgeHook for ApiKeyPurge {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.store.remove_app(tenant, app).await.map(|_| ())
    }
}

/// In-process throttle so `touch_api_key_last_used` hits the store at most once per minute per key.
#[derive(Default)]
pub(crate) struct LastUsedThrottle {
    seen: Mutex<HashMap<(TenantId, Uuid), Instant>>,
}

impl LastUsedThrottle {
    /// Returns true if `key` may be touched now (not touched within the last 60 seconds).
    pub(crate) fn allow(&self, tenant: TenantId, id: Uuid) -> bool {
        let now = Instant::now();
        let min = Duration::from_secs(60);
        let mut map = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= TOUCH_CACHE_MAX {
            map.retain(|_, at| now.duration_since(*at) < min);
            if map.len() >= TOUCH_CACHE_MAX {
                map.clear();
            }
        }
        if let Some(prev) = map.get(&(tenant, id))
            && now.duration_since(*prev) < min
        {
            return false;
        }
        map.insert((tenant, id), now);
        true
    }
}

// ---------------------------------------------------------------------------- validation helpers

fn bad(message: impl Into<String>, pointer: impl Into<String>) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message).with_hint(pointer))
}

fn validate_create(req: &CreateAppApiKey) -> Result<(String, Vec<String>)> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(bad(
            format!("the key name must have 1 to {MAX_NAME_LEN} characters"),
            "/name",
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(bad(
            "the key name must not contain control characters",
            "/name",
        ));
    }
    if !valid_api_name(&req.api) {
        return Err(bad(
            "the API name must start with a lower-case letter and hold lower-case letters, digits \
             and underscores (1 to 32 characters)",
            "/api",
        ));
    }
    if req.scopes.is_empty() {
        return Err(bad("name at least one scope", "/scopes"));
    }
    if req.scopes.len() > 50 {
        return Err(bad("at most 50 scopes per key", "/scopes"));
    }
    let mut seen = BTreeSet::new();
    let mut scopes = Vec::with_capacity(req.scopes.len());
    for (i, scope) in req.scopes.iter().enumerate() {
        if !valid_scope_name(scope) {
            return Err(bad(
                // Never echo the value: a pasted key would come back in the answer (Kimi review
                // of B-3a, minor finding).
                "this scope is not a valid scope name",
                format!("/scopes/{i}"),
            ));
        }
        if seen.insert(scope.as_str()) {
            scopes.push(scope.clone());
        }
    }
    if !(MIN_RATE_LIMIT_PER_MINUTE..=MAX_RATE_LIMIT_PER_MINUTE).contains(&req.rate_limit_per_minute)
    {
        return Err(bad(
            format!(
                "rate_limit_per_minute must be between {MIN_RATE_LIMIT_PER_MINUTE} and \
                 {MAX_RATE_LIMIT_PER_MINUTE}"
            ),
            "/rate_limit_per_minute",
        ));
    }
    if !(MIN_EXPIRES_IN_DAYS..=MAX_EXPIRES_IN_DAYS).contains(&req.expires_in_days) {
        return Err(bad(
            format!(
                "expires_in_days must be between {MIN_EXPIRES_IN_DAYS} and {MAX_EXPIRES_IN_DAYS}"
            ),
            "/expires_in_days",
        ));
    }
    Ok((name.to_string(), scopes))
}

// ---------------------------------------------------------------------------- AppService methods

/// The live manifest of an app (`None` without a live deployment or manifest).
async fn live_manifest(svc: &AppService, tenant: TenantId, app: NodeId) -> Result<Option<Value>> {
    let store = &svc.deps().store;
    let Some(row) = store.get_app(tenant, app).await? else {
        return Ok(None);
    };
    let Some(live) = row.live_deployment_id else {
        return Ok(None);
    };
    Ok(store
        .get_deployment(tenant, app, live)
        .await?
        .and_then(|d| d.manifest))
}

impl AppService {
    /// The store of partner API keys.
    pub fn api_keys(&self) -> &Arc<dyn ApiKeyStore> {
        &self.deps().api_keys
    }

    /// The purge hook of partner API keys (register it with the provider's purge hooks).
    pub fn api_key_purge(&self) -> ApiKeyPurge {
        ApiKeyPurge::new(self.deps().api_keys.clone())
    }

    /// `listAppApiKeys`: needs `manage` on the app (agents with `manage` may list; share links
    /// get `403 user_required`). Never returns any secret or hash.
    pub async fn list_app_api_keys(
        &self,
        ctx: &Context,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<AppApiKeyView>> {
        refuse_share_link(ctx)?;
        self.app_node(ctx, app).await?;
        authz::require(
            &*self.deps().authz,
            &*self.deps().nodes,
            ctx,
            app,
            Role::Manage,
        )
        .await?;
        let p = self.api_keys().list(ctx.tenant, app, page).await?;
        Ok(Page {
            items: p.items.iter().map(ApiKeyRow::view).collect(),
            next_cursor: p.next_cursor,
        })
    }

    /// `createAppApiKey`: users only (`403 user_required` for agents and share links), needs
    /// `manage` on the app, and targets one `external` `http` API of the **live** manifest whose
    /// `audience` includes `partners`.
    pub async fn create_app_api_key(
        &self,
        ctx: &Context,
        app: NodeId,
        req: CreateAppApiKey,
    ) -> Result<Written<AppApiKeyCreated>> {
        let user_id = crate::actor::require_user_actor(ctx)?;
        let node = self.app_node(ctx, app).await?;
        authz::require(
            &*self.deps().authz,
            &*self.deps().nodes,
            ctx,
            app,
            Role::Manage,
        )
        .await?;
        if node.trashed_at.is_some() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is in the trash")
                    .with_hint("restore the app first (restoreNode)"),
            ));
        }
        if self.deps().store.get_app(ctx.tenant, app).await?.is_none() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is still being set up")
                    .with_hint("try again in a few seconds"),
            ));
        }
        let (name, scopes) = validate_create(&req)?;
        let manifest = live_manifest(self, ctx.tenant, app)
            .await?
            .ok_or_else(|| bad("the app has no live release with that API", "/api"))?;
        let api = find_manifest_api(&manifest, &req.api).ok_or_else(|| {
            bad(
                "this API is not an API of the live release of this app",
                "/api",
            )
        })?;
        if api.visibility != "external" {
            return Err(bad("partner API keys work only for external APIs", "/api"));
        }
        if api.protocol != "http" {
            return Err(bad("partner API keys work only for HTTP APIs", "/api"));
        }
        if !api.allows_partners() {
            return Err(bad("this API's audience does not include partners", "/api"));
        }
        let allowed: BTreeSet<&str> = api.scopes.iter().map(String::as_str).collect();
        for (i, scope) in scopes.iter().enumerate() {
            if !allowed.contains(scope.as_str()) {
                return Err(bad(
                    format!("this scope is not a scope of the API {}", req.api),
                    format!("/scopes/{i}"),
                ));
            }
        }
        let generated = generate_partner_key();
        let now = crate::now();
        let expires_at = now + time::Duration::days(i64::from(req.expires_in_days));
        let written = self
            .api_keys()
            .insert(
                ctx,
                NewApiKey {
                    id: Uuid::now_v7(),
                    app_id: app,
                    name,
                    prefix: generated.prefix,
                    key_hash: generated.key_hash,
                    api: req.api,
                    scopes,
                    rate_limit_per_minute: req.rate_limit_per_minute,
                    created_at: now,
                    expires_at,
                    created_by: user_id,
                },
            )
            .await?;
        Ok(Written {
            value: AppApiKeyCreated {
                key: written.value.view(),
                secret: generated.secret,
            },
            change: written.change,
        })
    }

    /// `revokeAppApiKey`: needs `manage` on the app (agents with `manage` may revoke; share links
    /// get `403 user_required`). Idempotent if already revoked.
    pub async fn revoke_app_api_key(&self, ctx: &Context, app: NodeId, key_id: Uuid) -> Result<()> {
        refuse_share_link(ctx)?;
        self.app_node(ctx, app).await?;
        authz::require(
            &*self.deps().authz,
            &*self.deps().nodes,
            ctx,
            app,
            Role::Manage,
        )
        .await?;
        match self.api_keys().revoke(ctx, app, key_id).await? {
            None => Err(Error::not_found("API key")),
            Some(_) => Ok(()),
        }
    }

    /// Resolves a partner key's state for the core's internal gateway API (`POST
    /// /internal/gateway/v1/partner-key`).
    ///
    /// Returns `None` when no key with `(tenant, key_id)` exists or the key belongs to another
    /// app than `app`. Otherwise returns the key's row,
    /// whether its API is currently open to partners in the live manifest of `app`, and the
    /// effective scopes (the intersection of the key's scopes and the live API's scopes).
    pub async fn gateway_partner_key(
        &self,
        tenant: TenantId,
        app: NodeId,
        key_id: Uuid,
    ) -> Result<Option<(ApiKeyRow, bool, Vec<String>)>> {
        let Some(row) = self.api_keys().get(tenant, key_id).await? else {
            return Ok(None);
        };
        if row.app_id != app {
            // A key of another app answers like an unknown key: nothing about it leaves the
            // core (review of B-3a, note 6).
            return Ok(None);
        }
        let Some(manifest) = live_manifest(self, tenant, app).await? else {
            return Ok(Some((row, false, Vec::new())));
        };
        let Some(api) = find_manifest_api(&manifest, &row.api) else {
            return Ok(Some((row, false, Vec::new())));
        };
        if !api.allows_partners() {
            return Ok(Some((row, false, Vec::new())));
        }
        let live_scopes: BTreeSet<&str> = api.scopes.iter().map(String::as_str).collect();
        let effective: Vec<String> = row
            .scopes
            .iter()
            .filter(|s| live_scopes.contains(s.as_str()))
            .cloned()
            .collect();
        let open = !effective.is_empty();
        Ok(Some((row, open, effective)))
    }

    /// Records a use of key `key_id` in `tenant` at most once per minute (throttled both in
    /// process and in the store).
    pub async fn touch_api_key_last_used(
        &self,
        tenant: TenantId,
        key_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<bool> {
        if !self.api_key_touches.allow(tenant, key_id) {
            return Ok(false);
        }
        self.api_keys().touch_last_used(tenant, key_id, at).await
    }
}
