//! Public database reads (card V-1b, design 9.9): `queryPublicDatabase`
//! (`POST /v1/public/tenants/{tenant_id}/databases/{node_id}/query`).
//!
//! Anonymous visitors and signed-in outsiders (and any other caller kind, including guests and
//! members of the tenant) run read-only queries against ONLY the tables and views explicitly
//! listed in a project publication's `public_schema`:
//!
//! 1. Tenant public-apps approval must be on (`404` otherwise, never leaking tenant state).
//! 2. At least one committed `project_publications` row of the tenant must list this database for
//!    the caller's audience (`public` for anyone; `signed_in` only for a signed-in Ruum user).
//!    Checking the committed store closes the outbox lag window on unpublish, move, trash or
//!    approval revocation (T-199).
//! 3. The non-inheriting SpiceDB permission `read_public_schema` (`public_schema_reader` relation)
//!    must hold for the matching subject (`anonymous:public` / `user:<id>`). Because that relation
//!    is never part of `view`, `query_read` or `parent->view`, database branches (including
//!    `data: full` branches) never become readable, and guests of the tenant gain no `Role::View`.
//! 4. The database must be a ready, live (non-branch: `branch_of.is_none()`) database.
//! 5. SQL rules: single read-only `SELECT` query (`rules::analyze` + `rules::check_public_query`);
//!    no `EXPLAIN`, no `PRAGMA`, no system catalogs, no `pg_*`/`sqlite_*`/`ruum_*` names, no
//!    tables outside `public_schema`, and no `personal`/`secret`/unconfirmed column referenced
//!    outside plain top-level `SELECT` projections (`Footprint::public_query_uses_hidden_column`).
//! 6. Execution runs as `RoleKind::MaskedRead` (read-only transaction, short timeout, low row and
//!    byte cap) and shapes results through [`postgres_mask::Lens::Public`], which ALWAYS renders
//!    `personal` and `secret` columns as the hidden-value marker (never plain text and never
//!    pseudonyms, so outsiders cannot link records). Errors are always sanitized (`manage = false`).
//!    A view column that is computed from a restricted column counts as `personal` here, also when
//!    a person confirmed it as `normal` ([`postgres_mask::ClassMap::restrict_views`], card PRIV-1).
//! 7. Short bounded response cache (`PublicQueryCache`), keyed by `(tenant, database, allowed
//!    tables, class-map fingerprint, sql hash, params hash, max_rows, timeout_ms)`, so unpublishing,
//!    removing a table from `public_schema` or tightening a column class invalidates immediately.

use super::{
    QueryResult, Shape, class_map_of, engine_problem, not_ready_error, own_schema, param_value,
    postgres_mask, public_ast, read_only_error, refusal_error, rules, shape, validation_error,
};
use crate::authz::{ObjectRef, SubjectRef};
use crate::databases::DatabaseStatus;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::providers::ProviderState;
use ruum_dbengine::{
    EngineError, EngineKind, RelationKind, RoleKind, RoleRef, StatementMode, StatementRequest,
    ViewDefinition,
};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Default maximum statement timeout for public database queries (2 seconds).
pub const PUBLIC_MAX_TIMEOUT_MS: u64 = 2_000;
/// Default maximum rows returned by a public database query.
pub const PUBLIC_MAX_ROWS: u64 = 100;
/// Default maximum result size for a public database query (256 KiB).
pub const PUBLIC_MAX_RESULT_BYTES: u64 = 256 * 1024;
/// Maximum SQL length for a public database query (characters).
pub const PUBLIC_MAX_SQL_CHARS: usize = 8_000;
/// Maximum bound parameters for a public database query.
pub const PUBLIC_MAX_PARAMS: usize = 64;
/// Maximum different tables a public database query may name (a work budget for the checks).
pub const PUBLIC_MAX_TABLES: usize = 8;
/// Default short response cache TTL (5 seconds).
pub const PUBLIC_CACHE_TTL: Duration = Duration::from_secs(5);
/// Maximum cached responses across the whole process.
pub const PUBLIC_CACHE_MAX_ENTRIES: usize = 512;
/// Maximum cached responses per tenant (fairness across tenants).
pub const PUBLIC_CACHE_MAX_PER_TENANT: usize = 32;
/// Maximum serialized result size to cache (64 KiB).
pub const PUBLIC_CACHE_MAX_ENTRY_BYTES: usize = 64 * 1024;
/// The most memory of the kept view definitions in the whole process.
pub const PUBLIC_VIEWS_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Default rate limit per visitor (IP or user) per minute.
pub const PUBLIC_RATE_LIMIT_PER_VISITOR: u32 = 30;
/// Default rate limit per published database per minute.
pub const PUBLIC_RATE_LIMIT_PER_DATABASE: u32 = 120;

