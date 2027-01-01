//! The Postgres engine on the shared data cluster (card E-2; `docs/STEP2.md` "The engine
//! security model", Postgres; decisions 0004-1, 4, 14, 25, 27, 29, 30, 32 and 34).
//!
//! - **Names.** Databases are `d_` and roles `r_` plus 16 random hex characters (never a node
//!   or tenant ID). Each database has the schema `ruum_meta` (owner `ruum_dbhost`, no grant):
//!   the tenant and node it belongs to, its roles, its restore points and the classes of its
//!   lens. Every call checks the reference against it, so another tenant's reference finds
//!   nothing.
//! - **Two kinds of sessions.** `ruum_dbhost` (`CREATEDB`, `CREATEROLE`, no superuser) runs
//!   platform DDL only. Every untrusted statement (a query, a statement of a migration's `up`)
//!   runs in a session that LOGS IN as the per-database role of the request (`pool.rs`), in its
//!   own transaction with `SET LOCAL` options (`session.rs`). An optional hook
//!   ([`PostgresEngine::with_statement_hook`]) sees `session_user` before every untrusted
//!   statement.
//! - **Lens.** `lens.rs`: the key in `ruum_mask.key`, one pseudonym overload per type, and the
//!   lens views, all owned by the database's `mask` role (`ruum_dbhost` holds `SET`-only
//!   membership in it).
//! - **Copies.** `copy.rs`: `CREATE DATABASE ... TEMPLATE` after the drain of the source
//!   (decision 0004-27), the hand-over of the copy to its own roles, the masking of a masked
//!   copy with the source's key, and restore points (a snapshot database per restore point).
//! - **Export.** `export.rs`: `pg_dump` (the binary in `RUUM_PG_DUMP`, default `pg_dump`; it
//!   must be a PostgreSQL 17 client) without the Ruum schemas, roles and grants, and the import
//!   of such an export into a new database.

mod allow;
mod app_roles;
mod catalog;
mod code_sites;
mod copy;
mod depends;
mod errors;
mod export;
pub mod lens;
mod pool;
mod session;
mod setup;
mod split;
#[cfg(test)]
mod tests;
mod truncate;
mod unfinished;
mod values;

use crate::DatabaseEngine;
use crate::error::EngineError;
use crate::key::PseudonymKey;
use crate::model::*;
use crate::role::{RoleKind, RoleRef};
use async_trait::async_trait;
use errors::internal;
use pool::RolePool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgConnection, PgPool, Row};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

pub use session::UntrustedStatement;