/// Runtime limits and cache configuration for `queryPublicDatabase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicQueryConfig {
    pub timeout_ms: u64,
    pub max_rows: u64,
    pub max_result_bytes: u64,
    pub cache_ttl: Duration,
    pub per_visitor_per_minute: u32,
    pub per_database_per_minute: u32,
}

impl Default for PublicQueryConfig {
    fn default() -> Self {
        Self {
            timeout_ms: PUBLIC_MAX_TIMEOUT_MS,
            max_rows: PUBLIC_MAX_ROWS,
            max_result_bytes: PUBLIC_MAX_RESULT_BYTES,
            cache_ttl: PUBLIC_CACHE_TTL,
            per_visitor_per_minute: PUBLIC_RATE_LIMIT_PER_VISITOR,
            per_database_per_minute: PUBLIC_RATE_LIMIT_PER_DATABASE,
        }
    }
}

/// `PublicQueryRequest` (`contracts/openapi.yaml`). Never takes `mode` or `approval_id`.
#[derive(Clone, Debug, Deserialize)]
pub struct PublicQueryRequest {
    pub sql: String,
    #[serde(default)]
    pub params: Vec<serde_json::Value>,
    #[serde(default)]
    pub max_rows: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// The result of [`query_public`] plus HTTP cache-control metadata.
#[derive(Clone, Debug)]
pub struct PublicQueryAnswer {
    pub result: QueryResult,
    /// True when every table in the effective `public_schema` came from an `audience: public`
    /// publication (so `Cache-Control: public, max-age=...` is safe); false when any `signed_in`
    /// publication contributed (`Cache-Control: private, max-age=...`).
    pub cache_public: bool,
    pub cache_ttl: Duration,
    pub cache_hit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    tenant: TenantId,
    node_id: NodeId,
    allowed_tables: Vec<String>,
    classes_fingerprint: [u8; 32],
    sql_hash: [u8; 32],
    params_hash: [u8; 32],
    max_rows: u64,
    timeout_ms: u64,
}

#[derive(Clone)]
struct CacheEntry {
    result: QueryResult,
    stored_at: Instant,
    expires_at: Instant,
}

/// Short, bounded, per-tenant-fair in-memory cache of public database query answers.
#[derive(Default)]
pub struct PublicQueryCache {
    entries: Mutex<HashMap<CacheKey, CacheEntry>>,
    views: Mutex<HashMap<ViewsKey, KeptViews>>,
}

/// The view definitions of one database, for its manifest version, and for the published names and the
/// classes that it has now ([`views_fingerprint`]).
type ViewsKey = (TenantId, NodeId, VersionId, [u8; 32]);
/// The definitions, and until when they may be used.
type KeptViews = (Instant, Arc<Vec<ViewDefinition>>);

impl PublicQueryCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &CacheKey, now: Instant) -> Option<QueryResult> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get(key) {
            if now < entry.expires_at {
                return Some(entry.result.clone());
            }
            map.remove(key);
        }
        None
    }

    fn insert(&self, key: CacheKey, result: QueryResult, ttl: Duration, now: Instant) {
        if ttl.is_zero() {
            return;
        }
        // Skip caching oversized responses to keep memory bounded.
        let approx_bytes = serde_json::to_vec(&result).map_or(usize::MAX, |v| v.len());
        if approx_bytes > PUBLIC_CACHE_MAX_ENTRY_BYTES {
            return;
        }
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // Prune expired entries whenever the map grows.
        if map.len() >= PUBLIC_CACHE_MAX_ENTRIES {
            map.retain(|_, v| now < v.expires_at);
        }
        // Enforce per-tenant fairness cap before global cap.
        let tenant = key.tenant;
        let tenant_count = map.keys().filter(|k| k.tenant == tenant).count();
        if tenant_count >= PUBLIC_CACHE_MAX_PER_TENANT
            && let Some(oldest) = map
                .iter()
                .filter(|(k, _)| k.tenant == tenant)
                .min_by_key(|(_, v)| v.stored_at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        if map.len() >= PUBLIC_CACHE_MAX_ENTRIES
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, v)| v.stored_at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(
            key,
            CacheEntry {
                result,
                stored_at: now,
                expires_at: now + ttl,
            },
        );
    }

    fn views(&self, key: &ViewsKey, now: Instant) -> Option<Arc<Vec<ViewDefinition>>> {
        let map = self.views.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key)
            .filter(|(until, _)| now < *until)
            .map(|(_, v)| v.clone())
    }

    /// Keeps the definitions as long as an answer, at most one set per database.
    fn insert_views(
        &self,
        key: ViewsKey,
        views: Arc<Vec<ViewDefinition>>,
        ttl: Duration,
        now: Instant,
    ) {
        let mut map = self.views.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|k, (until, _)| now < *until && (k.0, k.1) != (key.0, key.1));
        if ttl.is_zero() {
            return;
        }
        let held: usize = map.values().map(|(_, v)| views_bytes(v)).sum();
        if map.len() < PUBLIC_CACHE_MAX_ENTRIES
            && held.saturating_add(views_bytes(&views)) <= PUBLIC_VIEWS_MAX_BYTES
        {
            map.insert(key, (now + ttl, views));
        }
    }

    /// Number of entries currently stored (for unit tests).
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Whether the cache currently holds no entries (for unit tests).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn views_bytes(views: &[ViewDefinition]) -> usize {
    views.iter().map(ViewDefinition::bytes).sum()
}

/// What the kept view definitions depend on: the classes of all columns and the published names
/// (visitors with and without sign-in can read different ones).
fn views_fingerprint(classes: &postgres_mask::ClassMap, names: &BTreeSet<String>) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&classes.fingerprint_all());
    h.update(&classes.fingerprint(names));
    *h.finalize().as_bytes()
}

/// Runs one read-only SQL query against a published database's `public_schema` (card V-1b).
///
/// `caller_user` is `Some(user_id)` only when the caller authenticated as a Ruum `user`
/// principal (bearer token or session cookie); anonymous visitors, agents and share links pass
/// `None` so they match `audience: public` only. Every caller kind receives the same
/// public-schema-only view with `personal` and `secret` columns shown as hidden markers.
pub async fn query_public(
    services: &crate::Services,
    tenant: TenantId,
    id: NodeId,
    caller_user: Option<UserId>,
    req: PublicQueryRequest,
    config: &PublicQueryConfig,
    cache: &PublicQueryCache,
) -> Result<PublicQueryAnswer> {
    let access = authorize_public(services, tenant, id, caller_user).await?;
    query_public_authorized(services, &access, req, config, cache).await
}

/// What [`authorize_public`] found: the published tables the caller may read. Only
/// [`authorize_public`] makes one, so [`query_public_authorized`] always runs after the checks.
#[derive(Debug, Clone)]
pub struct PublicAccess {
    tenant: TenantId,
    id: NodeId,
    allowed_entries: BTreeSet<String>,
    cache_public: bool,
}

impl PublicAccess {
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn database(&self) -> NodeId {
        self.id
    }
}

/// Steps 1 to 3 of [`query_public`]: the tenant approval, the committed publication row and the
/// `read_public_schema` permission. The API counts the per-database rate limit only after this
/// (review of V-1b, required change 1), so an unknown database makes no limiter window.
///
/// Every tenant transaction it opens on the core pool carries the public timeouts
/// ([`crate::db_pool::with_public_core_timeouts`], card PUBQ-2 / T-247), and a timeout answers
/// `504 statement_timeout`.
pub async fn authorize_public(
    services: &crate::Services,
    tenant: TenantId,
    id: NodeId,
    caller_user: Option<UserId>,
) -> Result<PublicAccess> {
    crate::db_pool::with_public_core_timeouts(authorize_public_here(
        services,
        tenant,
        id,
        caller_user,
    ))
    .await
    .map_err(crate::db_pool::map_public_timeout)
}

async fn authorize_public_here(
    services: &crate::Services,
    tenant: TenantId,
    id: NodeId,
    caller_user: Option<UserId>,
) -> Result<PublicAccess> {
    // 1. Tenant public-apps approval must be on (uniform 404 so private tenants never leak).
    let approved = services
        .apps
        .store()
        .tenant_settings(tenant)
        .await
        .map_err(crate::db_pool::map_public_timeout)?
        .is_some_and(|t| t.public_apps_approved);
    if !approved {
        return Err(Error::not_found("database"));
    }

    // 2. Committed publication lookup for this database and audience (runs with tight
    //    per-transaction statement_timeout and lock_timeout on the core pool, card PUBQ-2).
    let Some(pub_db) = services
        .publications
        .store()
        .published_database(tenant, id, caller_user.is_some())
        .await
        .map_err(crate::db_pool::map_public_timeout)?
    else {
        return Err(Error::not_found("database"));
    };

    // 3. Verify the non-inheriting `read_public_schema` permission in the authz graph.
    let obj = ObjectRef::node(id);
    let has_anon = !pub_db.public_tables.is_empty()
        && services
            .authz
            .check(
                &SubjectRef::anonymous("public"),
                "read_public_schema",
                &obj,
                None,
            )
            .await?;
    let has_user = match caller_user {
        Some(u) if !pub_db.signed_in_tables.is_empty() => {
            services
                .authz
                .check(&SubjectRef::user(u), "read_public_schema", &obj, None)
                .await?
        }
        _ => false,
    };

    let mut allowed_entries: BTreeSet<String> = BTreeSet::new();
    let mut public_set: BTreeSet<String> = BTreeSet::new();
    if has_anon {
        for e in &pub_db.public_tables {
            allowed_entries.insert(e.clone());
            public_set.insert(e.clone());
        }
    }
    if has_user {
        for e in &pub_db.signed_in_tables {
            allowed_entries.insert(e.clone());
        }
    }
    if allowed_entries.is_empty() {
        return Err(Error::not_found("database"));
    }
    let cache_public = has_anon && allowed_entries.is_subset(&public_set);
    Ok(PublicAccess {
        tenant,
        id,
        allowed_entries,
        cache_public,
    })
}