/// The settings of the Postgres engine.
#[derive(Clone)]
pub struct PostgresConfig {
    /// The `ruum_dbhost` URL of the data cluster (`RUUM_DBHOST_URL`), with the admin database
    /// (`postgres`).
    pub dbhost_url: String,
    /// The cluster ID in `databases.cluster` (`RUUM_DATA_CLUSTER`, default `dev`).
    pub cluster: String,
    /// The `pg_dump` binary (`RUUM_PG_DUMP`, default `pg_dump`): a PostgreSQL 17 client.
    pub pg_dump: String,
    /// How long an export may go without progress before it stops and releases the drain gate.
    pub export_idle_timeout: Duration,
    /// How long a drain waits for running statements before it cancels them (decision 0004-27:
    /// 5 seconds).
    pub drain_wait: Duration,
    /// How long a request waits for a paused database (or a free connection) before
    /// `database_not_ready` (decision 0004-27: 10 seconds).
    pub request_wait: Duration,
    /// How long a role password is valid (`VALID UNTIL`).
    pub password_validity: Duration,
    /// How long a pooled connection lives; shorter than `password_validity`.
    pub connection_lifetime: Duration,
    /// The most connections of one role at a time.
    pub max_connections_per_role: usize,
    /// The role setting `temp_file_limit` of the kinds that run queries, in kB, per session (a
    /// superuser setting; deep review 1, SQL-6): without it one query can fill the cluster's disk.
    /// Provisional.
    pub query_temp_file_limit_kb: u64,
    /// The same for `owner`: a migration that builds an index of a large table sorts on disk.
    /// Provisional.
    pub owner_temp_file_limit_kb: u64,
    /// The connection limit of each app role (`CONNECTION LIMIT`, card D-5).
    pub app_connection_limit: u32,
    /// The most connections that all app roles of the cluster may have together (the sum of
    /// their limits); `None`: half of the cluster's `max_connections`. A new app role over it is
    /// refused (`permission denied: app_connection_budget`).
    pub app_connection_budget: Option<u32>,
    /// The role setting `statement_timeout` of an app role (a default the app may change).
    pub app_statement_timeout: Duration,
    /// The role setting `idle_in_transaction_session_timeout` of an app role.
    pub app_idle_in_transaction_timeout: Duration,
    /// The role setting `temp_file_limit` of an app role, in kB (a superuser setting).
    pub app_temp_file_limit_kb: u64,
    /// `app_credentials` refuses (`permission denied: temp_file_limit_not_enforced`) while
    /// `ruum_dbhost` may not set `temp_file_limit` (backlog D5-3): without it one app could
    /// fill the cluster's disk. `false` only where that is accepted (tests, the laptop).
    pub app_require_temp_file_limit: bool,
    /// The host that the credentials of an app name (`RUUM_DATA_APP_HOST`); `None`: the host of
    /// `dbhost_url`. The pooler of backlog D5-4 sets it later (card B-1d).
    pub app_host: Option<String>,
    /// The port that the credentials of an app name (`RUUM_DATA_APP_PORT`); `None`: the port of
    /// `dbhost_url` (card B-1d).
    pub app_port: Option<u16>,
    /// The most connections that the app roles of one tenant may have together (the sum of
    /// their limits, `RUUM_DATA_APP_TENANT_SHARE`); `None`: a tenth of the app budget (backlog
    /// D5-10, card B-1d). A new app role over it is refused like one over the budget.
    pub app_tenant_share: Option<u32>,
}

impl std::fmt::Debug for PostgresConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresConfig")
            .field("cluster", &self.cluster)
            .field("pg_dump", &self.pg_dump)
            .finish_non_exhaustive()
    }
}

impl PostgresConfig {
    /// The settings with the defaults of the decisions.
    pub fn new(dbhost_url: impl Into<String>) -> PostgresConfig {
        PostgresConfig {
            dbhost_url: dbhost_url.into(),
            cluster: "dev".to_string(),
            pg_dump: "pg_dump".to_string(),
            export_idle_timeout: export::DEFAULT_EXPORT_IDLE_TIMEOUT,
            drain_wait: Duration::from_secs(5),
            request_wait: Duration::from_secs(10),
            password_validity: Duration::from_secs(15 * 60),
            connection_lifetime: Duration::from_secs(10 * 60),
            max_connections_per_role: 8,
            query_temp_file_limit_kb: 256 * 1024,
            owner_temp_file_limit_kb: 8 * 1024 * 1024,
            app_connection_limit: 5,
            app_connection_budget: None,
            app_statement_timeout: Duration::from_secs(30),
            app_idle_in_transaction_timeout: Duration::from_secs(60),
            app_temp_file_limit_kb: 1024 * 1024,
            app_require_temp_file_limit: true,
            app_host: None,
            app_port: None,
            app_tenant_share: None,
        }
    }

    /// The settings from the environment: `RUUM_DBHOST_URL` (required), `RUUM_DATA_CLUSTER`,
    /// `RUUM_PG_DUMP`, `RUUM_DATA_APP_HOST`, `RUUM_DATA_APP_PORT`, `RUUM_DATA_APP_TENANT_SHARE`.
    pub fn from_env() -> Option<PostgresConfig> {
        let url = std::env::var("RUUM_DBHOST_URL")
            .ok()
            .filter(|u| !u.is_empty())?;
        let mut config = PostgresConfig::new(url);
        if let Ok(c) = std::env::var("RUUM_DATA_CLUSTER")
            && !c.is_empty()
        {
            config.cluster = c;
        }
        if let Ok(p) = std::env::var("RUUM_PG_DUMP")
            && !p.is_empty()
        {
            config.pg_dump = p;
        }
        if let Ok(h) = std::env::var("RUUM_DATA_APP_HOST")
            && !h.is_empty()
        {
            config.app_host = Some(h);
        }
        if let Some(p) = std::env::var("RUUM_DATA_APP_PORT")
            .ok()
            .and_then(|p| p.trim().parse::<u16>().ok())
        {
            config.app_port = Some(p);
        }
        if let Some(n) = std::env::var("RUUM_DATA_APP_TENANT_SHARE")
            .ok()
            .and_then(|n| n.trim().parse::<u32>().ok())
        {
            config.app_tenant_share = Some(n);
        }
        Some(config)
    }

    /// The `temp_file_limit` of a platform role, in kB.
    pub(crate) fn temp_file_limit_kb(&self, kind: RoleKind) -> u64 {
        match kind {
            RoleKind::Owner => self.owner_temp_file_limit_kb,
            _ => self.query_temp_file_limit_kb,
        }
    }

    /// The connection options of the cluster (host, port, TLS) with no statement cache: every
    /// statement is sent unnamed, so `DISCARD ALL` never leaves sqlx with a stale one.
    pub(crate) fn connect_options(&self) -> PgConnectOptions {
        PgConnectOptions::from_str(&self.dbhost_url)
            .expect("RUUM_DBHOST_URL was checked when the engine started")
            .statement_cache_capacity(0)
            .application_name("ruum-dbengine")
            .disable_statement_logging()
    }

    /// The connection options of a `ruum_dbhost` session. Its `search_path` is `pg_catalog,
    /// pg_temp`, set at log-in, so it wins over a default of the database or the role. A
    /// tenant may create objects in `public`, and with `public` on the path a platform query
    /// would pick a tenant's operator or function over the one of `pg_catalog` when its argument
    /// types match better (`oid = integer`, `name !~ name`; the CVE-2018-1058 kind). That
    /// code would run with `ruum_dbhost`'s `CREATEROLE` and its `ADMIN` on the roles of every
    /// database (re-review of E-2). The sessions of the per-database roles keep the path of
    /// their kind ([`pool::search_path`]).
    pub(crate) fn dbhost_options(&self) -> PgConnectOptions {
        self.connect_options().options(depends::PINNED)
    }
}

/// The `search_path` of every `ruum_dbhost` session: no schema a tenant can write to.
pub(crate) const DBHOST_SEARCH_PATH: &str = "pg_catalog, pg_temp";

/// The meta data of a database in `ruum_meta`.
#[derive(Debug, Clone)]
pub(crate) struct Meta {
    pub tenant_id: Uuid,
    pub node_id: Uuid,
    pub roles: Vec<EngineRole>,
}

impl Meta {
    pub fn role(&self, kind: RoleKind) -> &str {
        self.roles
            .iter()
            .find(|r| r.kind == kind && r.binding.is_none())
            .map(|r| r.role_name.as_str())
            .expect("a database has a role of every kind")
    }
}

/// The pools of a database, per role (kind, binding).
type Pools = HashMap<(RoleKind, Option<Uuid>), Arc<RolePool>>;

/// The statement hook of the tests.
type Hook = Arc<dyn Fn(&UntrustedStatement) + Send + Sync>;

/// The in-process state of one database.
pub(crate) struct DbState {
    pub name: String,
    pub meta: Meta,
    /// Requests and platform calls hold it shared; a drain holds it exclusively (decision
    /// 0004-27).
    pub gate: Arc<tokio::sync::RwLock<()>>,
    /// Serializes the platform calls that change the database (migrations, lens, copies,
    /// restore points, drop).
    pub ops: tokio::sync::Mutex<()>,
    /// Held exclusively while the lens views are gone (a migration); the lens kinds wait on it
    /// (decision 0004-34 f).
    pub lens: tokio::sync::RwLock<()>,
    pub dropped: AtomicBool,
    pools: crate::lock::Mutex<Pools>,
}