/// Steps 4 to 10 of [`query_public`], for a caller that [`authorize_public`] let in.
///
/// Every tenant transaction it opens on the core pool (metadata, column classes, restore state,
/// keys) carries the public timeouts
/// ([`crate::db_pool::with_public_core_timeouts`], Kimi review of PUBQ-2, finding 2), and a
/// core-pool timeout answers `504 statement_timeout`.
pub async fn query_public_authorized(
    services: &crate::Services,
    access: &PublicAccess,
    req: PublicQueryRequest,
    config: &PublicQueryConfig,
    cache: &PublicQueryCache,
) -> Result<PublicQueryAnswer> {
    crate::db_pool::with_public_core_timeouts(query_public_authorized_here(
        services, access, req, config, cache,
    ))
    .await
    .map_err(crate::db_pool::map_public_timeout)
}

async fn query_public_authorized_here(
    services: &crate::Services,
    access: &PublicAccess,
    req: PublicQueryRequest,
    config: &PublicQueryConfig,
    cache: &PublicQueryCache,
) -> Result<PublicQueryAnswer> {
    let tenant = access.tenant;
    let id = access.id;
    let allowed_entries = &access.allowed_entries;
    let cache_public = access.cache_public;

    // 4. Load the database metadata directly (no `Role::View` required) and refuse branches,
    //    trashed, suspended, failed or deleted databases.
    let d = services.databases.deps();
    let Some(typed) = d.typed.get(tenant, id).await? else {
        return Err(Error::not_found("database"));
    };
    if typed.reason.as_deref() == Some("restoring") {
        return Err(not_ready_error().into());
    }
    match DatabaseStatus::of(&typed, false).state {
        ProviderState::Ready | ProviderState::Degraded => {}
        ProviderState::Provisioning | ProviderState::Updating => {
            return Err(not_ready_error().into());
        }
        ProviderState::Suspended | ProviderState::Failed | ProviderState::Deleted => {
            return Err(Error::not_found("database"));
        }
    }
    if d.store.has_lens_pending(tenant, id).await? {
        return Err(not_ready_error().into());
    }
    let Some(row) = d.store.get(tenant, id).await? else {
        return Err(not_ready_error().into());
    };
    if row.branch_of.is_some() {
        return Err(Error::not_found("database"));
    }
    let Some(manifest) = d.store.manifest(tenant, typed.desired_version).await? else {
        return Err(Error::Internal(format!("database {id} has no manifest")));
    };

    // 5. Extract allowed unqualified table/view names in the database's own schema.
    let own = own_schema(row.engine);
    let allowed_tables: HashSet<String> = allowed_entries
        .iter()
        .filter_map(|e| crate::publication::parse_public_schema_entry(own, e))
        .map(str::to_string)
        .collect();
    if allowed_tables.is_empty() {
        return Err(Error::not_found("database"));
    }
    let allowed_sorted: BTreeSet<String> = allowed_tables.iter().cloned().collect();

    // 6. Validate request bounds and apply the stricter public caps.
    if req.sql.trim().is_empty() {
        return Err(validation_error("sql is empty", "/sql: send one SQL statement").into());
    }
    if req.sql.chars().count() > PUBLIC_MAX_SQL_CHARS {
        return Err(validation_error(
            format!("the statement is longer than {PUBLIC_MAX_SQL_CHARS} characters"),
            "/sql: send a shorter statement",
        )
        .into());
    }
    if req.params.len() > PUBLIC_MAX_PARAMS {
        return Err(validation_error(
            format!("at most {PUBLIC_MAX_PARAMS} parameters"),
            "/params: send fewer parameters",
        )
        .into());
    }
    if req.max_rows == Some(0) {
        return Err(validation_error("max_rows is at least 1", "/max_rows").into());
    }
    if req.timeout_ms.is_some_and(|ms| ms < super::MIN_TIMEOUT_MS) {
        return Err(validation_error(
            format!("timeout_ms is at least {}", super::MIN_TIMEOUT_MS),
            "/timeout_ms",
        )
        .into());
    }
    let max_rows_cap = config.max_rows.min(d.settings.max_rows).max(1);
    let max_rows = req.max_rows.map_or(max_rows_cap, |n| n.min(max_rows_cap));
    let timeout_cap = config
        .timeout_ms
        .min(d.settings.statement_timeout_ms)
        .max(super::MIN_TIMEOUT_MS);
    let timeout_ms = req.timeout_ms.map_or(timeout_cap, |ms| ms.min(timeout_cap));
    let max_bytes = config
        .max_result_bytes
        .min(u64::try_from(d.settings.max_result_bytes).unwrap_or(u64::MAX));

    // 7. Statement analysis and strict public-schema allow-list.
    let engine = row.engine;
    let sql_for_rules = req.sql.clone();
    let allowed_for_rules = allowed_tables.clone();
    let (analysis, public_verdict) = tokio::task::spawn_blocking(move || {
        let a = rules::analyze(engine, &sql_for_rules);
        let p = match &a.verdict {
            Ok(rules::StatementKind::Read) => {
                rules::check_public_query(engine, &sql_for_rules, &allowed_for_rules)
            }
            _ => Ok(()),
        };
        (a, p)
    })
    .await
    .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?;

    let statement = analysis.verdict.map_err(refusal_error)?;
    if statement != rules::StatementKind::Read {
        return Err(read_only_error().into());
    }
    public_verdict.map_err(refusal_error)?;

    // 8. Column classes and scoped AST hidden-column / oracle check (card PUBQ-2, T-249).
    let mut classes = class_map_of(&services.databases, tenant, id, engine, &manifest)
        .await
        .map_err(crate::db_pool::map_public_timeout)?;
    let engine_impl = d
        .engines
        .get(engine)
        .ok_or_else(|| Error::Internal("the engine of the database is gone".into()))?;
    // A view column that is computed from a restricted column is restricted for the public,
    // whatever a person confirmed: the lens fills it from pseudonyms (card PRIV-1, PV-10).
    // The definitions are kept only on Postgres, where a changed view loses the confirmation of its
    // columns. The key has the manifest version too: each confirmation writes a new one, so a view
    // that was changed and confirmed again never finds the older definitions (Kimi's re-check).
    // SQLite has no column identity (Kimi review, finding 3); there the read is a query on an open
    // file.
    let fingerprint = views_fingerprint(&classes, &allowed_sorted);
    let views_key = (tenant, id, typed.desired_version, fingerprint);
    let kept = match engine {
        EngineKind::Postgres => cache.views(&views_key, Instant::now()),
        EngineKind::Sqlite => None,
    };
    let views = match kept {
        Some(v) => v,
        None => {
            let db = row.database_ref();
            // Only the published views and what they read, within the limits: the engine never
            // sends more, whatever else the database holds (Kimi's second review, finding 1).
            let names: Vec<String> = allowed_sorted.iter().cloned().collect();
            let read = engine_impl.view_definitions(&db, &names, postgres_mask::VIEW_LIMITS);
            let v = tokio::time::timeout(Duration::from_millis(PUBLIC_MAX_TIMEOUT_MS), read)
                .await
                .map_err(|_| engine_problem(EngineError::Timeout, false))?
                .map_err(|e| engine_problem(e, false))?;
            let v = Arc::new(v);
            if engine == EngineKind::Postgres {
                cache.insert_views(views_key, v.clone(), config.cache_ttl, Instant::now());
            }
            v
        }
    };
    let allowed_for_views = allowed_tables.clone();
    let classes = tokio::task::spawn_blocking(move || {
        classes.restrict_views(engine, &views, &allowed_for_views);
        classes
    })
    .await
    .map_err(|e| Error::Internal(format!("the view check stopped: {e}")))?;
    let sql_for_fp = req.sql.clone();
    let map_for_fp = classes.clone();
    let allowed_for_ast = allowed_tables.clone();
    let public_map = classes.only(&allowed_tables, engine);
    let (footprint, ast_outcome, too_many_tables) = tokio::task::spawn_blocking(move || {
        let fp = postgres_mask::Footprint::of(engine, &sql_for_fp, &map_for_fp);
        // A work budget for the check (Kimi re-check 5 of V-1b): cap the number of tables first.
        if fp.distinct_tables() > PUBLIC_MAX_TABLES {
            return (
                fp,
                public_ast::PublicAstOutcome {
                    uses_hidden: false,
                    referenced_tables: BTreeSet::new(),
                },
                true,
            );
        }
        let outcome = public_ast::check_public_hidden_columns(
            engine,
            &sql_for_fp,
            &allowed_for_ast,
            &public_map,
            &map_for_fp,
        );
        let over = outcome.referenced_tables.len() > PUBLIC_MAX_TABLES;
        (fp, outcome, over)
    })
    .await
    .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?;

    if too_many_tables {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::StatementNotAllowed,
                format!("a public database query can name at most {PUBLIC_MAX_TABLES} tables"),
            )
            .with_hint(rules::HINT_PUBLIC_QUERY_NOT_ALLOWED),
        ));
    }

    if footprint.writes() {
        return Err(read_only_error().into());
    }
    let uses_hidden = ast_outcome.uses_hidden;
    if uses_hidden {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::StatementNotAllowed,
                "personal and secret columns cannot be used in filters, joins, grouping, ordering \
                 or expressions on a public database",
            )
            .with_hint(rules::HINT_HIDDEN_COLUMN_NOT_QUERYABLE),
        ));
    }

    // 9. Short response cache lookup (keyed by allowed tables + column class fingerprint). The
    //    fingerprint has the classes of all tables of the database, because step 10 reads them
    //    all to choose how the statement runs.
    let params_bytes = serde_json::to_vec(&req.params)
        .map_err(|e| Error::Internal(format!("public query params: {e}")))?;
    let cache_key = CacheKey {
        tenant,
        node_id: id,
        allowed_tables: allowed_sorted.iter().cloned().collect(),
        classes_fingerprint: classes.fingerprint(&allowed_sorted),
        sql_hash: *blake3::hash(req.sql.as_bytes()).as_bytes(),
        params_hash: *blake3::hash(&params_bytes).as_bytes(),
        max_rows,
        timeout_ms,
    };
    let now = Instant::now();
    if !config.cache_ttl.is_zero()
        && let Some(cached) = cache.get(&cache_key, now)
    {
        return Ok(PublicQueryAnswer {
            result: cached,
            cache_public,
            cache_ttl: config.cache_ttl,
            cache_hit: true,
        });
    }

    // 10. Execute read-only as `RoleKind::MaskedRead` and shape with `Lens::Public`.
    if d.store.restoring(tenant, id).await? {
        return Err(not_ready_error().into());
    }
    let key = d.queries.keys.engine_key(tenant, row.key_node_id).await?;
    let role = RoleRef::new(row.database_ref(), RoleKind::MaskedRead)
        .map_err(|e| Error::Internal(format!("role: {e}")))?;
    let request = StatementRequest {
        sql: req.sql,
        params: req.params.iter().map(param_value).collect(),
        mode: StatementMode::Read,
        timeout: Duration::from_millis(timeout_ms),
        max_rows,
        max_bytes: Some(max_bytes),
    };
    let started = Instant::now();
    // The order of the rows must not tell a hidden value (backlog T-258, part 3): when the
    // database has a hidden column, the engine reads no table in the order of an index. Any
    // table counts, not only those of the query: a listed view can read a table that it does not
    // name here. A database with only normal columns keeps its index order (and its speed).
    let hides = classes
        .table_names()
        .chain(ast_outcome.referenced_tables.iter().map(String::as_str))
        .any(|t| classes.strictest_table_class(t) != ruum_dbengine::DataClass::Normal);
    let ran = if hides {
        engine_impl
            .execute_without_index_order(&role, &key, &request)
            .await
    } else {
        engine_impl.execute(&role, &key, &request).await
    };
    let out = ran.map_err(|e| engine_problem(e, false))?;
    let elapsed = started.elapsed();

    // Defense in depth: refuse if any result column came from a schema outside the database's
    // own schema (system catalogs, extensions, ruum_*).
    if out
        .columns
        .iter()
        .any(|c| c.source.as_ref().is_some_and(|s| s.schema != own))
    {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::StatementNotAllowed,
                "system catalogs and other schemas are not visible on a public database",
            )
            .with_hint(rules::HINT_PUBLIC_QUERY_NOT_ALLOWED),
        ));
    }

    // Defence in depth (review of V-1b, required change 2; tightened in PUBQ-2 / T-249): a result
    // column read from a table outside `public_schema` is refused, so a name that the SQL checks
    // and the database read differently fails closed. On Postgres every relation (a view too) has
    // its own lens view, so the source is the listed relation itself. SQLite names the base table
    // of a view column, so an outside table there is accepted ONLY when this query actually
    // referenced a listed view in the AST (not merely because some unrelated view exists in
    // `public_schema`).
    if let Some(outside) = outside_source_table(&out.columns, own, engine, &allowed_tables) {
        let through_view = engine == EngineKind::Sqlite
            && !ast_outcome.referenced_tables.is_empty()
            && engine_impl
                .catalog(&row.database_ref())
                .await
                .map_err(|e| engine_problem(e, false))?
                .tables
                .iter()
                .any(|t| {
                    t.schema == own
                        && t.kind == RelationKind::View
                        && ast_outcome
                            .referenced_tables
                            .iter()
                            .any(|r| r.eq_ignore_ascii_case(&t.name))
                });
        if !through_view {
            tracing::warn!(
                tenant = ?tenant, node = ?id, table = %outside,
                "a public query read a table outside public_schema; refused"
            );
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::StatementNotAllowed,
                    "only the tables listed in public_schema are visible on a public database",
                )
                .with_hint(rules::HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
    }

    let view = Shape {
        engine,
        lens: postgres_mask::Lens::Public,
        engine_masks: engine_impl.has_lens(),
        is_agent: false,
    };
    let ran = shape(out, max_rows, &classes, &footprint, view);
    let mut result = QueryResult {
        query_id: Uuid::now_v7(),
        mode: StatementMode::Read,
        row_count: ran.rows.len(),
        truncated: ran.truncated_reason.is_some(),
        truncated_reason: ran.truncated_reason,
        rows_affected: ran.rows_affected,
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        content_trust: "untrusted",
        restore_point_id: None,
        columns: ran.columns,
        rows: ran.rows,
    };
    cap_serialized_bytes(&mut result, max_bytes).map_err(Error::Api)?;

    cache.insert(cache_key, result.clone(), config.cache_ttl, Instant::now());
    Ok(PublicQueryAnswer {
        result,
        cache_public,
        cache_ttl: config.cache_ttl,
        cache_hit: false,
    })
}

/// The first source table of a result column in the database's own schema that is not one of
/// the `allowed` tables (Postgres: exact names; SQLite: without case).
fn outside_source_table<'a>(
    columns: &'a [ruum_dbengine::ResultColumn],
    own: &str,
    engine: EngineKind,
    allowed: &HashSet<String>,
) -> Option<&'a str> {
    columns
        .iter()
        .filter_map(|c| c.source.as_ref())
        .filter(|s| s.schema == own)
        .map(|s| s.table.as_str())
        .find(|t| match engine {
            EngineKind::Postgres => !allowed.contains(*t),
            EngineKind::Sqlite => !allowed.iter().any(|a| a.eq_ignore_ascii_case(t)),
        })
}

/// Holds the byte cap on the answer as sent (Kimi review of V-1b, finding 5): the engine counts
/// raw values, and JSON (base64 for bytes, escapes, markers) can be larger. Drops rows from the
/// end until the serialized result fits, and marks it `truncated` with `max_result_bytes`.
/// Refuses the answer when it does not fit even without rows (Kimi re-check of V-1b: 1,664
/// columns of a long table name).
fn cap_serialized_bytes(
    result: &mut QueryResult,
    max_bytes: u64,
) -> std::result::Result<(), ApiError> {
    fn size<T: serde::Serialize>(v: &T) -> u64 {
        serde_json::to_vec(v).map_or(u64::MAX, |b| u64::try_from(b.len()).unwrap_or(u64::MAX))
    }
    if size(&*result) <= max_bytes {
        return Ok(());
    }
    let rows = std::mem::take(&mut result.rows);
    result.truncated = true;
    result.truncated_reason = Some("max_result_bytes");
    result.row_count = rows.len();
    let mut total = size(&*result);
    let mut keep = 0;
    for row in &rows {
        // The row and the comma before it.
        let n = size(row).saturating_add(1);
        if total.saturating_add(n) > max_bytes {
            break;
        }
        total += n;
        keep += 1;
    }
    result.rows = rows;
    result.rows.truncate(keep);
    result.row_count = keep;
    if size(&*result) > max_bytes {
        return Err(validation_error(
            format!("the answer is larger than {max_bytes} bytes even without rows"),
            "/sql: select fewer columns",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_view_definitions_are_bounded_and_replaced() {
        let view = |bytes: usize| ViewDefinition {
            name: "v".into(),
            columns: vec!["a".into()],
            sql: "x".repeat(bytes),
        };
        let cache = PublicQueryCache::new();
        let now = Instant::now();
        let ttl = Duration::from_secs(5);
        let (tenant, db) = (TenantId::new(), NodeId::new());
        let full = Arc::new(vec![view(1024 * 1024)]);
        let v1 = VersionId::new();
        let key = (tenant, db, v1, [1; 32]);
        cache.insert_views(key, full.clone(), ttl, now);
        assert!(cache.views(&key, now).is_some());
        assert!(cache.views(&key, now + ttl).is_none());
        // The same classes after another confirmation (a changed view, confirmed again): not found.
        let again = (tenant, db, VersionId::new(), [1; 32]);
        assert!(cache.views(&again, now).is_none());
        // Other classes: the older set of the database goes.
        cache.insert_views((tenant, db, v1, [2; 32]), full.clone(), ttl, now);
        assert!(cache.views(&key, now).is_none());
        for _ in 0..40 {
            let other = (tenant, NodeId::new(), v1, [0; 32]);
            cache.insert_views(other, full.clone(), ttl, now);
        }
        let map = cache.views.lock().unwrap();
        let held: usize = map.values().map(|(_, v)| views_bytes(v)).sum();
        assert!(held <= PUBLIC_VIEWS_MAX_BYTES && map.len() > 20);
    }

    #[test]
    fn the_byte_cap_holds_on_the_serialized_answer() {
        let mut r = QueryResult {
            query_id: Uuid::now_v7(),
            mode: StatementMode::Read,
            columns: Vec::new(),
            rows: (0..50)
                .map(|i| vec![serde_json::json!(format!("{i:04}{}", "x".repeat(200)))])
                .collect(),
            row_count: 50,
            truncated: false,
            truncated_reason: None,
            rows_affected: None,
            elapsed_ms: 1,
            content_trust: "untrusted",
            restore_point_id: None,
        };
        cap_serialized_bytes(&mut r, 4_000).unwrap();
        let len = serde_json::to_vec(&r).unwrap().len();
        assert!(len <= 4_000, "{len} bytes");
        assert!(r.truncated);
        assert_eq!(r.truncated_reason, Some("max_result_bytes"));
        assert_eq!(r.row_count, r.rows.len());
        assert!(!r.rows.is_empty() && r.rows.len() < 50);

        let mut small = r.clone();
        let before = small.rows.len();
        cap_serialized_bytes(&mut small, 1_000_000).unwrap();
        assert_eq!(small.rows.len(), before);

        // Columns alone over the cap: refused, not sent.
        let mut wide = small.clone();
        assert!(cap_serialized_bytes(&mut wide, 50).is_err());
    }

    /// Review of V-1b, required change 2: a result column from a table outside `public_schema`
    /// is found (the engine output of a name that the SQL checks read differently).
    #[test]
    fn a_source_table_outside_public_schema_is_found() {
        fn col(schema: &str, table: &str) -> ruum_dbengine::ResultColumn {
            ruum_dbengine::ResultColumn {
                name: "c".into(),
                type_name: "text".into(),
                source: Some(ruum_dbengine::ColumnRef {
                    schema: schema.into(),
                    table: table.into(),
                    column: "c".into(),
                }),
            }
        }
        let expr = ruum_dbengine::ResultColumn {
            name: "n".into(),
            type_name: "int4".into(),
            source: None,
        };
        let allowed: HashSet<String> = ["plants".to_string()].into_iter().collect();
        let pg = EngineKind::Postgres;
        let lite = EngineKind::Sqlite;

        let ok = [col("public", "plants"), expr.clone()];
        assert_eq!(outside_source_table(&ok, "public", pg, &allowed), None);
        let bad = [
            col("public", "plants"),
            col("public", "people"),
            expr.clone(),
        ];
        assert_eq!(
            outside_source_table(&bad, "public", pg, &allowed),
            Some("people")
        );
        // Postgres names compare exactly: a quoted `"Plants"` is another table.
        let case = [col("public", "Plants")];
        assert_eq!(
            outside_source_table(&case, "public", pg, &allowed),
            Some("Plants")
        );
        // SQLite names compare without case.
        let lite_case = [col("main", "PLANTS")];
        assert_eq!(
            outside_source_table(&lite_case, "main", lite, &allowed),
            None
        );
        let lite_bad = [col("main", "people")];
        assert_eq!(
            outside_source_table(&lite_bad, "main", lite, &allowed),
            Some("people")
        );
        // Other schemas are the job of the schema check before it.
        let other = [col("ruum_x", "people")];
        assert_eq!(outside_source_table(&other, "public", pg, &allowed), None);
    }

    /// While masking views are unbuilt (`lens_pending`), public reads answer
    /// `503 database_not_ready`, never an internal error and never raw values.
    #[tokio::test]
    async fn public_read_answers_not_ready_while_lens_is_pending() {
        let w = crate::databases::tests::world().await;
        let c = crate::databases::tests::ctx(w.team.id, w.alice);
        let node =
            w.s.databases
                .create(
                    &c,
                    crate::databases::CreateDatabase {
                        parent_id: w.folder,
                        name: "PublicLens".into(),
                        manifest: serde_json::json!({
                            "engine": "sqlite",
                            "version": "3",
                            "plan": "shared-small"
                        }),
                        source: None,
                        on_conflict: crate::nodes::OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value
                .node
                .id;
        crate::databases::tests::settled(&w.s, &c, node).await;
        w.s.databases
            .deps()
            .store
            .set_database_lens_pending(w.team.id, node, true)
            .await
            .unwrap();
        let access = PublicAccess {
            tenant: w.team.id,
            id: node,
            allowed_entries: ["main.items".to_string()].into_iter().collect(),
            cache_public: true,
        };
        let err = query_public_authorized(
            &w.s,
            &access,
            PublicQueryRequest {
                sql: "select 1".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &PublicQueryConfig::default(),
            &PublicQueryCache::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_api().code, ErrorCode::DatabaseNotReady);
    }
}