impl DbState {
    fn new(name: String, meta: Meta) -> DbState {
        DbState {
            name,
            meta,
            gate: Arc::new(tokio::sync::RwLock::new(())),
            ops: tokio::sync::Mutex::new(()),
            lens: tokio::sync::RwLock::new(()),
            dropped: AtomicBool::new(false),
            pools: Default::default(),
        }
    }

    /// The pool of a role of this database.
    pub fn pool(&self, kind: RoleKind, binding: Option<Uuid>, max: usize) -> Arc<RolePool> {
        assert!(
            !kind.is_app() && binding.is_none(),
            "the platform never pools an app role"
        );
        let mut pools = self.pools.lock();
        pools
            .entry((kind, binding))
            .or_insert_with(|| Arc::new(RolePool::new(&self.name, self.meta.role(kind), kind, max)))
            .clone()
    }

    pub fn all_pools(&self) -> Vec<Arc<RolePool>> {
        self.pools.lock().values().cloned().collect()
    }
}

/// The Postgres engine. Cheap to share (`Arc`).
pub struct PostgresEngine {
    pub(crate) config: PostgresConfig,
    pub(crate) admin: PgPool,
    dbs: crate::lock::Mutex<HashMap<String, Arc<DbState>>>,
    hook: Option<Hook>,
    /// Held while a step changes `ruum_dbhost`'s memberships (the hand-over of a copy, the end
    /// of an app role), so no step takes back a membership that another one still needs.
    pub(crate) membership: tokio::sync::Mutex<()>,
    /// Tests only: let transaction control past the splitter, to show the second line.
    #[cfg(test)]
    pub(crate) allow_transaction_control: AtomicBool,
    /// Tests only: a script that the database's `owner` runs and commits in a session of its
    /// own, after the engine's first tenant-code check of the next masked write and before its
    /// statement (the race of decision 0004-38 b).
    #[cfg(test)]
    pub(crate) between_checks: crate::lock::Mutex<Option<String>>,
    /// Tests only: a script that the `owner` of a database runs and commits in a session of its
    /// own right before each of the next `n` `DROP ROLE` statements of an app role (a grant made
    /// again between the strip and the drop, Kimi run 15 on D-5).
    #[cfg(test)]
    pub(crate) before_role_drop: crate::lock::Mutex<Option<(DatabaseRef, String, usize)>>,
    /// Tests only: the next making of a second app role stops before its grants.
    #[cfg(test)]
    pub(crate) fail_second_grant: AtomicBool,
    /// Tests only: the end of the sessions of an app role fails.
    #[cfg(test)]
    pub(crate) fail_end: AtomicBool,
    /// Tests only: the read of a database's app roles fails (`app_roles::names`).
    #[cfg(test)]
    pub(crate) fail_app_names: AtomicBool,
    /// Tests only: the look after the commit of a migration fails (`session::close_after_commit`).
    #[cfg(test)]
    pub(crate) fail_close_again: AtomicBool,
    /// Tests only: the session ends after the commit of a migration, before the answer.
    #[cfg(test)]
    pub(crate) lose_commit_answer: AtomicBool,
    /// Tests only: a copy that failed cannot be dropped (`setup::discard`, `copy::drop_snapshot`).
    #[cfg(test)]
    pub(crate) fail_discard: AtomicBool,
    /// Tests only: the entry points of a masked copy are made for another transaction than the one
    /// that masks (`copy::open_source_key`), so they answer `NULL` to it.
    #[cfg(test)]
    pub(crate) wrong_masking_transaction: AtomicBool,
    /// Tests only: `create_app_role` signals the first `Notify` once it holds the database's
    /// lifecycle lock and waits for the second (a create racing a purge of another process).
    #[cfg(test)]
    pub(crate) create_pause:
        crate::lock::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Tests only: the same between the end of an app role's login and the end of its sessions,
    /// when it goes to another holder.
    #[cfg(test)]
    pub(crate) empty_pause:
        crate::lock::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

/// Whether a name is a neutral database name (`d_` + 16 hex).
pub(crate) fn is_db_name(name: &str) -> bool {
    name.strip_prefix("d_").is_some_and(|rest| {
        rest.len() == 16
            && rest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}

/// A neutral name: `prefix` + 16 random hex characters.
pub(crate) fn neutral_name(prefix: &str) -> String {
    format!("{prefix}{}", hex::encode(rand::random::<[u8; 8]>()))
}

/// The name of a database to make: the caller's ([`NewDatabase::engine_name`]) or a fresh one.
pub(crate) fn name_for(new: &NewDatabase) -> String {
    new.engine_name
        .clone()
        .unwrap_or_else(|| neutral_name("d_"))
}

impl PostgresEngine {
    /// Connects to the data cluster as `ruum_dbhost`.
    pub async fn connect(config: PostgresConfig) -> Result<PostgresEngine, EngineError> {
        PgConnectOptions::from_str(&config.dbhost_url)
            .map_err(|e| EngineError::Internal(format!("RUUM_DBHOST_URL: {e}")))?;
        let admin = PgPoolOptions::new()
            .max_connections(4)
            .min_connections(0)
            .idle_timeout(Duration::from_secs(60))
            .connect_with(config.dbhost_options())
            .await
            .map_err(|e| internal("connect to the data cluster as ruum_dbhost", e))?;
        Ok(PostgresEngine {
            config,
            admin,
            dbs: Default::default(),
            hook: None,
            membership: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            allow_transaction_control: AtomicBool::new(false),
            #[cfg(test)]
            between_checks: Default::default(),
            #[cfg(test)]
            before_role_drop: Default::default(),
            #[cfg(test)]
            fail_second_grant: AtomicBool::new(false),
            #[cfg(test)]
            fail_end: AtomicBool::new(false),
            #[cfg(test)]
            fail_app_names: AtomicBool::new(false),
            #[cfg(test)]
            fail_close_again: AtomicBool::new(false),
            #[cfg(test)]
            lose_commit_answer: AtomicBool::new(false),
            #[cfg(test)]
            fail_discard: AtomicBool::new(false),
            #[cfg(test)]
            wrong_masking_transaction: AtomicBool::new(false),
            #[cfg(test)]
            create_pause: Default::default(),
            #[cfg(test)]
            empty_pause: Default::default(),
        })
    }

    /// Calls `hook` before every untrusted statement with the session it runs in (the tests
    /// assert that `session_user` is the role of the request, never `ruum_dbhost`).
    pub fn with_statement_hook(
        mut self,
        hook: impl Fn(&UntrustedStatement) + Send + Sync + 'static,
    ) -> PostgresEngine {
        self.hook = Some(Arc::new(hook));
        self
    }

    pub fn config(&self) -> &PostgresConfig {
        &self.config
    }

    /// A connection of `ruum_dbhost` to the admin database.
    pub(crate) async fn admin(
        &self,
    ) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, EngineError> {
        self.admin
            .acquire()
            .await
            .map_err(|e| internal("connect as ruum_dbhost", e))
    }

    /// A new connection of `ruum_dbhost` to the database `name` (platform DDL). The caller
    /// closes it.
    pub(crate) async fn dbhost(&self, name: &str) -> Result<PgConnection, EngineError> {
        self.config
            .dbhost_options()
            .database(name)
            .connect()
            .await
            .map_err(|e| match errors::sqlstate(&e).as_deref() {
                Some("3D000") => EngineError::NotFound,
                Some("55000") => EngineError::NotReady,
                _ => internal("connect to the database as ruum_dbhost", e),
            })
    }

    /// The state of a database, after checking that the reference matches it.
    pub(crate) async fn resolve(&self, db: &DatabaseRef) -> Result<Arc<DbState>, EngineError> {
        if db.cluster != self.config.cluster || !is_db_name(&db.engine_name) {
            return Err(EngineError::NotFound);
        }
        let cached = self.dbs.lock().get(&db.engine_name).cloned();
        let state = match cached {
            Some(s) => s,
            None => {
                let mut conn = self.dbhost(&db.engine_name).await?;
                let meta = match setup::read_meta(&mut conn).await {
                    // A database made before the cluster set-up revoked set_config from
                    // PUBLIC is refused until the set-up has run (review Q-1, S-1).
                    Ok(Some(meta)) => setup::check_volatile_revoked(&mut conn, &meta.roles)
                        .await
                        .map(|()| Some(meta)),
                    other => other,
                };
                let _ = sqlx::Connection::close(conn).await;
                let Some(meta) = meta? else {
                    return Err(EngineError::NotFound);
                };
                let state = Arc::new(DbState::new(db.engine_name.clone(), meta));
                self.dbs
                    .lock()
                    .entry(db.engine_name.clone())
                    .or_insert(state)
                    .clone()
            }
        };
        if state.meta.tenant_id != db.tenant_id || state.meta.node_id != db.node_id {
            return Err(EngineError::NotFound);
        }
        if state.dropped.load(Ordering::SeqCst) {
            return Err(EngineError::NotFound);
        }
        Ok(state)
    }

    pub(crate) fn remember(&self, state: Arc<DbState>) {
        self.dbs.lock().insert(state.name.clone(), state);
    }

    pub(crate) fn forget(&self, name: &str) {
        self.dbs.lock().remove(name);
    }

    /// Waits for the shared gate of a database (a paused one makes the caller wait up to
    /// `request_wait`, then `database_not_ready`).
    pub(crate) async fn enter<'a>(
        &self,
        state: &'a DbState,
    ) -> Result<tokio::sync::RwLockReadGuard<'a, ()>, EngineError> {
        let guard = tokio::time::timeout(self.config.request_wait, state.gate.read())
            .await
            .map_err(|_| EngineError::NotReady)?;
        if state.dropped.load(Ordering::SeqCst) {
            return Err(EngineError::NotFound);
        }
        Ok(guard)
    }

    /// Owned form of [`Self::enter`], held by a streamed export until it ends or is dropped.
    pub(crate) async fn enter_owned(
        &self,
        state: &DbState,
    ) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, EngineError> {
        let guard = tokio::time::timeout(self.config.request_wait, state.gate.clone().read_owned())
            .await
            .map_err(|_| EngineError::NotReady)?;
        if state.dropped.load(Ordering::SeqCst) {
            return Err(EngineError::NotFound);
        }
        Ok(guard)
    }

    pub(crate) fn pool(&self, state: &DbState, kind: RoleKind) -> Arc<RolePool> {
        state.pool(kind, None, self.config.max_connections_per_role)
    }

    /// The size of a database in bytes.
    async fn database_size(&self, name: &str) -> Result<u64, EngineError> {
        let mut admin = self.admin().await?;
        let row = sqlx::query("select pg_catalog.pg_database_size($1::text)::int8")
            .persistent(false)
            .bind(name)
            .fetch_one(&mut *admin)
            .await
            .map_err(|e| internal("read the database size", e))?;
        Ok(row.get::<i64, _>(0).max(0) as u64)
    }
}

#[async_trait]
impl DatabaseEngine for PostgresEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Postgres
    }

    fn has_lens(&self) -> bool {
        true
    }

    async fn create_database(
        &self,
        new: &NewDatabase,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError> {
        setup::create_database(self, new, key).await
    }

    async fn drop_database(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        copy::drop_database(self, db).await
    }

    fn new_database_ref(&self, tenant_id: Uuid, node_id: Uuid) -> DatabaseRef {
        DatabaseRef {
            tenant_id,
            node_id,
            cluster: self.config.cluster.clone(),
            engine_name: neutral_name("d_"),
        }
    }

    async fn drop_unfinished(
        &self,
        db: &DatabaseRef,
        with_roles: bool,
    ) -> Result<bool, EngineError> {
        unfinished::drop_unfinished(self, db, with_roles).await
    }

    async fn mark_in_use(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        unfinished::mark_in_use(self, db).await
    }

    async fn unmarked(&self, names: &[String]) -> Result<Vec<String>, EngineError> {
        unfinished::unmarked(self, names).await
    }

    async fn unknown_databases(
        &self,
        known: &[String],
    ) -> Result<Vec<UnknownDatabase>, EngineError> {
        unfinished::unknown(self, known).await
    }

    async fn catalog(&self, db: &DatabaseRef) -> Result<Catalog, EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let mut conn = self.dbhost(&state.name).await?;
        let out = catalog::read(&mut conn).await;
        let _ = sqlx::Connection::close(conn).await;
        out
    }

    async fn answers(
        &self,
        db: &DatabaseRef,
        within: std::time::Duration,
    ) -> Result<(), EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let mut conn = self.dbhost(&state.name).await?;
        // 0 would mean "no limit".
        let ms = within.as_millis().clamp(1, i32::MAX as u128);
        let out = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "set statement_timeout = {ms}; select 1 from pg_catalog.pg_class limit 1"
        )))
        .execute(&mut conn)
        .await
        .map(|_| ())
        .map_err(|e| internal("read from the database", e));
        let _ = sqlx::Connection::close(conn).await;
        out
    }

    async fn view_definitions(
        &self,
        db: &DatabaseRef,
        names: &[String],
        limits: ViewLimits,
    ) -> Result<Vec<ViewDefinition>, EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let mut conn = self.dbhost(&state.name).await?;
        // A transaction: the search path that writes the relations of `public` without their schema
        // is local to one.
        let out = match sqlx::Connection::begin(&mut conn).await {
            Ok(mut tx) => lens::view_columns_and_definitions(&mut tx, names, limits).await,
            Err(e) => Err(internal("open a transaction", e)),
        };
        let _ = sqlx::Connection::close(conn).await;
        out
    }

    async fn tenant_code_on_live(&self, db: &DatabaseRef) -> Result<bool, EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let mut conn = self.dbhost(&state.name).await?;
        let out = depends::tenant_code(&mut conn, state.meta.role(RoleKind::Owner)).await;
        let _ = sqlx::Connection::close(conn).await;
        Ok(out?.any())
    }

    async fn code_sites(&self, db: &DatabaseRef) -> Result<CodeSites, EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let mut conn = self.dbhost(&state.name).await?;
        let out = code_sites::read(&mut conn, state.meta.role(RoleKind::Owner)).await;
        let _ = sqlx::Connection::close(conn).await;
        out
    }

    async fn size_bytes(&self, db: &DatabaseRef) -> Result<u64, EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        self.database_size(&state.name).await
    }

    async fn execute(
        &self,
        role: &RoleRef,
        _key: &PseudonymKey,
        request: &StatementRequest,
    ) -> Result<StatementOutcome, EngineError> {
        session::execute(self, role, request, true).await
    }

    async fn truncate_tables(
        &self,
        db: &DatabaseRef,
        tables: &[String],
        timeout: std::time::Duration,
        check_only: bool,
    ) -> Result<(), EngineError> {
        truncate::truncate_tables(self, db, tables, timeout, check_only).await
    }

    async fn execute_without_index_order(
        &self,
        role: &RoleRef,
        _key: &PseudonymKey,
        request: &StatementRequest,
    ) -> Result<StatementOutcome, EngineError> {
        session::execute(self, role, request, false).await
    }

    async fn apply_migration(
        &self,
        db: &DatabaseRef,
        _key: &PseudonymKey,
        request: &MigrationRequest,
        sync: &dyn CatalogSync,
    ) -> Result<MigrationOutcome, EngineError> {
        let out = session::apply_migration(self, db, request, sync).await;
        // A committed `up` may have made or changed tables: the app roles get their grants
        // again (card D-5).
        if !request.dry_run
            && matches!(&out, Ok(_) | Err(EngineError::CatalogSync(_)))
            && let Ok(state) = self.resolve(db).await
        {
            app_roles::regrant_all(self, &state).await;
        }
        out
    }

    async fn sync_lens(
        &self,
        db: &DatabaseRef,
        _key: &PseudonymKey,
        sync: &dyn CatalogSync,
    ) -> Result<Catalog, EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let _ops = state.ops.lock().await;
        let _lens = state.lens.write().await;
        let catalog = setup::sync_and_rebuild(self, &state, sync, false).await?;
        drop(_lens);
        drop(_ops);
        app_roles::regrant_all(self, &state).await;
        Ok(catalog)
    }

    async fn copy_database(
        &self,
        source: &DatabaseRef,
        source_key: &PseudonymKey,
        new: &NewDatabase,
        data: &CopyData,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError> {
        copy::copy_database(self, source, source_key, new, data, key).await
    }

    fn supports_restore_points(&self) -> bool {
        true
    }

    async fn create_restore_point(
        &self,
        db: &DatabaseRef,
    ) -> Result<RestorePointMark, EngineError> {
        copy::create_restore_point(self, db).await
    }

    async fn restore_point_marks(
        &self,
        db: &DatabaseRef,
    ) -> Result<Vec<RestorePointMark>, EngineError> {
        let state = self.resolve(db).await?;
        Ok(copy::restore_points(self, &state.name)
            .await?
            .into_iter()
            .map(|(at, wal_lsn, _)| RestorePointMark { at, wal_lsn })
            .collect())
    }

    async fn reopen_after_interrupted_restore(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        copy::reopen_after_interrupted_restore(self, db).await
    }

    async fn drop_restore_point(
        &self,
        db: &DatabaseRef,
        mark: &RestorePointMark,
    ) -> Result<(), EngineError> {
        copy::drop_restore_point(self, db, mark).await
    }

    async fn restore_into_new(
        &self,
        source: &DatabaseRef,
        at: &RestorePointMark,
        new: &NewDatabase,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError> {
        copy::restore_into_new(self, source, at, new, key).await
    }

    async fn restore_in_place(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
        key: &PseudonymKey,
    ) -> Result<(), EngineError> {
        copy::restore_in_place(self, db, at, key).await?;
        unfinished::mark_again(self, db).await;
        Ok(())
    }

    async fn restore_in_place_keeping(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
        key: &PseudonymKey,
        safety: &RestorePointMark,
        fence: &dyn crate::Fence,
    ) -> Result<(), crate::RestoreFailure> {
        copy::restore_in_place_keeping(self, db, at, key, Some((safety, fence))).await?;
        unfinished::mark_again(self, db).await;
        Ok(())
    }

    async fn export(&self, db: &DatabaseRef, format: ExportFormat) -> Result<Export, EngineError> {
        export::export(self, db, format).await
    }

    async fn create_app_role(
        &self,
        db: &DatabaseRef,
        kind: RoleKind,
        binding: Uuid,
    ) -> Result<AppRole, EngineError> {
        app_roles::create(self, db, kind, binding).await
    }

    async fn app_roles(&self, db: &DatabaseRef) -> Result<Vec<AppRole>, EngineError> {
        app_roles::list(self, db).await
    }

    async fn app_credentials(
        &self,
        role: &RoleRef,
        valid_for: Duration,
    ) -> Result<AppCredentials, EngineError> {
        app_roles::credentials(self, role, None, valid_for).await
    }

    async fn app_credentials_for(
        &self,
        role: &RoleRef,
        holder: Uuid,
        fence: &dyn crate::Fence,
        valid_for: Duration,
    ) -> Result<AppCredentials, EngineError> {
        app_roles::credentials(self, role, Some((holder, fence)), valid_for).await
    }

    async fn end_older_app_credentials(
        &self,
        role: &RoleRef,
        holder: Uuid,
        keep_for: Duration,
    ) -> Result<(), EngineError> {
        app_roles::end_older(self, role, holder, keep_for).await
    }

    async fn suspend_app_role(&self, role: &RoleRef) -> Result<(), EngineError> {
        app_roles::set_login(self, role, false).await
    }

    async fn resume_app_role(&self, role: &RoleRef) -> Result<(), EngineError> {
        app_roles::set_login(self, role, true).await
    }

    async fn drop_app_role(&self, role: &RoleRef) -> Result<(), EngineError> {
        app_roles::drop_role(self, role).await
    }

    async fn suspend_app_access(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        app_roles::set_access(self, db, false).await
    }

    async fn resume_app_access(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        app_roles::set_access(self, db, true).await
    }
}
