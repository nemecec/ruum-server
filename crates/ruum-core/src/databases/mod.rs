//! Database nodes (design section 8; `docs/STEP2.md`, area 3): `createDatabase`, `getDatabase`
//! and `updateDatabaseManifest` (card D-1).
//!
//! A database is a typed node of type `database`, owned by the first-party provider
//! `ruum.database` ([`provider::DatabaseProvider`]). The platform keeps the node, its manifest
//! versions and the `typed_nodes` row (the control loop of section 8.1); the provider makes the
//! database in an engine (`ruum-dbengine`: Postgres on the shared data cluster, SQLite with card
//! E-3, the memory engine for tests) and keeps the `databases` and `database_roles` rows.
//!
//! [`DatabaseService`] is what the API and MCP faces call:
//!
//! - `create`: `edit` on the parent folder (agents: `max_role` `edit`); a guest, or an agent of
//!   a guest, only while the tenant policy `guests_create_resources` is true (decision 0004-10);
//!   a valid manifest ([`manifest`]); an engine that this server has; room in the plan
//!   (`plan_limit_reached`, C-21). Then the node, its first manifest version and its
//!   `typed_nodes` row in one transaction ([`crate::nodes::NodeStore::create_typed`]), and the
//!   provider starts provisioning. The answer is `202` with status `provisioning`; the provider
//!   reports `ready` when the engine has the database.
//! - `get`: `view`; the status, the generation, the size from the engine, the plan limits and
//!   what the caller may do. No engine error text reaches a caller: the provider stores fixed
//!   texts only (decision 0004-8).
//! - `update_manifest`: `manage`; the manifest rules ([`manifest::check`]); a new manifest
//!   version, then the provider applies it. A node in the trash is refused (`409 conflict`), so
//!   the reconciler never applies a manifest to a suspended node (review-P-2 note 7).
//!
//! Engines: an engine kind that the server has no engine for fails with `422
//! validation_failed` before anything is written (no node). The server never uses the memory
//! engine: without a data cluster (`RUUM_DBHOST_URL`) every `createDatabase` fails so, and
//! `engine: sqlite` fails so until card E-3 (`ruum-server`, `wiring.rs`). Only
//! [`Services::in_memory`](crate::Services::in_memory) and the test kit use the memory engine.
//!
//! The submodules of later cards are declared here, so they never edit this file:
//! `migrations` (D-2), `branches` (D-3), `backups` (D-4), `classes` (K-1), `query` (Q-1) and
//! `access` (A-1).

pub mod access;
pub mod app_roles;
pub mod backups;
pub mod branches;
pub mod classes;
pub mod copy_jobs;
pub mod manifest;
pub mod migrations;
pub mod provider;
pub mod query;

/// The engines (`ruum-dbengine`), for the crates that wire the services.
pub use ruum_dbengine as engine;

use crate::actor::{Context, PrincipalKind};
use crate::authz::{self, Authz, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, VersionId};
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use crate::nodes::{NewTyped, Node, NodeKind, NodeStore, OnConflict};
use crate::paging::{Page, PageRequest};
use crate::providers::store::{ReportOutcome, TypedNodeRow, TypedNodeStore};
use crate::providers::{
    ApplyManifestRequest, CreateTypedNodeRequest, DataCopy, ProviderState, ProviderStatus, Source,
};
use crate::tenants::{DatabaseUsage, MemberRole, TenantStore, database_limits};
use crate::versions::{Version, VersionFilter};
use async_trait::async_trait;
use ruum_dbengine::{DatabaseEngine, DatabaseRef, EngineKind, EngineRole};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;

/// The provider ID of databases.
pub const PROVIDER_ID: &str = "ruum.database";
/// The node type of a database.
pub const NODE_TYPE: &str = "database";
/// The `$id` of the manifest schema.
pub const MANIFEST_SCHEMA_ID: &str = "https://ruum.space/contracts/manifests/database.schema.json";

// ------------------------------------------------------------------------------- engines

/// The engines of this server, by the engine of the manifest. A missing engine refuses
/// `createDatabase` with `422` before a node exists.
#[derive(Clone, Default)]
pub struct Engines {
    pub postgres: Option<Arc<dyn DatabaseEngine>>,
    pub sqlite: Option<Arc<dyn DatabaseEngine>>,
}

impl Engines {
    /// No engine: every `createDatabase` fails with `422` (a server without a data cluster).
    pub fn none() -> Self {
        Self::default()
    }

    /// One memory engine for both kinds. For tests and `Services::in_memory` only: it has no
    /// lens (decision 0004-3 is not met), so a server never uses it.
    pub fn memory() -> Self {
        let e: Arc<dyn DatabaseEngine> = Arc::new(ruum_dbengine::memory::MemoryEngine::new());
        Self {
            postgres: Some(e.clone()),
            sqlite: Some(e),
        }
    }

    pub fn get(&self, kind: EngineKind) -> Option<&Arc<dyn DatabaseEngine>> {
        match kind {
            EngineKind::Postgres => self.postgres.as_ref(),
            EngineKind::Sqlite => self.sqlite.as_ref(),
        }
    }
}

/// The `422` of an engine that this server does not have.
pub fn engine_not_available(kind: EngineKind) -> Error {
    let (message, hint) = match kind {
        EngineKind::Sqlite => (
            "the sqlite engine is not available on this server yet",
            "/engine: use engine postgres (version 17); sqlite comes with a later release",
        ),
        EngineKind::Postgres => (
            "the postgres engine is not available on this server",
            "/engine: this server has no database cluster; ask the operator",
        ),
    };
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message).with_hint(hint))
}

// ----------------------------------------------------------------------------- settings

/// The limits of one database that are not in the plan table (`DatabaseLimits`):
/// configuration, not code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatabaseSettings {
    pub statement_timeout_ms: u64,
    pub max_rows: u64,
    pub max_result_bytes: i64,
    /// The largest database that can be branched (decision 18, small databases).
    pub max_branch_source_bytes: i64,
}

impl Default for DatabaseSettings {
    fn default() -> Self {
        Self {
            statement_timeout_ms: 30_000,
            max_rows: 10_000,
            max_result_bytes: 4 * 1024 * 1024,
            max_branch_source_bytes: 1024 * 1024 * 1024,
        }
    }
}

// --------------------------------------------------------------------------- the answers

/// `DatabaseStatus`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DatabaseStatus {
    pub state: ProviderState,
    pub reason: Option<String>,
    /// A fixed text of the provider; never row values and never engine text (decision 0004-8).
    pub message: Option<String>,
    pub observed_version_id: Option<VersionId>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

impl DatabaseStatus {
    /// The status of a `typed_nodes` row. A row that is `ready` but behind its newest manifest
    /// version shows `updating` (`updateDatabaseManifest`: "the status shows `updating` until
    /// it is applied"). A node in the trash shows `suspended` (reason `in_trash`; `DatabaseState`:
    /// "in the trash ... answers no query"), whatever the provider reported last.
    pub fn of(row: &TypedNodeRow, trashed: bool) -> Self {
        let behind = row.observed_version != Some(row.desired_version);
        let serving = !matches!(
            row.state,
            ProviderState::Failed | ProviderState::Deleted | ProviderState::Suspended
        );
        if trashed && serving {
            return Self {
                state: ProviderState::Suspended,
                reason: Some("in_trash".into()),
                message: None,
                observed_version_id: row.observed_version,
                at: row.state_at,
            };
        }
        let state = match row.state {
            ProviderState::Ready if behind => ProviderState::Updating,
            s => s,
        };
        Self {
            state,
            reason: row.reason.clone(),
            message: row.message.clone(),
            observed_version_id: row.observed_version,
            at: row.state_at,
        }
    }
}

/// `DatabaseLimits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DatabaseLimits {
    /// The largest size of the database; `i64::MAX` when the plan has no limit.
    pub max_size_bytes: i64,
    pub statement_timeout_ms: u64,
    pub max_rows: u64,
    pub max_result_bytes: i64,
    pub max_branch_source_bytes: i64,
}

/// `DatabasePermissions`: what the caller may do now, after the scope and, for an agent, its
/// grants ([`DatabasePermissions::with_grants`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DatabasePermissions {
    pub query_read: bool,
    pub query_write: bool,
    pub change_schema: bool,
    pub write_live: bool,
    pub read_personal: bool,
    pub read_secret: bool,
}

impl DatabasePermissions {
    /// The permissions of a role on a live database, for a person or an agent.
    pub fn of(role: Option<Role>, agent: bool) -> Self {
        let at = |r: Role| role.is_some_and(|x| x >= r);
        Self {
            query_read: at(Role::View),
            // An agent writes on a live database only with a `write_live` grant (A-1).
            query_write: at(Role::Edit) && !agent,
            change_schema: at(Role::Manage),
            write_live: at(Role::Edit) && !agent,
            read_personal: at(Role::View) && !agent,
            read_secret: at(Role::Manage) && !agent,
        }
    }

    /// Adds the live grants of an agent (`grants::active`): `write_live` (or a branch with
    /// `masked` or `schema_only` data) lets it write where its role (after the scope) has
    /// `edit`; `read_personal` shows it real `personal` values where it has `view`.
    async fn with_grants(
        &mut self,
        svc: &DatabaseService,
        ctx: &Context,
        node: NodeId,
        role: Option<Role>,
        row: Option<&DatabaseRow>,
    ) -> Result<()> {
        use access::grants::{GrantKind, active};
        let d = svc.deps();
        let agent = crate::ids::AgentId(ctx.actor.actor.id.0);
        let now = crate::now();
        let draft = row.is_some_and(|r| {
            matches!(
                r.branch_data,
                Some(crate::providers::DataCopy::Masked | crate::providers::DataCopy::SchemaOnly)
            )
        });
        let edit = role.is_some_and(|r| r >= Role::Edit);
        let live = draft
            || active(
                &*d.grants,
                &*d.authz,
                ctx.tenant,
                node,
                agent,
                GrantKind::WriteLive,
                now,
            )
            .await?
            .is_some();
        let personal = active(
            &*d.grants,
            &*d.authz,
            ctx.tenant,
            node,
            agent,
            GrantKind::ReadPersonal,
            now,
        )
        .await?
        .is_some();
        self.write_live = live && edit;
        self.query_write = self.write_live;
        self.read_personal = personal && self.query_read;
        Ok(())
    }
}

/// `Database`.
#[derive(Clone, Debug, Serialize)]
pub struct Database {
    pub node: Node,
    pub manifest: Value,
    pub manifest_version_id: VersionId,
    pub status: DatabaseStatus,
    pub size_bytes: i64,
    pub limits: DatabaseLimits,
    pub branch_of: Option<NodeId>,
    pub branch_data: Option<DataCopy>,
    /// `PitrWindow`, or `null` while there is no backup (card D-4).
    pub pitr_window: Option<Value>,
    /// Columns that wait for a person (card K-1 syncs the catalog; 0 until then).
    pub unconfirmed_columns: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_permissions: Option<DatabasePermissions>,
}

// ------------------------------------------------------------------------------ requests

/// `CreateDatabaseRequest.source`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateSource {
    pub kind: String,
    #[serde(default)]
    pub node_id: Option<NodeId>,
}

/// `CreateDatabaseRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateDatabase {
    pub parent_id: NodeId,
    pub name: String,
    pub manifest: Value,
    #[serde(default)]
    pub source: Option<CreateSource>,
    #[serde(default)]
    pub on_conflict: OnConflict,
}

/// `UpdateDatabaseManifestRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct UpdateManifest {
    pub manifest: Value,
    #[serde(default)]
    pub label: Option<String>,
}

// ------------------------------------------------------------------------------- the store

/// A `databases` row: where the data of a database node lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseRow {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub engine: EngineKind,
    pub engine_version: String,
    pub cluster: String,
    pub engine_name: String,
    pub branch_of: Option<NodeId>,
    pub branch_data: Option<DataCopy>,
    /// `NULL`: the tenant key (decision 0004-25).
    pub key_node_id: Option<NodeId>,
    pub extensions: Vec<String>,
    pub size_bytes: i64,
}

impl DatabaseRow {
    /// The engine's reference of the database.
    pub fn database_ref(&self) -> DatabaseRef {
        DatabaseRef {
            tenant_id: self.tenant_id.0,
            node_id: self.node_id.0,
            cluster: self.cluster.clone(),
            engine_name: self.engine_name.clone(),
        }
    }
}

/// The platform side of database nodes: the manifest versions and the `databases` and
/// `database_roles` rows. Every method reads and writes the rows of one tenant.
#[async_trait]
pub trait DatabaseStore: backups::BackupStore + Send + Sync {
    /// The manifest of a version of a typed node of the tenant.
    async fn manifest(&self, tenant: TenantId, version: VersionId) -> Result<Option<Value>>;

    /// Called after [`NodeStore::create_typed`] made a database node with its first manifest.
    /// The Postgres store has the version row already and does nothing.
    fn created(&self, node: &Node, version: VersionId, manifest: &Value) {
        let _ = (node, version, manifest);
    }

    /// Writes a new manifest version of a database node as its head (revision + 1), makes it
    /// the desired version of the `typed_nodes` row and writes `version.created`, in one
    /// transaction. `checked` is the desired version that the caller checked the new manifest
    /// against ([`manifest::check`]); when the desired version is another one under the row
    /// lock, someone changed the manifest in between, and the call is `409 conflict` (so an
    /// agent's write never reverts a person's change of `data_classes`). `if_revision` is the
    /// `If-Match` revision (`412`). A node in the trash is `409 conflict`; a node that is not a
    /// database is `404`.
    async fn put_manifest(
        &self,
        ctx: &Context,
        node: NodeId,
        manifest: &Value,
        label: Option<&str>,
        checked: VersionId,
        if_revision: Option<i64>,
    ) -> Result<Written<VersionId>>;

    /// The manifest versions of a database node, newest first (`listVersions` of a database
    /// node): the label, the actor and the time of each. No permission check; the caller
    /// checks `view`.
    async fn list_versions(
        &self,
        tenant: TenantId,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>>;

    /// The `databases` row of a node.
    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<DatabaseRow>>;

    /// Writes the `databases` row and its `database_roles` rows (the provider, when the engine
    /// made the database). `conflict` when the node has a row.
    async fn insert(&self, row: &DatabaseRow, roles: &[EngineRole]) -> Result<()> {
        self.insert_with_columns(row, roles, &[]).await
    }

    /// [`DatabaseStore::insert`] with the first `database_columns` rows, in one transaction.
    async fn insert_with_columns(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
    ) -> Result<()>;

    /// Writes the `databases` row of a branch (`row.branch_of` set; `branch_at` = now), its
    /// `database_roles` rows, copies of the source's applied `database_migrations` rows and
    /// `columns` (the branch's `database_columns` rows, [`branches::branch_columns`]) in one
    /// transaction (the memory store: under one lock). So no catalog sync ever sees the
    /// `databases` row of a branch without its column rows (review D-3a 1): a sync either finds
    /// no row (and does nothing) or finds every row. `conflict` when the node has a row or
    /// column rows; then nothing is written. The same transaction writes the journal entry
    /// `database.branch_created` on the source ([`BranchCreated`], card D-3b).
    async fn insert_branch(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        created: &BranchCreated,
    ) -> Result<()>;

    /// [`DatabaseStore::insert`] for a database that holds the data of another one (a copy, or a
    /// restore into a new node), in one transaction with its first `database_columns` rows
    /// ([`classes::first_rows`]: a catalog sync never sees the `databases` row without them) and
    /// with copies of the `applied` migration rows that `history` names: a publish on the new
    /// database then runs no migration whose schema is there already (card MAIL-1, DATABASES-5).
    async fn insert_copy(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        history: CopiedHistory,
    ) -> Result<()>;

    /// The classes that the data of a masked branch was masked with ([`BranchCreated`]); `None`
    /// for any other database and for a branch of a release before card MAIL-1.
    async fn masked_as(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<Vec<classes::kept::MaskedColumn>>>;

    /// Deletes the `databases` row and its roles; returns the row.
    async fn delete(&self, tenant: TenantId, node: NodeId) -> Result<Option<DatabaseRow>>;

    /// The `databases` rows of a tenant.
    async fn list_tenant(&self, tenant: TenantId) -> Result<Vec<DatabaseRow>>;

    /// The database nodes of the tenant that are not purged, per engine (also those in the
    /// trash and those still provisioning), and the branches apart (C-21). A node is a branch
    /// when its manifest names a `template` (set when the branch node is made, review D-3a 4),
    /// so a branch that is still provisioning, or that failed before its `databases` row was
    /// written, counts as a branch and never as one more engine database.
    async fn usage(&self, tenant: TenantId) -> Result<DatabaseUsage>;

    /// The approval store over the same backend (card A-2); `grants` is the grant store that an
    /// approved grant request writes to. [`build`] calls it once.
    fn approvals(
        &self,
        grants: Arc<dyn access::grants::GrantStore>,
    ) -> Arc<dyn access::approvals::ApprovalStore>;

    // ------------------------------------------------- migrations (card D-2, `migrations`)

    /// Takes the migration lock of a database (DB-2) and holds it until the lock is released
    /// or dropped: a migration holds it while it runs, a branch of the database from before its
    /// engine copy until [`DatabaseStore::insert_branch`] wrote its rows. Waits at most `wait`
    /// while another holder has it, then gives [`migrations::lock_busy`] (`503`, retryable).
    /// A waiter holds no connection of the store's pool (review D-2, 1).
    async fn lock_migrations(
        &self,
        tenant: TenantId,
        node: NodeId,
        wait: std::time::Duration,
    ) -> Result<migrations::MigrationLock>;

    /// The migration locks of `nodes` (sorted, without doubles) for an automatic rollback: all of
    /// them, or `lock_busy` after [`migrations::SWEEP_LOCK_WAIT`].
    async fn lock_rollback_databases(
        &self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<migrations::RollbackLocks> {
        let mut guards = Vec::new();
        for &node in nodes {
            guards.push(
                self.lock_migrations(tenant, node, migrations::SWEEP_LOCK_WAIT)
                    .await?,
            );
        }
        Ok(migrations::RollbackLocks {
            guards,
            transaction: None,
        })
    }

    /// The changes of the schema of `node`, whoever made them, and the journal entry of the
    /// release `target` of `app`. The caller holds the migration lock.
    async fn schema_history(
        &self,
        tenant: TenantId,
        node: NodeId,
        app: NodeId,
        target: uuid::Uuid,
    ) -> Result<migrations::SchemaHistory>;

    /// Writes a `database_restore_points` row of the database (no label; `reason` of
    /// `restore_point_reason`; the actor and `on_behalf_of` of `ctx`). Returns its ID.
    async fn insert_restore_point(
        &self,
        ctx: &Context,
        node: NodeId,
        reason: &str,
        mark: &ruum_dbengine::RestorePointMark,
    ) -> Result<uuid::Uuid> {
        self.save_point(ctx, node, reason, None, mark).await
    }

    /// Writes a migration in one transaction: the take of its approval (`approvals` is the
    /// approval store of this backend; Postgres takes in the same transaction), the
    /// `database_migrations` row and its journal entry. An applied row of the same name is
    /// `409 conflict`; then nothing is written.
    async fn record_migration(
        &self,
        ctx: &Context,
        record: migrations::MigrationRecord,
        approvals: &dyn access::approvals::ApprovalStore,
    ) -> Result<(
        migrations::MigrationRow,
        Option<crate::journal::JournalEntry>,
    )>;

    /// The applied migration of a name, if any.
    async fn applied_migration(
        &self,
        tenant: TenantId,
        node: NodeId,
        name: &str,
    ) -> Result<Option<migrations::MigrationRow>>;

    /// Deletes the intent rows `ids` of publish runs whose outcome became known (card W-3a-m):
    /// `failed` rows of `node` with the error [`migrations::OUTCOME_UNKNOWN`]. Returns how many
    /// went.
    async fn drop_migration_intents(
        &self,
        tenant: TenantId,
        node: NodeId,
        ids: &[uuid::Uuid],
    ) -> Result<usize>;

    /// The migrations of a database, newest first (by time, then ID).
    async fn list_migrations(
        &self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<migrations::MigrationRow>>;

    /// Non-blocking check whether a migration or schema change currently holds the database's
    /// migration lock (across servers on Postgres).
    async fn migration_lock_held(&self, tenant: TenantId, node: NodeId) -> Result<bool>;

    /// The migrations of every tenant whose lens waits for a rebuild
    /// ([`migrations::LENS_PENDING`]): a system scan of IDs.
    async fn lens_pending(&self) -> Result<Vec<(TenantId, NodeId, uuid::Uuid)>>;

    /// Clears [`migrations::LENS_PENDING`] of a migration. True when it was set.
    async fn clear_lens_pending(
        &self,
        tenant: TenantId,
        node: NodeId,
        id: uuid::Uuid,
    ) -> Result<bool>;

    /// Sets or clears the durable database-level mark that masking views wait for a rebuild. True
    /// when that changed the mark.
    async fn set_database_lens_pending(
        &self,
        tenant: TenantId,
        node: NodeId,
        pending: bool,
    ) -> Result<bool>;

    /// Whether the database has unbuilt masking views (`databases.lens_pending` or a legacy
    /// `database_migrations` row carrying [`migrations::LENS_PENDING`]).
    async fn has_lens_pending(&self, tenant: TenantId, node: NodeId) -> Result<bool>;

    /// Every database across all tenants whose durable `lens_pending` mark is set (a system scan
    /// of IDs for the lens sweeper).
    async fn database_lens_pending(&self) -> Result<Vec<(TenantId, NodeId)>>;

    // ----------------------------------------- durable copy/provisioning jobs (card DB-COPY)

    /// Creates a durable provisioning or copy job for `(new.tenant_id, new.node_id)` with a
    /// lease of `lease` (using the database's clock), or claims an existing running job whose
    /// lease has expired. Returns [`copy_jobs::ClaimOutcome::Busy`] when another server holds a
    /// live lease, and [`copy_jobs::ClaimOutcome::Finished`] when the job already ended.
    async fn start_or_claim_copy_job(
        &self,
        new: &copy_jobs::NewCopyJob,
        lease: std::time::Duration,
    ) -> Result<copy_jobs::ClaimOutcome>;

    /// Claims an existing running job whose lease has expired according to the database's clock.
    async fn claim_expired_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        lease: std::time::Duration,
    ) -> Result<copy_jobs::ClaimOutcome>;

    /// Extends the lease of a running job while `claim_token` still holds an unexpired lease.
    async fn renew_copy_lease(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        lease: std::time::Duration,
    ) -> Result<bool>;

    /// Adds the name of the engine database that this attempt is about to make, while
    /// `claim_token` still holds an unexpired lease. Before the engine call, with a fresh name
    /// each time. Returns `false` if the lease was lost: then nothing may be made.
    async fn add_copy_engine_name(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        cluster: &str,
        engine_name: &str,
    ) -> Result<bool>;

    /// Atomically verifies `claim_token` and its unexpired lease, writes the `databases` row and
    /// its related metadata (`roles`, `columns`, copied migrations, journal entry), and marks the
    /// job `ready`. Returns [`copy_jobs::FinishOutcome::LeaseLost`] without writing anything if
    /// the lease expired, another server claimed the job, or the target node was purged.
    async fn finish_copy_job(
        &self,
        claim_token: uuid::Uuid,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        finish: copy_jobs::CopyFinish<'_>,
        made: copy_jobs::CopyMade<'_>,
    ) -> Result<copy_jobs::FinishOutcome>;

    /// Ends the hold of `claim_token` without a database ([`copy_jobs::CopyStop`]): the job
    /// failed, waits for its next try, or found the database made. Returns `false` if the lease
    /// was lost (nothing changed).
    async fn stop_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        stop: copy_jobs::CopyStop<'_>,
    ) -> Result<bool>;

    /// The durable provisioning or copy job of a node, if any.
    async fn get_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<copy_jobs::CopyJob>>;

    /// Running copy jobs across all tenants whose lease or wait has ended, the oldest first
    /// (system scan of IDs only).
    async fn expired_copy_jobs(&self, limit: usize) -> Result<Vec<(TenantId, NodeId)>>;

    /// The engine names of all `databases` rows and of all running copy jobs, of every tenant
    /// (system scan of names only): what the sweep of unknown engine databases compares with.
    async fn known_engine_names(&self) -> Result<Vec<String>>;

    /// The engine database of every `databases` row, of every tenant (system scan of IDs and
    /// names only): what gets the mark of a database that was handed out.
    async fn database_refs(&self) -> Result<Vec<DatabaseRef>>;

    /// Deletes the job of a purged node: an ended one, or with `claim_token` the one that the
    /// caller holds. False: a running job is there, which may still make a database.
    async fn delete_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: Option<uuid::Uuid>,
    ) -> Result<bool>;

    /// All copy jobs of a tenant (tenant deletion).
    async fn list_copy_jobs_tenant(&self, tenant: TenantId) -> Result<Vec<copy_jobs::CopyJob>>;

    /// True when the node currently has `trashed_at` set.
    async fn is_node_trashed(&self, tenant: TenantId, node: NodeId) -> Result<bool>;

    /// True when the node was purged: it is gone, or only its hidden tombstone is left until the
    /// provider took `purged`.
    async fn is_node_purged(&self, tenant: TenantId, node: NodeId) -> Result<bool>;
}

/// The journal entry `database.branch_created` that [`DatabaseStore::insert_branch`] writes
/// with the rows of a branch (card D-3b; `contracts/events/database.branch_created.schema.json`).
/// The entry is on the source database (`row.branch_of`), with the source's revision, by the
/// principal pair that asked for the branch; its data are the branch's node ID, its data copy,
/// its `branch_at` and the number of constraints the masking left out (names only in the
/// branch's status, never here).
#[derive(Clone, Debug)]
pub struct BranchCreated {
    pub by: crate::actor::Actor,
    pub constraints_left_out: usize,
    /// The classes that the data of a masked branch was masked with (card MAIL-1, DATABASES-4);
    /// stored with the branch, not in the journal. `None` for a branch that is not masked.
    pub masked_as: Option<Vec<classes::kept::MaskedColumn>>,
}

/// Whose migrations a new database with copied data has applied ([`DatabaseStore::insert_copy`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopiedHistory {
    /// The migrations that are applied on this database now.
    Of(NodeId),
    /// The migrations that were applied on `source` at its restore point `point`. A point of a
    /// release before card MAIL-1 does not know them: then no row is copied.
    At { source: NodeId, point: uuid::Uuid },
}

impl BranchCreated {
    fn context(&self, tenant: TenantId) -> Context {
        Context {
            tenant,
            actor: self.by,
            scope: None,
            idempotency_key: None,
        }
    }

    fn entry(&self, row: &DatabaseRow, revision: i64, branch_at: OffsetDateTime) -> NewEntry {
        NewEntry {
            node_id: row.branch_of,
            revision: Some(revision),
            event: EventType::DatabaseBranchCreated,
            data: serde_json::json!({
                "branch_id": row.node_id,
                "data": row.branch_data.map(data_copy_name),
                "branch_at": branch_at
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
                "constraints_left_out": self.constraints_left_out,
            }),
        }
    }
}

// ---------------------------------------------------------------------------- the memory

/// The in-memory store. It writes manifest versions through the in-memory node store
/// (`set_head`), journal and typed node store.
pub struct MemoryDatabaseStore {
    nodes: Arc<crate::nodes::memory::MemoryNodeStore>,
    journal: Arc<crate::journal::memory::MemoryJournal>,
    typed: Arc<crate::providers::store::MemoryTypedNodeStore>,
    /// The column store of the same memory services: [`DatabaseStore::insert_branch`] writes
    /// a branch's column rows under this store's lock ([`Self::columns`]).
    columns: Arc<classes::MemoryColumnStore>,
    inner: Mutex<MemDbInner>,
    /// The migration locks (card D-2).
    migration_locks: migrations::store::MemoryLocks,
}

#[derive(Default)]
struct MemDbInner {
    manifests: HashMap<(TenantId, VersionId), Value>,
    /// The manifest versions of each database node, oldest first.
    versions: HashMap<(TenantId, NodeId), Vec<Version>>,
    /// The database nodes and their engine (until purged).
    nodes: HashMap<(TenantId, NodeId), EngineKind>,
    rows: HashMap<(TenantId, NodeId), (DatabaseRow, Vec<EngineRole>)>,
    /// The database nodes whose first manifest names a `template` (branches), until purged.
    branches: std::collections::HashSet<(TenantId, NodeId)>,
    /// `database_migrations` (card D-2).
    migrations: Vec<migrations::MigrationRow>,
    /// Restore points of every reason, including audit references after expiry.
    restore_points: Vec<access::grants::RestorePointRow>,
    dropped_points: std::collections::HashSet<uuid::Uuid>,
    /// The classes and the applied migrations of each restore point (card MAIL-1).
    point_facts: HashMap<uuid::Uuid, backups::PointFacts>,
    /// The classes that each masked branch was masked with (card MAIL-1).
    masked_as: HashMap<(TenantId, NodeId), Vec<classes::kept::MaskedColumn>>,
    restores: Vec<(backups::RestoreJob, Option<bool>)>,
    restore_preparing: std::collections::HashSet<(TenantId, NodeId)>,
    /// Databases whose masking views wait for a rebuild (`databases.lens_pending`).
    lens_pending: std::collections::HashSet<(TenantId, NodeId)>,
    /// Restore jobs that a recovery claimed (`database_restores.recovery_claimed_at`).
    restore_claims: std::collections::HashSet<uuid::Uuid>,
    /// Durable provisioning and copy jobs (`database_copy_jobs`, card DB-COPY).
    copy_jobs: HashMap<(TenantId, NodeId), copy_jobs::MemCopyJob>,
    /// The calls of `start_or_claim_copy_job` that fail next (tests).
    #[cfg(test)]
    fail_job_starts: usize,
}

impl MemoryDatabaseStore {
    pub fn new(
        nodes: Arc<crate::nodes::memory::MemoryNodeStore>,
        journal: Arc<crate::journal::memory::MemoryJournal>,
        typed: Arc<crate::providers::store::MemoryTypedNodeStore>,
    ) -> Self {
        let columns = Arc::new(classes::MemoryColumnStore::new(
            nodes.clone(),
            journal.clone(),
        ));
        Self {
            nodes,
            journal,
            typed,
            columns,
            inner: Mutex::new(MemDbInner::default()),
            migration_locks: migrations::store::MemoryLocks::default(),
        }
    }

    /// The column store that shares this store's branch writes; the memory services use it as
    /// their `ColumnStore`.
    pub fn columns(&self) -> Arc<classes::MemoryColumnStore> {
        self.columns.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemDbInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The roles of a database, for tests.
    pub fn roles(&self, tenant: TenantId, node: NodeId) -> Vec<EngineRole> {
        self.lock()
            .rows
            .get(&(tenant, node))
            .map(|(_, r)| r.clone())
            .unwrap_or_default()
    }
}

fn engine_of(manifest: &Value) -> Option<EngineKind> {
    manifest::EngineSpec::of(manifest).ok().map(|s| s.engine)
}

impl MemoryDatabaseStore {
    /// The `databases` row, its roles and its first column rows. `conflict` when the node has a
    /// row; then nothing is written.
    fn put_rows(
        &self,
        inner: &mut MemDbInner,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
    ) -> Result<()> {
        let key = (row.tenant_id, row.node_id);
        if inner.rows.contains_key(&key) {
            return Err(Error::api(
                ErrorCode::Conflict,
                format!("database {} has a row", row.node_id),
            ));
        }
        if !columns.is_empty() {
            self.columns.put_new(row.tenant_id, row.node_id, columns)?;
        }
        inner.rows.insert(key, (row.clone(), roles.to_vec()));
        inner.nodes.entry(key).or_insert(row.engine);
        Ok(())
    }

    /// The rows of [`DatabaseStore::insert_branch`]; `revision` is that of the source.
    fn put_branch(
        &self,
        inner: &mut MemDbInner,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        created: &BranchCreated,
        revision: i64,
    ) -> Result<()> {
        self.put_rows(inner, row, roles, columns)?;
        let key = (row.tenant_id, row.node_id);
        if let Some(source) = row.branch_of {
            migrations::store::mem_copy_applied(
                &mut inner.migrations,
                row.tenant_id,
                source,
                row.node_id,
                None,
            );
        }
        inner.branches.insert(key);
        if let Some(m) = &created.masked_as {
            inner.masked_as.insert(key, m.clone());
        }
        self.journal.append(
            &created.context(row.tenant_id),
            created.entry(row, revision, crate::now()),
        )?;
        Ok(())
    }

    /// The rows of [`DatabaseStore::insert_copy`].
    fn put_copy(
        &self,
        inner: &mut MemDbInner,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        history: CopiedHistory,
    ) -> Result<()> {
        self.put_rows(inner, row, roles, columns)?;
        let (source, ids) = match history {
            CopiedHistory::Of(source) => (source, None),
            CopiedHistory::At { source, point } => {
                let known = inner.point_facts.get(&point);
                match known.and_then(|f| f.applied.clone()) {
                    Some(ids) => (source, Some(ids)),
                    None => return Ok(()),
                }
            }
        };
        migrations::store::mem_copy_applied(
            &mut inner.migrations,
            row.tenant_id,
            source,
            row.node_id,
            ids.as_deref(),
        );
        Ok(())
    }
}

#[async_trait]
impl DatabaseStore for MemoryDatabaseStore {
    fn approvals(
        &self,
        grants: Arc<dyn access::grants::GrantStore>,
    ) -> Arc<dyn access::approvals::ApprovalStore> {
        Arc::new(access::approvals::MemoryApprovalStore::new(
            self.nodes.clone(),
            self.journal.clone(),
            grants,
        ))
    }

    async fn manifest(&self, tenant: TenantId, version: VersionId) -> Result<Option<Value>> {
        // A copy's first manifest version is written by the node store (card P-3) into the
        // typed node store only.
        let own = self.lock().manifests.get(&(tenant, version)).cloned();
        Ok(own.or_else(|| self.typed.manifest(tenant, version)))
    }

    fn created(&self, node: &Node, version: VersionId, manifest: &Value) {
        let tenant = node.tenant_id;
        let mut inner = self.lock();
        inner.manifests.insert((tenant, version), manifest.clone());
        inner.versions.insert(
            (tenant, node.id),
            vec![manifest_version(
                tenant,
                node.id,
                version,
                manifest,
                None,
                node.created_by,
                node.created_at,
            )],
        );
        if let Some(e) = engine_of(manifest) {
            inner.nodes.insert((tenant, node.id), e);
        }
        if manifest
            .pointer("/template/node_id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<NodeId>().ok())
            .is_some_and(|id| Some(id) == node.parent_id)
        {
            inner.branches.insert((tenant, node.id));
        }
    }

    async fn put_manifest(
        &self,
        ctx: &Context,
        node: NodeId,
        manifest: &Value,
        label: Option<&str>,
        checked: VersionId,
        if_revision: Option<i64>,
    ) -> Result<Written<VersionId>> {
        let current = self
            .nodes
            .peek(node)
            .filter(|n| n.tenant_id == ctx.tenant)
            .filter(|n| n.kind == NodeKind::Typed && n.node_type.as_deref() == Some(NODE_TYPE))
            .ok_or_else(|| Error::not_found("database"))?;
        if current.trashed_at.is_some() {
            return Err(in_trash());
        }
        if if_revision.is_some_and(|r| r != current.revision) {
            return Err(crate::nodes::rules::precondition_failed());
        }
        let desired = TypedNodeStore::get(&*self.typed, ctx.tenant, node)
            .await?
            .ok_or_else(|| Error::not_found("database"))?
            .desired_version;
        if desired != checked {
            return Err(manifest_changed());
        }
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(manifest);
        let version = VersionId::new();
        let previous = current.head_version;
        self.typed.set_desired(
            ctx.tenant,
            node,
            version,
            manifest.clone(),
            ctx.actor.into(),
        )?;
        let updated = self.nodes.set_head(ctx, node, Some(version), 0)?;
        {
            let mut inner = self.lock();
            inner
                .manifests
                .insert((ctx.tenant, version), manifest.clone());
            inner
                .versions
                .entry((ctx.tenant, node))
                .or_default()
                .push(manifest_version(
                    ctx.tenant,
                    node,
                    version,
                    manifest,
                    label,
                    ctx.actor,
                    updated.updated_at,
                ));
        }
        let e = self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(node),
                revision: Some(updated.revision),
                event: EventType::VersionCreated,
                data: crate::nodes::typed_version_created_data(
                    version,
                    previous,
                    bytes.len(),
                    &hash,
                ),
            },
        )?;
        Ok(Written {
            value: version,
            change: ChangeInfo {
                seq: Some(e.seq),
                actor: e.actor,
                at: e.at,
            },
        })
    }

    async fn list_versions(
        &self,
        tenant: TenantId,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        let after = page
            .cursor
            .as_ref()
            .map(crate::blobs::logic::decode_version_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut all: Vec<Version> = self
            .lock()
            .versions
            .get(&(tenant, node))
            .map(|vs| {
                vs.iter()
                    .filter(|v| v.tenant_id == tenant && filter.matches(v))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        all.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        let mut items: Vec<Version> = all
            .into_iter()
            .filter(|v| after.is_none_or(|(at, id)| (v.created_at, v.id) < (at, id)))
            .take(limit + 1)
            .collect();
        Ok(page_of(&mut items, limit))
    }

    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<DatabaseRow>> {
        Ok(self
            .lock()
            .rows
            .get(&(tenant, node))
            .map(|(r, _)| r.clone()))
    }

    async fn insert_with_columns(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
    ) -> Result<()> {
        // The order of the locks is that of `insert_branch`.
        self.put_rows(&mut self.lock(), row, roles, columns)
    }

    async fn insert_branch(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        created: &BranchCreated,
    ) -> Result<()> {
        let Some(source) = row.branch_of else {
            return Err(Error::Internal(
                "insert_branch of a row without branch_of".into(),
            ));
        };
        let revision = self
            .nodes
            .peek(source)
            .filter(|n| n.tenant_id == row.tenant_id)
            .map(|n| n.revision)
            .ok_or_else(|| Error::not_found("database"))?;
        // Both locks, in the order database store, then column store (no path takes them the
        // other way round): a sync reads the row through `get` and then writes the columns, so
        // it sees either no row or the row with its columns.
        self.put_branch(&mut self.lock(), row, roles, columns, created, revision)
    }

    async fn insert_copy(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        history: CopiedHistory,
    ) -> Result<()> {
        self.put_copy(&mut self.lock(), row, roles, columns, history)
    }

    async fn masked_as(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<Vec<classes::kept::MaskedColumn>>> {
        Ok(self.lock().masked_as.get(&(tenant, node)).cloned())
    }

    async fn delete(&self, tenant: TenantId, node: NodeId) -> Result<Option<DatabaseRow>> {
        let mut inner = self.lock();
        inner.restore_preparing.remove(&(tenant, node));
        inner.lens_pending.remove(&(tenant, node));
        inner.masked_as.remove(&(tenant, node));
        let MemDbInner {
            restore_points,
            dropped_points,
            point_facts,
            ..
        } = &mut *inner;
        restore_points.retain(|p| {
            if p.tenant_id == tenant && p.node_id == node {
                dropped_points.remove(&p.id);
                point_facts.remove(&p.id);
                false
            } else {
                true
            }
        });
        inner.restores.retain(|(j, _)| !j.references(tenant, node));
        if (inner.copy_jobs.get(&(tenant, node))).is_some_and(|j| !j.is_running()) {
            inner.copy_jobs.remove(&(tenant, node));
        }
        inner.nodes.remove(&(tenant, node));
        inner.branches.remove(&(tenant, node));
        Ok(inner.rows.remove(&(tenant, node)).map(|(r, _)| r))
    }

    async fn list_tenant(&self, tenant: TenantId) -> Result<Vec<DatabaseRow>> {
        let mut rows: Vec<DatabaseRow> = self
            .lock()
            .rows
            .iter()
            .filter(|((t, _), _)| *t == tenant)
            .map(|(_, (r, _))| r.clone())
            .collect();
        rows.sort_by_key(|r| r.node_id);
        Ok(rows)
    }

    async fn usage(&self, tenant: TenantId) -> Result<DatabaseUsage> {
        let inner = self.lock();
        let mut u = DatabaseUsage::default();
        for ((t, n), engine) in &inner.nodes {
            if *t != tenant {
                continue;
            }
            let row = inner.rows.get(&(*t, *n)).map(|(r, _)| r);
            if inner.branches.contains(&(*t, *n)) || row.is_some_and(|r| r.branch_of.is_some()) {
                u.branches += 1;
                continue;
            }
            let e = match engine {
                EngineKind::Postgres => &mut u.postgres,
                EngineKind::Sqlite => &mut u.sqlite,
            };
            e.count += 1;
            e.size_bytes += row.map(|r| r.size_bytes).unwrap_or(0);
        }
        // Copies whose provider has not written them yet (the `copied` hook runs later): their
        // typed rows, as the Postgres store counts them (card LIMITS-3, T-319). The engine comes
        // from the manifest; a node whose manifest names a `template` that is its parent is a
        // branch.
        for t in self.typed.live_rows(tenant, NODE_TYPE) {
            if inner.nodes.contains_key(&(tenant, t.node_id)) {
                continue;
            }
            let Some(manifest) = self.typed.manifest(tenant, t.desired_version) else {
                continue;
            };
            let parent = self
                .nodes
                .peek(t.node_id)
                .filter(|n| n.tenant_id == tenant)
                .and_then(|n| n.parent_id);
            let template = manifest
                .pointer("/template/node_id")
                .and_then(Value::as_str)
                .and_then(|id| id.parse::<NodeId>().ok());
            if template.is_some() && template == parent {
                u.branches += 1;
                continue;
            }
            match engine_of(&manifest) {
                Some(EngineKind::Postgres) => u.postgres.count += 1,
                Some(EngineKind::Sqlite) => u.sqlite.count += 1,
                None => {}
            }
        }
        Ok(u)
    }

    async fn lock_migrations(
        &self,
        tenant: TenantId,
        node: NodeId,
        wait: std::time::Duration,
    ) -> Result<migrations::MigrationLock> {
        self.migration_locks.lock(tenant, node, wait).await
    }

    async fn schema_history(
        &self,
        tenant: TenantId,
        node: NodeId,
        app: NodeId,
        target: uuid::Uuid,
    ) -> Result<migrations::SchemaHistory> {
        let entries = self.journal.entries(tenant);
        let seq_of = |on: NodeId, events: &[EventType], key: &str, id: uuid::Uuid| {
            entries
                .iter()
                .rev()
                .find(|e| {
                    e.node_id == Some(on)
                        && events.contains(&e.event)
                        && e.data[key] == serde_json::json!(id)
                })
                .map(|e| e.seq)
        };
        let inner = self.lock();
        let runs = inner
            .migrations
            .iter()
            .filter(|m| m.tenant_id == tenant && m.node_id == node && m.may_have_run())
            .map(|m| migrations::SchemaChange {
                name: Some(m.name.clone()),
                at: m.at,
                seq: seq_of(
                    node,
                    &[
                        EventType::DatabaseMigrationApplied,
                        EventType::DatabaseMigrationFailed,
                    ],
                    "migration_id",
                    m.id,
                ),
            });
        let restores = inner
            .restores
            .iter()
            .filter_map(|(job, outcome)| job.schema_barrier(tenant, node, *outcome))
            .map(|id| migrations::SchemaChange {
                name: None,
                // This store keeps no end time; its journal keeps every entry.
                at: crate::now(),
                seq: seq_of(
                    node,
                    &[
                        EventType::DatabaseRestored,
                        EventType::DatabaseRestoreFailed,
                    ],
                    "restore_id",
                    id,
                ),
            });
        Ok(migrations::SchemaHistory {
            release_seq: seq_of(app, &[EventType::AppDeployed], "deployment_id", target),
            changes: runs.chain(restores).collect(),
        })
    }

    async fn record_migration(
        &self,
        ctx: &Context,
        record: migrations::MigrationRecord,
        approvals: &dyn access::approvals::ApprovalStore,
    ) -> Result<(
        migrations::MigrationRow,
        Option<crate::journal::JournalEntry>,
    )> {
        migrations::store::mem_record(self, ctx, record, approvals).await
    }

    async fn applied_migration(
        &self,
        tenant: TenantId,
        node: NodeId,
        name: &str,
    ) -> Result<Option<migrations::MigrationRow>> {
        Ok(migrations::store::mem_applied(self, tenant, node, name))
    }

    async fn drop_migration_intents(
        &self,
        tenant: TenantId,
        node: NodeId,
        ids: &[uuid::Uuid],
    ) -> Result<usize> {
        Ok(migrations::store::mem_drop_intents(self, tenant, node, ids))
    }

    async fn list_migrations(
        &self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<migrations::MigrationRow>> {
        migrations::store::mem_list(self, tenant, node, page)
    }

    async fn migration_lock_held(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(self.migration_locks.is_locked(tenant, node))
    }

    async fn lens_pending(&self) -> Result<Vec<(TenantId, NodeId, uuid::Uuid)>> {
        Ok(migrations::store::mem_lens_pending(self))
    }

    async fn clear_lens_pending(
        &self,
        tenant: TenantId,
        node: NodeId,
        id: uuid::Uuid,
    ) -> Result<bool> {
        Ok(migrations::store::mem_clear_lens_pending(
            self, tenant, node, id,
        ))
    }

    async fn set_database_lens_pending(
        &self,
        tenant: TenantId,
        node: NodeId,
        pending: bool,
    ) -> Result<bool> {
        Ok(migrations::store::mem_set_database_lens_pending(
            self, tenant, node, pending,
        ))
    }

    async fn has_lens_pending(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(migrations::store::mem_has_lens_pending(self, tenant, node))
    }

    async fn database_lens_pending(&self) -> Result<Vec<(TenantId, NodeId)>> {
        Ok(migrations::store::mem_database_lens_pending(self))
    }

    async fn start_or_claim_copy_job(
        &self,
        new: &copy_jobs::NewCopyJob,
        lease: std::time::Duration,
    ) -> Result<copy_jobs::ClaimOutcome> {
        copy_jobs::mem_start_or_claim_copy_job(self, new, lease)
    }

    async fn claim_expired_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        lease: std::time::Duration,
    ) -> Result<copy_jobs::ClaimOutcome> {
        Ok(copy_jobs::mem_claim_expired_copy_job(
            self, tenant, node, lease,
        ))
    }

    async fn renew_copy_lease(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        Ok(copy_jobs::mem_renew_copy_lease(
            self,
            tenant,
            node,
            claim_token,
            lease,
        ))
    }

    async fn add_copy_engine_name(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        cluster: &str,
        engine_name: &str,
    ) -> Result<bool> {
        Ok(copy_jobs::mem_add_copy_engine_name(
            self,
            tenant,
            node,
            claim_token,
            cluster,
            engine_name,
        ))
    }

    async fn finish_copy_job(
        &self,
        claim_token: uuid::Uuid,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        finish: copy_jobs::CopyFinish<'_>,
        made: copy_jobs::CopyMade<'_>,
    ) -> Result<copy_jobs::FinishOutcome> {
        copy_jobs::mem_finish_copy_job(self, claim_token, row, roles, columns, finish, made).await
    }

    async fn stop_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        stop: copy_jobs::CopyStop<'_>,
    ) -> Result<bool> {
        Ok(copy_jobs::mem_stop_copy_job(
            self,
            tenant,
            node,
            claim_token,
            stop,
        ))
    }

    async fn get_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<copy_jobs::CopyJob>> {
        Ok(copy_jobs::mem_get_copy_job(self, tenant, node))
    }

    async fn expired_copy_jobs(&self, limit: usize) -> Result<Vec<(TenantId, NodeId)>> {
        Ok(copy_jobs::mem_expired_copy_jobs(self, limit))
    }

    async fn known_engine_names(&self) -> Result<Vec<String>> {
        Ok(copy_jobs::mem_known_engine_names(self))
    }

    async fn database_refs(&self) -> Result<Vec<DatabaseRef>> {
        Ok(copy_jobs::mem_database_refs(self))
    }

    async fn delete_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: Option<uuid::Uuid>,
    ) -> Result<bool> {
        Ok(copy_jobs::mem_delete_copy_job(
            self,
            tenant,
            node,
            claim_token,
        ))
    }

    async fn list_copy_jobs_tenant(&self, tenant: TenantId) -> Result<Vec<copy_jobs::CopyJob>> {
        Ok(copy_jobs::mem_list_copy_jobs_tenant(self, tenant))
    }

    async fn is_node_trashed(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(copy_jobs::mem_is_node_trashed(self, tenant, node))
    }

    async fn is_node_purged(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(copy_jobs::mem_is_node_purged(self, tenant, node))
    }
}

/// `409 conflict` when the manifest changed while a new one was checked against it.
pub fn manifest_changed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the manifest changed while this change was checked",
        )
        .with_hint("read the database again (getDatabase) and send the change again"),
    )
}

/// The `Version` of a manifest version of a typed node.
fn manifest_version(
    tenant: TenantId,
    node: NodeId,
    version: VersionId,
    manifest: &Value,
    label: Option<&str>,
    actor: crate::actor::Actor,
    at: OffsetDateTime,
) -> Version {
    let (bytes, hash) = crate::nodes::typed_manifest_bytes(manifest);
    Version {
        id: version,
        tenant_id: tenant,
        node_id: node,
        size_bytes: bytes.len() as i64,
        content_hash: crate::blobs::Hash(hash),
        content_type: Some("application/json".into()),
        restored_from: None,
        label: label.map(str::to_owned),
        actor,
        created_at: at,
    }
}

/// One page of `items` (at most `limit + 1` of them, newest first).
fn page_of(items: &mut Vec<Version>, limit: usize) -> Page<Version> {
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(crate::blobs::logic::version_cursor)
    } else {
        None
    };
    Page {
        items: std::mem::take(items),
        next_cursor,
    }
}

/// `409 conflict` for a database node in the trash.
pub fn in_trash() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "the database is in the trash")
            .with_hint("restore the node first (restoreNode)"),
    )
}

// ---------------------------------------------------------------------------- the postgres

/// The Postgres store (`versions`, `nodes`, `typed_nodes`, `databases`, `database_roles` of
/// migrations 0001 and 0004). Every statement filters by `tenant_id` and runs in a transaction
/// of the tenant (row-level security).
#[derive(Clone, Debug)]
pub struct PgDatabaseStore {
    pool: sqlx::PgPool,
    /// The pool of the migration locks (card D-2), apart from `pool` (review D-2, 1): a holder
    /// keeps one of these connections while its migration or branch copy works on `pool`, so
    /// the locks never use up the connections that the holders (or other tenants' requests)
    /// need. Made on first use, with the connect options of `pool`.
    locks: Arc<std::sync::OnceLock<sqlx::PgPool>>,
}

impl PgDatabaseStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            locks: Arc::default(),
        }
    }

    fn lock_pool(&self) -> &sqlx::PgPool {
        self.locks.get_or_init(|| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(migrations::LOCK_CONNECTIONS)
                .min_connections(0)
                .idle_timeout(std::time::Duration::from_secs(60))
                .connect_lazy_with(crate::db_pool::holder_options(&self.pool))
        })
    }
}

fn engine_from(s: &str) -> Result<EngineKind> {
    match s {
        "postgres" => Ok(EngineKind::Postgres),
        "sqlite" => Ok(EngineKind::Sqlite),
        other => Err(Error::Internal(format!("unknown database engine {other}"))),
    }
}

fn data_copy_from(s: Option<String>) -> Result<Option<DataCopy>> {
    Ok(match s.as_deref() {
        None => None,
        Some("masked") => Some(DataCopy::Masked),
        Some("schema_only") => Some(DataCopy::SchemaOnly),
        Some("full") => Some(DataCopy::Full),
        Some(other) => return Err(Error::Internal(format!("unknown data copy {other}"))),
    })
}

fn data_copy_name(d: DataCopy) -> &'static str {
    match d {
        DataCopy::Masked => "masked",
        DataCopy::SchemaOnly => "schema_only",
        DataCopy::Full => "full",
    }
}

/// The columns that [`database_row`] reads.
const DATABASE_COLUMNS: &str = "tenant_id, node_id, engine::text as engine, engine_version, \
    cluster, engine_name, branch_of, branch_data::text as branch_data, key_node_id, extensions, \
    size_bytes";

fn database_row(r: &sqlx::postgres::PgRow) -> Result<DatabaseRow> {
    use sqlx::Row;
    Ok(DatabaseRow {
        tenant_id: r.try_get("tenant_id")?,
        node_id: r.try_get("node_id")?,
        engine: engine_from(&r.try_get::<String, _>("engine")?)?,
        engine_version: r.try_get("engine_version")?,
        cluster: r.try_get("cluster")?,
        engine_name: r.try_get("engine_name")?,
        branch_of: r.try_get("branch_of")?,
        branch_data: data_copy_from(r.try_get("branch_data")?)?,
        key_node_id: r.try_get("key_node_id")?,
        extensions: r.try_get("extensions")?,
        size_bytes: r.try_get("size_bytes")?,
    })
}

/// A branch gets copies of its source's applied `database_migrations` rows as of the copy
/// (card D-3a, decision 0004-17), so it never runs a migration of its source again. Each copy
/// gets a new ID; its restore point stays with the source (`NULL`).
///
/// The rows are read when the branch's `databases` row is written, after the engine copy. No
/// migration of the source runs in between (card D-2, DB-2): a migration holds the source's
/// migration lock ([`DatabaseStore::lock_migrations`]) from before `up` runs until its row is
/// committed, and the branch's task (`branches::make_branch`) holds the same lock from before
/// the engine copy until this insert. So the applied names read here are exactly the
/// migrations whose schema changes are in the copy.
///
/// With `ids` the copies are of those rows, whatever their status is now: the migrations that were
/// applied at a restore point (card MAIL-1, DATABASES-5).
async fn copy_applied_migrations(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    source: NodeId,
    branch: NodeId,
    ids: Option<&[uuid::Uuid]>,
) -> Result<()> {
    use sqlx::Row;
    let rows = sqlx::query(
        "select name, checksum, up_sql, data_classes, error, actor_kind, actor, on_behalf_of, at \
         from database_migrations where tenant_id = $1 and node_id = $2 \
         and case when $3::uuid[] is null then status = 'applied' else id = any($3) end \
         order by at, name",
    )
    .bind(tenant)
    .bind(source)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    for r in rows {
        sqlx::query(
            "insert into database_migrations (id, tenant_id, node_id, name, checksum, up_sql, \
             data_classes, status, error, restore_point_id, actor_kind, actor, on_behalf_of, at) \
             values ($1, $2, $3, $4, $5, $6, $7, 'applied', $8, null, $9, $10, $11, $12)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(tenant)
        .bind(branch)
        .bind(r.try_get::<String, _>("name")?)
        .bind(r.try_get::<Vec<u8>, _>("checksum")?)
        .bind(r.try_get::<String, _>("up_sql")?)
        .bind(r.try_get::<Value, _>("data_classes")?)
        .bind(r.try_get::<Option<String>, _>("error")?)
        .bind(r.try_get::<PrincipalKind, _>("actor_kind")?)
        .bind(r.try_get::<uuid::Uuid, _>("actor")?)
        .bind(r.try_get::<Option<uuid::Uuid>, _>("on_behalf_of")?)
        .bind(r.try_get::<OffsetDateTime, _>("at")?)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Writes the `databases` row (with `branch_at` = now for a branch) and its `database_roles`
/// rows in `conn`'s transaction. `conflict` when the node has a row.
async fn insert_database_row(
    conn: &mut sqlx::PgConnection,
    row: &DatabaseRow,
    roles: &[EngineRole],
) -> Result<()> {
    let done = sqlx::query(
        "insert into databases (tenant_id, node_id, engine, engine_version, cluster, \
         engine_name, branch_of, branch_data, key_node_id, extensions, size_bytes, branch_at) \
         values ($1, $2, $3::database_engine, $4, $5, $6, $7, $8::data_copy, $9, $10, $11, \
         case when $7::uuid is not null then now() end) \
         on conflict do nothing",
    )
    .bind(row.tenant_id)
    .bind(row.node_id)
    .bind(manifest::engine_name(row.engine))
    .bind(&row.engine_version)
    .bind(&row.cluster)
    .bind(&row.engine_name)
    .bind(row.branch_of)
    .bind(row.branch_data.map(data_copy_name))
    .bind(row.key_node_id)
    .bind(&row.extensions)
    .bind(row.size_bytes)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::api(
            ErrorCode::Conflict,
            format!("database {} has a row", row.node_id),
        ));
    }
    for role in roles {
        sqlx::query(
            "insert into database_roles (id, tenant_id, node_id, kind, binding_id, role_name) \
             values ($1, $2, $3, $4, $5, $6)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(row.tenant_id)
        .bind(row.node_id)
        .bind(role.kind.as_str())
        .bind(role.binding)
        .bind(&role.role_name)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// The rows of [`DatabaseStore::insert_branch`], in `conn`'s transaction.
async fn insert_branch_rows(
    conn: &mut sqlx::PgConnection,
    row: &DatabaseRow,
    roles: &[EngineRole],
    columns: &[classes::ColumnRow],
    created: &BranchCreated,
) -> Result<()> {
    let Some(source) = row.branch_of else {
        return Err(Error::Internal(
            "insert_branch of a row without branch_of".into(),
        ));
    };
    insert_database_row(&mut *conn, row, roles).await?;
    copy_applied_migrations(&mut *conn, row.tenant_id, source, row.node_id, None).await?;
    if let Some(m) = &created.masked_as {
        sqlx::query("update databases set mask_plan = $3 where tenant_id = $1 and node_id = $2")
            .bind(row.tenant_id)
            .bind(row.node_id)
            .bind(sqlx::types::Json(m))
            .execute(&mut *conn)
            .await?;
    }
    for c in columns {
        classes::postgres::insert_row(&mut *conn, row.tenant_id, row.node_id, c).await?;
    }
    // The journal entry `database.branch_created` on the source (card D-3b), in the same
    // transaction: with the source's revision and the branch's `branch_at` as written.
    let revision: i64 =
        sqlx::query_scalar("select revision from nodes where tenant_id = $1 and id = $2")
            .bind(row.tenant_id)
            .bind(source)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| Error::not_found("database"))?;
    let branch_at: OffsetDateTime =
        sqlx::query_scalar("select branch_at from databases where tenant_id = $1 and node_id = $2")
            .bind(row.tenant_id)
            .bind(row.node_id)
            .fetch_one(&mut *conn)
            .await?;
    crate::journal::postgres::append(
        conn,
        &created.context(row.tenant_id),
        created.entry(row, revision, branch_at),
    )
    .await?;
    Ok(())
}

/// The rows of [`DatabaseStore::insert_copy`], in `conn`'s transaction.
async fn insert_copy_rows(
    conn: &mut sqlx::PgConnection,
    row: &DatabaseRow,
    roles: &[EngineRole],
    columns: &[classes::ColumnRow],
    history: CopiedHistory,
) -> Result<()> {
    let tenant = row.tenant_id;
    insert_database_row(&mut *conn, row, roles).await?;
    for c in columns {
        classes::postgres::insert_row(&mut *conn, tenant, row.node_id, c).await?;
    }
    match history {
        CopiedHistory::Of(source) => {
            copy_applied_migrations(&mut *conn, tenant, source, row.node_id, None).await?;
        }
        CopiedHistory::At { source, point } => {
            let facts = backups::pg_point_facts(&mut *conn, tenant, source, point).await?;
            if let Some(ids) = facts.applied {
                copy_applied_migrations(&mut *conn, tenant, source, row.node_id, Some(&ids))
                    .await?;
            }
        }
    }
    Ok(())
}

#[async_trait]
impl DatabaseStore for PgDatabaseStore {
    fn approvals(
        &self,
        _grants: Arc<dyn access::grants::GrantStore>,
    ) -> Arc<dyn access::approvals::ApprovalStore> {
        Arc::new(access::approvals::PgApprovalStore::new(self.pool.clone()))
    }

    async fn manifest(&self, tenant: TenantId, version: VersionId) -> Result<Option<Value>> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let bytes: Option<Vec<u8>> = sqlx::query_scalar(
            "select manifest from versions where tenant_id = $1 and id = $2 \
             and encoding = 'typed_manifest_v1'",
        )
        .bind(tenant)
        .bind(version)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        bytes
            .map(|b| {
                serde_json::from_slice(&b)
                    .map_err(|e| Error::Internal(format!("typed manifest: {e}")))
            })
            .transpose()
    }

    async fn put_manifest(
        &self,
        ctx: &Context,
        node: NodeId,
        manifest: &Value,
        label: Option<&str>,
        checked: VersionId,
        if_revision: Option<i64>,
    ) -> Result<Written<VersionId>> {
        use sqlx::Row;
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, ctx.tenant).await?;
        let row = sqlx::query(
            "select kind::text as kind, type, revision, head_version, trashed_at \
             from nodes where tenant_id = $1 and id = $2 for update",
        )
        .bind(ctx.tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("database"))?;
        let kind: String = row.try_get("kind")?;
        let node_type: Option<String> = row.try_get("type")?;
        if kind != "typed" || node_type.as_deref() != Some(NODE_TYPE) {
            return Err(Error::not_found("database"));
        }
        if row
            .try_get::<Option<OffsetDateTime>, _>("trashed_at")?
            .is_some()
        {
            return Err(in_trash());
        }
        let revision: i64 = row.try_get("revision")?;
        if if_revision.is_some_and(|r| r != revision) {
            return Err(crate::nodes::rules::precondition_failed());
        }
        // The `nodes` row lock above serializes every manifest write of the node, so the
        // desired version read here stays until this transaction ends.
        let desired: VersionId = sqlx::query_scalar(
            "select desired_version from typed_nodes where tenant_id = $1 and node_id = $2",
        )
        .bind(ctx.tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("database"))?;
        if desired != checked {
            return Err(manifest_changed());
        }
        let previous: Option<VersionId> = row.try_get("head_version")?;
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(manifest);
        let version = VersionId::new();
        let now = crate::now();
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, content_type, label, actor_kind, actor, on_behalf_of, created_at, \
             updated_at) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, $6, \
             'application/json', $7, $8, $9, $10, $11, $11)",
        )
        .bind(version)
        .bind(ctx.tenant)
        .bind(node)
        .bind(&bytes)
        .bind(bytes.len() as i64)
        .bind(hash.to_vec())
        .bind(label)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update nodes set head_version = $3, revision = revision + 1, updated_at = $4, \
             updated_kind = $5, updated_by = $6, updated_obo = $7 \
             where tenant_id = $1 and id = $2",
        )
        .bind(ctx.tenant)
        .bind(node)
        .bind(version)
        .bind(now)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .execute(&mut *tx)
        .await?;
        crate::providers::postgres::set_desired_version(&mut tx, ctx.tenant, node, version).await?;
        let e = crate::journal::postgres::append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(node),
                revision: Some(revision + 1),
                event: EventType::VersionCreated,
                data: crate::nodes::typed_version_created_data(
                    version,
                    previous,
                    bytes.len(),
                    &hash,
                ),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Written {
            value: version,
            change: ChangeInfo {
                seq: Some(e.seq),
                actor: ctx.actor,
                at: e.at,
            },
        })
    }

    async fn list_versions(
        &self,
        tenant: TenantId,
        node: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        use sqlx::Row;
        let after = page
            .cursor
            .as_ref()
            .map(crate::blobs::logic::decode_version_cursor)
            .transpose()?;
        let limit = page.limit() as usize;
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(
            "select id, size_bytes, content_hash, content_type, restored_from, label, \
             actor_kind, actor, on_behalf_of, created_at from versions \
             where tenant_id = $1 and node_id = $2 and encoding = 'typed_manifest_v1' \
             and ($3::principal_kind is null or actor_kind = $3) \
             and ($4::boolean is null or (label is not null) = $4) \
             and ($5::timestamptz is null or (created_at, id) < ($5, $6)) \
             order by created_at desc, id desc limit $7",
        )
        .bind(tenant)
        .bind(node)
        .bind(filter.actor_kind)
        .bind(filter.labeled)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut items = rows
            .iter()
            .map(|r| {
                let hash: Vec<u8> = r.try_get("content_hash")?;
                let hash: [u8; 32] = hash
                    .try_into()
                    .map_err(|_| Error::Internal("a stored hash is not 32 bytes".into()))?;
                Ok(Version {
                    id: r.try_get("id")?,
                    tenant_id: tenant,
                    node_id: node,
                    size_bytes: r.try_get("size_bytes")?,
                    content_hash: crate::blobs::Hash(hash),
                    content_type: r.try_get("content_type")?,
                    restored_from: r.try_get("restored_from")?,
                    label: r.try_get("label")?,
                    actor: crate::actor::Actor {
                        actor: crate::actor::PrincipalRef {
                            kind: r.try_get("actor_kind")?,
                            id: crate::ids::PrincipalId(r.try_get("actor")?),
                        },
                        on_behalf_of: r
                            .try_get::<Option<uuid::Uuid>, _>("on_behalf_of")?
                            .map(crate::ids::UserId),
                    },
                    created_at: r.try_get("created_at")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(page_of(&mut items, limit))
    }

    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<DatabaseRow>> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {DATABASE_COLUMNS} from databases where tenant_id = $1 and node_id = $2"
        )))
        .bind(tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(database_row).transpose()
    }

    async fn insert_with_columns(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
    ) -> Result<()> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, row.tenant_id).await?;
        insert_database_row(&mut tx, row, roles).await?;
        for c in columns {
            classes::postgres::insert_row(&mut tx, row.tenant_id, row.node_id, c).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn insert_branch(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        created: &BranchCreated,
    ) -> Result<()> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, row.tenant_id).await?;
        insert_branch_rows(&mut tx, row, roles, columns, created).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn insert_copy(
        &self,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        history: CopiedHistory,
    ) -> Result<()> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, row.tenant_id).await?;
        insert_copy_rows(&mut tx, row, roles, columns, history).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn masked_as(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<Vec<classes::kept::MaskedColumn>>> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let plan: Option<Option<sqlx::types::Json<Vec<classes::kept::MaskedColumn>>>> =
            sqlx::query_scalar(
                "select mask_plan from databases where tenant_id = $1 and node_id = $2",
            )
            .bind(tenant)
            .bind(node)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(plan.flatten().map(|j| j.0))
    }

    async fn delete(&self, tenant: TenantId, node: NodeId) -> Result<Option<DatabaseRow>> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        // The rows that refer to the database go first, in the order of their foreign keys
        // (card P-3: a purge of a database with columns, grants or a query log deletes it).
        for stmt in [
            "delete from database_queries where tenant_id = $1 and node_id = $2",
            "delete from database_approvals where tenant_id = $1 and node_id = $2",
            "delete from database_access_grants where tenant_id = $1 and node_id = $2",
            "delete from database_restores where tenant_id = $1 \
             and (node_id = $2 or target_node_id = $2)",
            "delete from database_migrations where tenant_id = $1 and node_id = $2",
            "delete from database_restore_points where tenant_id = $1 and node_id = $2",
            "delete from database_columns where tenant_id = $1 and node_id = $2",
            "delete from database_roles where tenant_id = $1 and node_id = $2",
            "delete from database_copy_jobs where tenant_id = $1 and node_id = $2 \
             and state <> 'running'",
        ] {
            sqlx::query(stmt)
                .bind(tenant)
                .bind(node)
                .execute(&mut *tx)
                .await?;
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from databases where tenant_id = $1 and node_id = $2 \
             returning {DATABASE_COLUMNS}"
        )))
        .bind(tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(database_row).transpose()
    }

    async fn list_tenant(&self, tenant: TenantId) -> Result<Vec<DatabaseRow>> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {DATABASE_COLUMNS} from databases where tenant_id = $1 order by node_id"
        )))
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(database_row).collect()
    }

    async fn usage(&self, tenant: TenantId) -> Result<DatabaseUsage> {
        use sqlx::Row;
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        // The engine of a node that is still provisioning comes from its newest manifest.
        let rows = sqlx::query(
            "select coalesce(d.engine::text, convert_from(v.manifest, 'UTF8')::jsonb ->> 'engine') \
             as engine, (d.branch_of is not null \
             or (convert_from(v.manifest, 'UTF8')::jsonb #>> '{template,node_id}') = n.parent_id::text) is true as branch, \
             count(*) as n, \
             coalesce(sum(d.size_bytes), 0)::bigint as size \
             from typed_nodes t \
             join nodes n on n.tenant_id=t.tenant_id and n.id=t.node_id \
             join versions v on v.tenant_id = t.tenant_id and v.id = t.desired_version \
             left join databases d on d.tenant_id = t.tenant_id and d.node_id = t.node_id \
             where t.tenant_id = $1 and t.type = 'database' and t.state <> 'deleted' \
             group by 1, 2",
        )
        .bind(tenant)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut u = DatabaseUsage::default();
        for r in rows {
            let n = r.try_get::<i64, _>("n")?.max(0) as u32;
            if r.try_get::<bool, _>("branch")? {
                u.branches += n;
                continue;
            }
            let e = match r.try_get::<Option<String>, _>("engine")?.as_deref() {
                Some("postgres") => &mut u.postgres,
                Some("sqlite") => &mut u.sqlite,
                _ => continue,
            };
            e.count += n;
            e.size_bytes += r.try_get::<i64, _>("size")?;
        }
        Ok(u)
    }

    async fn lock_migrations(
        &self,
        tenant: TenantId,
        node: NodeId,
        wait: std::time::Duration,
    ) -> Result<migrations::MigrationLock> {
        migrations::store::pg_lock(self.lock_pool(), tenant, node, wait).await
    }

    async fn lock_rollback_databases(
        &self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<migrations::RollbackLocks> {
        Ok(migrations::RollbackLocks {
            guards: Vec::new(),
            transaction: Some(
                migrations::store::pg_locks(
                    self.lock_pool(),
                    tenant,
                    nodes,
                    migrations::SWEEP_LOCK_WAIT,
                )
                .await?,
            ),
        })
    }

    async fn schema_history(
        &self,
        tenant: TenantId,
        node: NodeId,
        app: NodeId,
        target: uuid::Uuid,
    ) -> Result<migrations::SchemaHistory> {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, tenant).await?;
        let release_seq = sqlx::query_scalar(
            "select max(seq) from journal where tenant_id = $1 and node_id = $2 \
             and type = 'app.deployed' and data->>'deployment_id' = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(target.to_string())
        .fetch_one(&mut *tx)
        .await?;
        let rows: Vec<(Option<String>, OffsetDateTime, Option<i64>)> = sqlx::query_as(
            "with entries as materialized ( \
                 select seq, type, data from journal \
                 where tenant_id = $1 and node_id = $2 \
                   and type in ('database.migration_applied', 'database.migration_failed', \
                                'database.restore_started', 'database.restored', \
                                'database.restore_failed') \
             ) \
             select m.name, m.at, (select max(e.seq) from entries e \
                 where e.type in ('database.migration_applied', 'database.migration_failed') \
                   and e.data->>'migration_id' = m.id::text) \
             from database_migrations m \
             where m.tenant_id = $1 and m.node_id = $2 \
               and (m.status = 'applied' \
                    or (m.status = 'failed' and starts_with(m.error, $3))) \
             union all \
             select null, r.finished_at, (select max(e.seq) from entries e \
                 where e.type in ('database.restored', 'database.restore_failed') \
                   and e.data->>'restore_id' = r.id::text) \
             from database_restores r \
             where r.tenant_id = $1 and r.node_id = $2 and r.in_place \
               and r.finished_at is not null \
               and (r.state <> 'ready' or not exists (select 1 from entries e \
                    where e.type = 'database.restore_started' \
                      and e.data->>'restore_id' = r.id::text \
                      and e.data->>'trigger' = 'publish_failed'))",
        )
        .bind(tenant)
        .bind(node)
        .bind(migrations::OUTCOME_UNKNOWN)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(migrations::SchemaHistory {
            release_seq,
            changes: rows
                .into_iter()
                .map(|(name, at, seq)| migrations::SchemaChange { name, at, seq })
                .collect(),
        })
    }

    async fn record_migration(
        &self,
        ctx: &Context,
        record: migrations::MigrationRecord,
        _approvals: &dyn access::approvals::ApprovalStore,
    ) -> Result<(
        migrations::MigrationRow,
        Option<crate::journal::JournalEntry>,
    )> {
        migrations::store::pg_record(&self.pool, ctx, record).await
    }

    async fn applied_migration(
        &self,
        tenant: TenantId,
        node: NodeId,
        name: &str,
    ) -> Result<Option<migrations::MigrationRow>> {
        migrations::store::pg_applied(&self.pool, tenant, node, name).await
    }

    async fn drop_migration_intents(
        &self,
        tenant: TenantId,
        node: NodeId,
        ids: &[uuid::Uuid],
    ) -> Result<usize> {
        migrations::store::pg_drop_intents(&self.pool, tenant, node, ids).await
    }

    async fn list_migrations(
        &self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<migrations::MigrationRow>> {
        migrations::store::pg_list(&self.pool, tenant, node, page).await
    }

    async fn migration_lock_held(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        migrations::store::pg_lock_held(&self.pool, tenant, node).await
    }

    async fn lens_pending(&self) -> Result<Vec<(TenantId, NodeId, uuid::Uuid)>> {
        migrations::store::pg_lens_pending(&self.pool).await
    }

    async fn clear_lens_pending(
        &self,
        tenant: TenantId,
        node: NodeId,
        id: uuid::Uuid,
    ) -> Result<bool> {
        migrations::store::pg_clear_lens_pending(&self.pool, tenant, node, id).await
    }

    async fn set_database_lens_pending(
        &self,
        tenant: TenantId,
        node: NodeId,
        pending: bool,
    ) -> Result<bool> {
        migrations::store::pg_set_database_lens_pending(&self.pool, tenant, node, pending).await
    }

    async fn has_lens_pending(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        migrations::store::pg_has_lens_pending(&self.pool, tenant, node).await
    }

    async fn database_lens_pending(&self) -> Result<Vec<(TenantId, NodeId)>> {
        migrations::store::pg_database_lens_pending(&self.pool).await
    }

    async fn start_or_claim_copy_job(
        &self,
        new: &copy_jobs::NewCopyJob,
        lease: std::time::Duration,
    ) -> Result<copy_jobs::ClaimOutcome> {
        copy_jobs::pg_start_or_claim_copy_job(self, new, lease).await
    }

    async fn claim_expired_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        lease: std::time::Duration,
    ) -> Result<copy_jobs::ClaimOutcome> {
        copy_jobs::pg_claim_expired_copy_job(self, tenant, node, lease).await
    }

    async fn renew_copy_lease(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        lease: std::time::Duration,
    ) -> Result<bool> {
        copy_jobs::pg_renew_copy_lease(self, tenant, node, claim_token, lease).await
    }

    async fn add_copy_engine_name(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        cluster: &str,
        engine_name: &str,
    ) -> Result<bool> {
        copy_jobs::pg_add_copy_engine_name(self, tenant, node, claim_token, cluster, engine_name)
            .await
    }

    async fn finish_copy_job(
        &self,
        claim_token: uuid::Uuid,
        row: &DatabaseRow,
        roles: &[EngineRole],
        columns: &[classes::ColumnRow],
        finish: copy_jobs::CopyFinish<'_>,
        made: copy_jobs::CopyMade<'_>,
    ) -> Result<copy_jobs::FinishOutcome> {
        copy_jobs::pg_finish_copy_job(self, claim_token, row, roles, columns, finish, made).await
    }

    async fn stop_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: uuid::Uuid,
        stop: copy_jobs::CopyStop<'_>,
    ) -> Result<bool> {
        copy_jobs::pg_stop_copy_job(self, tenant, node, claim_token, stop).await
    }

    async fn get_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<copy_jobs::CopyJob>> {
        copy_jobs::pg_get_copy_job(self, tenant, node).await
    }

    async fn expired_copy_jobs(&self, limit: usize) -> Result<Vec<(TenantId, NodeId)>> {
        copy_jobs::pg_expired_copy_jobs(self, limit).await
    }

    async fn known_engine_names(&self) -> Result<Vec<String>> {
        copy_jobs::pg_known_engine_names(self).await
    }

    async fn database_refs(&self) -> Result<Vec<DatabaseRef>> {
        copy_jobs::pg_database_refs(self).await
    }

    async fn delete_copy_job(
        &self,
        tenant: TenantId,
        node: NodeId,
        claim_token: Option<uuid::Uuid>,
    ) -> Result<bool> {
        copy_jobs::pg_delete_copy_job(self, tenant, node, claim_token).await
    }

    async fn list_copy_jobs_tenant(&self, tenant: TenantId) -> Result<Vec<copy_jobs::CopyJob>> {
        copy_jobs::pg_list_copy_jobs_tenant(self, tenant).await
    }

    async fn is_node_trashed(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        copy_jobs::pg_is_node_trashed(self, tenant, node).await
    }

    async fn is_node_purged(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        copy_jobs::pg_is_node_purged(self, tenant, node).await
    }
}

// ---------------------------------------------------------------------------- the service

/// What [`DatabaseService`] works with.
#[derive(Clone)]
pub struct DatabaseDeps {
    pub nodes: Arc<dyn NodeStore>,
    pub authz: Arc<dyn Authz>,
    /// The newest relationship write of a tenant, read again after a wait ([`DatabaseService::fresh_rights`]).
    pub freshness: Arc<dyn crate::authz::Freshness>,
    pub tenants: Arc<dyn TenantStore>,
    /// For the live scope of an agent whose approved request runs (card A2W).
    pub agents: Arc<dyn crate::agents::AgentStore>,
    pub store: Arc<dyn DatabaseStore>,
    pub typed: Arc<dyn TypedNodeStore>,
    pub provider: Arc<provider::DatabaseProvider>,
    pub engines: Engines,
    pub settings: DatabaseSettings,
    pub columns: Arc<dyn classes::ColumnStore>,
    pub masking: Arc<dyn crate::privacy::MaskingRules>,
    pub grants: Arc<dyn access::grants::GrantStore>,
    /// The approvals of agent requests (card A-2), over the backend of `store`.
    pub approvals: Arc<dyn access::approvals::ApprovalStore>,
    pub queries: query::QueryDeps,
}

/// The database count of copies (card LIMITS-3, `providers::hooks`): each copied database
/// (also a copied branch) is a new database of its engine.
#[async_trait]
impl crate::providers::hooks::CopyAdmission for DatabaseService {
    async fn admit_copies(
        &self,
        ctx: &Context,
        plan: crate::tenants::Plan,
        sources: &[Node],
    ) -> Result<()> {
        let mut adding: Vec<(EngineKind, u32)> = Vec::new();
        for n in sources {
            let manifest = match n.head_version {
                Some(v) => self.deps.store.manifest(ctx.tenant, v).await?,
                None => None,
            };
            // A database without a head manifest (its first version is not there yet) cannot be
            // copied: the copy needs that manifest too. A state of the source, not a fault of
            // the server (card CORE-3, T-336).
            let engine = manifest
                .as_ref()
                .and_then(engine_of)
                .ok_or_else(copy_source_not_ready)?;
            match adding.iter_mut().find(|(e, _)| *e == engine) {
                Some((_, count)) => *count += 1,
                None => adding.push((engine, 1)),
            }
        }
        self.database_room(ctx.tenant, plan, &adding).await
    }
}

/// `createDatabase`, `getDatabase`, `updateDatabaseManifest` and the usage of `getLimits`.
#[derive(Clone)]
pub struct DatabaseService {
    deps: DatabaseDeps,
    /// The roles of apps, once the database bindings are on ([`Self::set_app_roles`]); shared by
    /// the clones of the service.
    app_roles: Arc<std::sync::RwLock<Option<Arc<app_roles::AppRoles>>>>,
}

/// `403 permission_denied` with the hint `guests_create_resources` (decision 0004-10).
pub fn guests_may_not_create() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "guests may not create databases in this space",
        )
        .with_hint("guests_create_resources"),
    )
}

/// `409 conflict` for a copy of a database that has no manifest yet (T-336). Names no database:
/// a folder copy can hold one that the caller did not name.
fn copy_source_not_ready() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "a database in the copy is not set up yet; nothing was copied",
        )
        .with_hint("database_not_ready")
        .with_retry_after(5),
    )
}

/// Share-link bearers call no database operation (`403 user_required`).
fn refuse_share_link(ctx: &Context) -> Result<()> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink {
        Err(Error::user_required())
    } else {
        Ok(())
    }
}

impl DatabaseService {
    pub fn new(deps: DatabaseDeps) -> Self {
        Self {
            deps,
            app_roles: Arc::default(),
        }
    }

    /// Lets a stricter class end the app roles on the branches that it makes outdated
    /// ([`Self::end_outdated_roles`]; `AppService::set_database_bindings` calls it).
    pub(crate) fn set_app_roles(&self, roles: Arc<app_roles::AppRoles>) {
        *self.app_roles.write().unwrap_or_else(|e| e.into_inner()) = Some(roles);
    }

    /// The checks from here on see every relationship write of the tenant up to now, also the ones
    /// that another server applied while this request waited (the floor of a request is the state
    /// at its start, decision 0002-4). An error of the lookup fails the request.
    pub(crate) async fn fresh_rights(&self, tenant: TenantId) -> Result<()> {
        crate::authz::load_request_floor(&*self.deps.freshness, tenant).await
    }

    pub fn deps(&self) -> &DatabaseDeps {
        &self.deps
    }

    /// `createDatabase`. See the module docs for the order of the checks.
    pub async fn create(&self, ctx: &Context, req: CreateDatabase) -> Result<Written<Database>> {
        refuse_share_link(ctx)?;
        let d = &self.deps;
        authz::require(&*d.authz, &*d.nodes, ctx, req.parent_id, Role::Edit).await?;
        self.check_guest_policy(ctx).await?;
        if let Some(source) = &req.source {
            match source.kind.as_str() {
                "empty" => {}
                // A template is a copy (decision 0004-27), taken on the path of a branch (D-3).
                "template" => {
                    return Err(Error::Api(
                        ApiError::new(
                            ErrorCode::ValidationFailed,
                            "a database from a template is not available yet",
                        )
                        .with_hint("/source/kind: use empty"),
                    ));
                }
                _ => {
                    return Err(Error::Api(
                        ApiError::new(ErrorCode::ValidationFailed, "source.kind is not valid")
                            .with_hint("/source/kind: empty or template"),
                    ));
                }
            }
        }
        let manifest = manifest::check(&req.manifest, None, ctx.actor.is_agent())?;
        let spec = manifest::EngineSpec::of(&manifest)?;
        if d.engines.get(spec.engine).is_none() {
            return Err(engine_not_available(spec.engine));
        }
        let limits_hold = self.check_plan(ctx.tenant, spec.engine).await?;
        let written = d
            .nodes
            .create_typed(
                ctx,
                NewTyped {
                    parent_id: req.parent_id,
                    name: req.name,
                    node_type: NODE_TYPE.into(),
                    provider: PROVIDER_ID.into(),
                    manifest: manifest.clone(),
                    on_conflict: req.on_conflict,
                },
            )
            .await?;
        let node = written.value.id;
        let version = written
            .value
            .head_version
            .ok_or_else(|| Error::Internal("a new typed node has no version".into()))?;
        d.store.created(&written.value, version, &manifest);
        // The node counts now: another new database or a plan change may go on.
        drop(limits_hold);
        // Start provisioning. A failure here leaves the row `provisioning`; the reconciler
        // sends `createTypedNode` again with the same delivery ID.
        let req = CreateTypedNodeRequest {
            tenant_id: ctx.tenant,
            node_id: node,
            parent_id: written.value.parent_id,
            type_name: NODE_TYPE.into(),
            version_id: version,
            manifest,
            source: Source::Empty,
            by: ctx.actor.into(),
        };
        let delivery = crate::providers::reconciler::create_delivery_id(ctx.tenant, node, version);
        use crate::providers::Provider;
        match d.provider.create_typed_node(delivery, req).await {
            Ok(reply) => self.store_status(ctx.tenant, reply.into_inner()).await,
            Err(e) => tracing::warn!(
                tenant = %ctx.tenant,
                node = %node,
                error = %crate::providers::store::error_text(&e),
                "createTypedNode failed; the reconciler tries again"
            ),
        }
        let db = self.view(ctx, written.value).await?;
        Ok(Written {
            value: db,
            change: written.change,
        })
    }

    /// `getDatabase`.
    pub async fn get(&self, ctx: &Context, id: NodeId) -> Result<Database> {
        refuse_share_link(ctx)?;
        let node = self.database_node(ctx, id).await?;
        self.view(ctx, node).await
    }

    /// `updateDatabaseManifest`.
    pub async fn update_manifest(
        &self,
        ctx: &Context,
        id: NodeId,
        req: UpdateManifest,
        if_revision: Option<i64>,
    ) -> Result<Written<Database>> {
        refuse_share_link(ctx)?;
        let d = &self.deps;
        let node = self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::Manage).await?;
        if node.trashed_at.is_some() {
            return Err(in_trash());
        }
        if let Some(l) = &req.label
            && !(1..=200).contains(&l.chars().count())
        {
            return Err(Error::Api(
                ApiError::new(ErrorCode::ValidationFailed, "label has 1 to 200 characters")
                    .with_hint("/label"),
            ));
        }
        let row = self.typed_row(ctx.tenant, id).await?;
        let current = d
            .store
            .manifest(ctx.tenant, row.desired_version)
            .await?
            .ok_or_else(|| Error::Internal(format!("database {id} has no manifest")))?;
        let manifest = manifest::check(&req.manifest, Some(&current), ctx.actor.is_agent())?;
        let written = d
            .store
            .put_manifest(
                ctx,
                id,
                &manifest,
                req.label.as_deref(),
                row.desired_version,
                if_revision,
            )
            .await?;
        let version = written.value;
        // Before the provider, which can take its time: a stricter class in this version ends the
        // app roles on the branches that it makes outdated (card MAIL-1).
        self.end_outdated_roles(ctx.tenant, id).await;
        let apply = ApplyManifestRequest {
            tenant_id: ctx.tenant,
            version_id: version,
            manifest,
            previous_version_id: row.observed_version.unwrap_or(row.desired_version),
            by: ctx.actor.into(),
        };
        let delivery = crate::providers::reconciler::apply_delivery_id(ctx.tenant, id, version);
        use crate::providers::Provider;
        match d.provider.apply_manifest(delivery, id, apply).await {
            Ok(reply) => self.store_status(ctx.tenant, reply.into_inner()).await,
            Err(e) => tracing::warn!(
                tenant = %ctx.tenant,
                node = %id,
                error = %crate::providers::store::error_text(&e),
                "applyManifest failed; the reconciler tries again"
            ),
        }
        // A class that is stricter in this version reaches the branches now, as after
        // `confirmColumnClasses`; what fails follows with the scheduled sync (card MAIL-1).
        if let Err(e) = self.raise_branches(ctx.tenant, id).await {
            tracing::warn!(
                tenant = %ctx.tenant,
                node = %id,
                error = %crate::providers::store::error_text(&e),
                "the branches of a database could not be read"
            );
        }
        let node = d.nodes.get(ctx, id).await?;
        let db = self.view(ctx, node).await?;
        Ok(Written {
            value: db,
            change: written.change,
        })
    }

    /// `restoreVersion` of a database node (card P-3, decision 0004-6): a new manifest version
    /// with the content of an older one, through the rules of [`Self::update_manifest`]
    /// (`manage`, the manifest rules, an agent may not change `data_classes`, not in the
    /// trash), then the provider applies it. It never changes data. Returns the new version.
    pub async fn restore_version(
        &self,
        ctx: &Context,
        id: NodeId,
        version: VersionId,
    ) -> Result<Written<Version>> {
        refuse_share_link(ctx)?;
        let d = &self.deps;
        self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::Manage).await?;
        self.find_version(ctx.tenant, id, version)
            .await?
            .ok_or_else(|| Error::not_found("version"))?;
        let old = d
            .store
            .manifest(ctx.tenant, version)
            .await?
            .ok_or_else(|| Error::not_found("version"))?;
        let written = self
            .update_manifest(
                ctx,
                id,
                UpdateManifest {
                    manifest: old,
                    label: None,
                },
                None,
            )
            .await?;
        let new = written.value.manifest_version_id;
        let v = self
            .find_version(ctx.tenant, id, new)
            .await?
            .ok_or_else(|| Error::Internal(format!("database {id}: the new version is missing")))?;
        Ok(Written {
            value: v,
            change: written.change,
        })
    }

    /// A manifest version of a database node, by its ID.
    async fn find_version(
        &self,
        tenant: TenantId,
        id: NodeId,
        version: VersionId,
    ) -> Result<Option<Version>> {
        let mut page = PageRequest {
            cursor: None,
            limit: Some(200),
        };
        for _ in 0..1000 {
            let got = self
                .deps
                .store
                .list_versions(tenant, id, VersionFilter::default(), page.clone())
                .await?;
            if let Some(v) = got.items.into_iter().find(|v| v.id == version) {
                return Ok(Some(v));
            }
            match got.next_cursor {
                Some(c) => page.cursor = Some(c),
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    /// Whether a node of the tenant is a database node (its `typed_nodes` row names the
    /// type `database`). No permission check: the API uses it to send `listVersions` of a
    /// database node to [`Self::list_versions`], which checks `view`.
    pub async fn is_database(&self, tenant: TenantId, id: NodeId) -> Result<bool> {
        Ok(self
            .deps
            .typed
            .get(tenant, id)
            .await?
            .is_some_and(|r| r.type_name == NODE_TYPE))
    }

    /// Reads once from each of `databases`, over the platform's own connection: an error when one
    /// gives no answer in `within`. An automatic rollback asks this first (card W-3e): an app whose
    /// database is away fails for that reason, and another version of it does not help.
    pub(crate) async fn answer(
        &self,
        tenant: TenantId,
        databases: &[NodeId],
        within: std::time::Duration,
    ) -> Result<()> {
        let no_answer = || {
            Error::Api(
                crate::error::ApiError::new(
                    ErrorCode::Unavailable,
                    "a database of the app does not answer",
                )
                .with_hint("it is tried again later"),
            )
        };
        let read = async {
            for id in databases {
                let Some(row) = self.deps.store.get(tenant, *id).await? else {
                    return Err(no_answer());
                };
                let Some(engine) = self.deps.engines.get(row.engine) else {
                    return Err(no_answer());
                };
                if let Err(e) = engine.answers(&row.database_ref(), within).await {
                    tracing::warn!(
                        target: "ruum::databases",
                        tenant = %tenant,
                        database = %id,
                        error = %e,
                        "a bound database does not answer before an automatic rollback"
                    );
                    return Err(no_answer());
                }
            }
            Ok(())
        };
        tokio::time::timeout(within, read)
            .await
            .unwrap_or_else(|_| Err(no_answer()))
    }

    /// `listVersions` of a database node: its manifest versions, newest first, with the label
    /// and the actor of each (read only). Needs `view`, as `getDatabase` does (a node in the
    /// trash needs `manage`).
    pub async fn list_versions(
        &self,
        ctx: &Context,
        id: NodeId,
        filter: VersionFilter,
        page: PageRequest,
    ) -> Result<Page<Version>> {
        refuse_share_link(ctx)?;
        self.database_node(ctx, id).await?;
        self.deps
            .store
            .list_versions(ctx.tenant, id, filter, page)
            .await
    }

    /// The databases of the tenant (`Usage.databases`, C-21).
    pub async fn usage(&self, tenant: TenantId) -> Result<DatabaseUsage> {
        self.deps.store.usage(tenant).await
    }

    /// Takes over the database jobs that no server holds, each in a task (card DBCOPY).
    pub async fn take_over_copy_jobs(&self) -> Result<Vec<tokio::task::JoinHandle<()>>> {
        self.deps.provider.take_over_copy_jobs().await
    }

    /// Looks for engine databases that nobody knows (card DBCOPY, T-192 part 2).
    pub async fn sweep_orphan_databases(
        &self,
        sweep: &mut provider::OrphanSweep,
    ) -> Result<provider::OrphanRound> {
        self.deps
            .provider
            .sweep_orphan_databases(sweep, &*self.deps.tenants)
            .await
    }

    /// A node that the caller sees and that is a database; else `404`.
    async fn database_node(&self, ctx: &Context, id: NodeId) -> Result<Node> {
        let node = self.deps.nodes.get(ctx, id).await?;
        if node.kind != NodeKind::Typed || node.node_type.as_deref() != Some(NODE_TYPE) {
            return Err(Error::not_found("database"));
        }
        Ok(node)
    }

    async fn typed_row(&self, tenant: TenantId, id: NodeId) -> Result<TypedNodeRow> {
        let mut typed = self
            .deps
            .typed
            .get(tenant, id)
            .await?
            .ok_or_else(|| Error::not_found("database"))?;
        if self.deps.store.restoring(tenant, id).await? {
            typed.state = if typed.observed_version.is_some() {
                ProviderState::Updating
            } else {
                ProviderState::Provisioning
            };
            typed.reason = Some("restoring".into());
        }
        Ok(typed)
    }

    async fn store_status(&self, tenant: TenantId, status: ProviderStatus) {
        match self.deps.typed.report(tenant, &status).await {
            Ok(ReportOutcome::Stored | ReportOutcome::Ignored) => {}
            Err(e) => tracing::warn!(
                %tenant,
                node = %status.node_id,
                error = %crate::providers::store::error_text(&e),
                "could not store a status of the database provider"
            ),
        }
    }

    /// Guests and agents of guests need `guests_create_resources` (decision 0004-10).
    async fn check_guest_policy(&self, ctx: &Context) -> Result<()> {
        let d = &self.deps;
        let role = match ctx.actor.effective_user() {
            Some(user) => d.tenants.role_of(ctx.tenant, user).await?,
            None => None,
        };
        if matches!(
            role,
            Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
        ) {
            return Ok(());
        }
        let tenant = d.tenants.find(ctx.tenant).await?;
        if tenant.policy.guests_create_resources {
            Ok(())
        } else {
            Err(guests_may_not_create())
        }
    }

    /// `plan_limit_reached` when the engine's count of the plan is reached (C-21). Takes the
    /// limit lock of the tenant first; the caller holds the returned lock until the new node
    /// counts, so another new database or a plan change waits (card PLAN-2, T-314).
    async fn check_plan(
        &self,
        tenant: TenantId,
        engine: EngineKind,
    ) -> Result<crate::tenants::LimitHold> {
        let d = &self.deps;
        let hold = d.tenants.hold_limits(tenant).await?;
        self.database_room(tenant, hold.plan, &[(engine, 1)])
            .await?;
        Ok(hold)
    }

    /// `403 plan_limit_reached` when `adding` more databases of an engine (a create adds one,
    /// a copy each database it copies, card LIMITS-3) go over the engine's count of `plan`.
    /// The caller holds the limit lock of the tenant, and `plan` was read under it.
    async fn database_room(
        &self,
        tenant: TenantId,
        plan: crate::tenants::Plan,
        adding: &[(EngineKind, u32)],
    ) -> Result<()> {
        let d = &self.deps;
        let members = d.tenants.member_count(tenant).await?;
        let limits = database_limits(plan, members);
        let usage = d.store.usage(tenant).await?;
        for &(engine, n) in adding {
            let (limit, used) = match engine {
                EngineKind::Postgres => (limits.postgres.count, usage.postgres.count),
                EngineKind::Sqlite => (limits.sqlite.count, usage.sqlite.count),
            };
            let Some(max) = limit else { continue };
            if n > 0 && used.saturating_add(n) > max {
                let name = manifest::engine_name(engine);
                let message = if n == 1 {
                    format!("the plan allows {max} {name} database(s); the space has {used}")
                } else {
                    format!(
                        "the plan allows {max} {name} database(s); the space has {used} and the copy makes {n}"
                    )
                };
                return Err(Error::Api(
                    ApiError::new(ErrorCode::PlanLimitReached, message)
                        .with_hint("delete a database or move to a larger plan"),
                ));
            }
        }
        Ok(())
    }

    /// The `Database` answer of a database node the caller sees.
    async fn view(&self, ctx: &Context, node: Node) -> Result<Database> {
        let d = &self.deps;
        let row = self.typed_row(ctx.tenant, node.id).await?;
        let manifest = d
            .store
            .manifest(ctx.tenant, row.desired_version)
            .await?
            .ok_or_else(|| Error::Internal(format!("database {} has no manifest", node.id)))?;
        let spec = manifest::EngineSpec::of(&manifest)?;
        let db = d.store.get(ctx.tenant, node.id).await?;
        let size_bytes = match &db {
            Some(r) => match d.engines.get(r.engine) {
                Some(engine) => match engine.size_bytes(&r.database_ref()).await {
                    Ok(n) => i64::try_from(n).unwrap_or(i64::MAX),
                    Err(_) => r.size_bytes,
                },
                None => r.size_bytes,
            },
            None => 0,
        };
        let t = d.tenants.find(ctx.tenant).await?;
        let members = d.tenants.member_count(ctx.tenant).await?;
        let plan = database_limits(t.plan, members);
        let max_size = match spec.engine {
            EngineKind::Postgres => plan.postgres.size_bytes,
            EngineKind::Sqlite => plan.sqlite.size_bytes,
        };
        let s = d.settings;
        let mut permissions = DatabasePermissions::of(node.my_role, ctx.actor.is_agent());
        if ctx.actor.is_agent() {
            // The grants of card A-1 count for an agent (review-A-1 N-2, card Q-2): live rows
            // whose tuples hold; on a draft branch writes need no grant.
            permissions
                .with_grants(self, ctx, node.id, node.my_role, db.as_ref())
                .await?;
        }
        let my_permissions = Some(permissions);
        Ok(Database {
            manifest_version_id: row.desired_version,
            status: DatabaseStatus::of(&row, node.trashed_at.is_some()),
            size_bytes,
            limits: DatabaseLimits {
                max_size_bytes: max_size.unwrap_or(i64::MAX),
                statement_timeout_ms: s.statement_timeout_ms,
                max_rows: s.max_rows,
                max_result_bytes: s.max_result_bytes,
                max_branch_source_bytes: s.max_branch_source_bytes,
            },
            branch_of: db.as_ref().and_then(|r| r.branch_of),
            branch_data: db.as_ref().and_then(|r| r.branch_data),
            pitr_window: None,
            unconfirmed_columns: self.unconfirmed_columns(ctx.tenant, node.id).await?,
            my_permissions,
            manifest,
            node,
        })
    }
}

/// The parts of the database area for [`install`].
pub struct DatabaseParts {
    pub engines: Engines,
    pub keys: Arc<crate::privacy::keys::TenantKeys>,
    pub store: Arc<dyn DatabaseStore>,
    pub typed: Arc<dyn TypedNodeStore>,
    pub columns: Arc<dyn classes::ColumnStore>,
    pub masking: Arc<dyn crate::privacy::MaskingRules>,
    pub grants: Arc<dyn access::grants::GrantStore>,
    pub queries: Arc<dyn query::QueryLogStore>,
}

/// A key-encryption key that lives in memory only: for tests and for a server without
/// `DATABASE_URL`, whose tenant keys live in memory too. Never for a durable key store: a tenant
/// key that it wraps cannot be unwrapped by another process or after a restart (staging
/// 2026-12-02; `ruum-server` `wiring::choose_kek` refuses that).
pub fn throwaway_kek() -> Arc<dyn crate::privacy::keys::KeyWrapper> {
    Arc::new(crate::privacy::keys::LocalKekWrapper::from_bytes(
        &rand::random(),
    ))
}

/// The provider registry (with `ruum.database`) and the service over these stores. Hands the
/// typed-node hooks of the registry to `nodes` (card P-3; only the first call counts).
pub fn build(
    nodes: Arc<dyn NodeStore>,
    (authz, freshness): (Arc<dyn Authz>, Arc<dyn crate::authz::Freshness>),
    tenants: Arc<dyn TenantStore>,
    agents: Arc<dyn crate::agents::AgentStore>,
    parts: &DatabaseParts,
) -> Result<(
    Arc<crate::providers::ProviderRegistry>,
    Arc<DatabaseService>,
)> {
    let platform: Arc<dyn crate::providers::PlatformApi> =
        Arc::new(crate::providers::store::StoreReports::new(
            parts.typed.clone(),
            Arc::new(provider::NoPlatformCalls),
        ));
    // The lens of a Postgres database follows its classes (card Q-2), next to the rules of the
    // caller (a recording one in tests).
    let postgres_rules = Arc::new(crate::privacy::postgres::PostgresMaskingRules::new());
    let masking: Arc<dyn crate::privacy::MaskingRules> =
        Arc::new(crate::privacy::AllMaskingRules::new(vec![
            parts.masking.clone(),
            postgres_rules.clone(),
        ]));
    let provider = Arc::new(provider::DatabaseProvider::new(provider::ProviderDeps {
        engines: parts.engines.clone(),
        keys: parts.keys.clone(),
        store: parts.store.clone(),
        typed: parts.typed.clone(),
        platform,
        masking: masking.clone(),
        columns: parts.columns.clone(),
        max_branch_source_bytes: DatabaseSettings::default().max_branch_source_bytes,
    }));
    let mut registry = crate::providers::ProviderRegistry::new();
    registry.register(provider.clone())?;
    let registry = Arc::new(registry);
    // The node store writes the lifecycle hooks of typed nodes to these providers (card P-3).
    nodes.set_typed_hooks(Arc::new(crate::providers::hooks::RegistryHooks::new(
        registry.clone(),
        tenants.clone(),
    )));
    let service = DatabaseService::new(DatabaseDeps {
        nodes,
        authz,
        freshness,
        tenants,
        agents,
        store: parts.store.clone(),
        typed: parts.typed.clone(),
        provider,
        engines: parts.engines.clone(),
        settings: DatabaseSettings::default(),
        columns: parts.columns.clone(),
        masking,
        grants: parts.grants.clone(),
        approvals: parts.store.approvals(parts.grants.clone()),
        queries: query::QueryDeps::new(parts.queries.clone(), parts.keys.clone()),
    });
    let service = Arc::new(service);
    postgres_rules.bind(&service);
    // A copy of a database counts against the plan's database count (card LIMITS-3, T-319).
    let admission: std::sync::Weak<DatabaseService> = Arc::downgrade(&service);
    registry.set_copy_admission(NODE_TYPE, admission);
    Ok((registry, service))
}

/// Builds the database provider, the provider registry and the service over the current
/// stores of `services` (nodes, authz, tenants, agents), and puts them into `services` with
/// `parts`. Call it after these stores are chosen.
pub fn install(services: &mut crate::Services, parts: DatabaseParts) -> Result<()> {
    let (registry, service) = build(
        services.nodes.clone(),
        (services.authz.clone(), services.freshness.clone()),
        services.tenants.clone(),
        services.agents.clone(),
        &parts,
    )?;
    services.database_engines = parts.engines;
    services.tenant_keys = parts.keys;
    services.typed_nodes = parts.typed;
    services.providers = registry;
    services.databases = service;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! The service and the provider on the in-memory services (memory engine), and the key
    //! path on the Postgres engine (`RUUM_DBHOST_URL`; skipped without it, except in CI).

    use super::*;
    use crate::actor::{Actor, PrincipalRef};
    use crate::agents::{AgentScope, Budget, NewAgent};
    use crate::identity::VerifiedLogin;
    use crate::providers::{HookDelivery, HookKind, Provider};
    use crate::sharing::Grantee;
    use crate::tenants::{Tenant, TenantPolicyChange};
    use crate::{Services, UserId};
    use serde_json::json;
    use std::time::Duration;

    pub(crate) struct World {
        pub s: Services,
        pub handles: crate::services::MemoryHandles,
        pub team: Tenant,
        pub alice: UserId,
        pub bob: UserId,
        pub folder: NodeId,
    }

    pub(crate) fn ctx(tenant: TenantId, user: UserId) -> Context {
        Context {
            tenant,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        }
    }

    fn login(name: &str) -> VerifiedLogin {
        let run = uuid::Uuid::now_v7().simple().to_string();
        VerifiedLogin {
            issuer: "https://test.ruum.localhost".into(),
            subject: format!("{name}-{run}"),
            email: Some(format!("{name}-{run}@example.test")),
            email_verified: true,
            name: Some(name.into()),
            id_token: None,
        }
    }

    /// Alice's team with a folder `Data`; Bob is a guest with `edit` on it.
    pub(crate) async fn world() -> World {
        let (s, handles) = Services::in_memory_with_handles();
        let alice = s.identity.upsert_from_login(&login("alice")).await.unwrap();
        let bob = s.identity.upsert_from_login(&login("bob")).await.unwrap();
        let team = s
            .tenants
            .create_team(&Actor::user(alice.id), "Garden".into())
            .await
            .unwrap();
        let a = ctx(team.id, alice.id);
        let (_, token) = s
            .tenants
            .invite(&a, bob.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(bob.id), &token)
            .await
            .unwrap();
        let folder = s
            .nodes
            .create(
                &a,
                crate::nodes::NewNode {
                    parent_id: team.root_node_id,
                    name: "Data".into(),
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
        s.sharing
            .add_grant(&a, folder, Grantee::User { id: bob.id }, Role::Edit)
            .await
            .unwrap();
        World {
            s,
            handles,
            team,
            alice: alice.id,
            bob: bob.id,
            folder,
        }
    }

    fn sqlite() -> Value {
        json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" })
    }

    fn pg() -> Value {
        json!({ "engine": "postgres", "version": "17", "plan": "shared-small" })
    }

    fn create(parent: NodeId, name: &str, manifest: Value) -> CreateDatabase {
        CreateDatabase {
            parent_id: parent,
            name: name.into(),
            manifest,
            source: None,
            on_conflict: OnConflict::Fail,
        }
    }

    fn code<T>(r: Result<T>) -> (u16, String) {
        match r {
            Ok(_) => (200, String::new()),
            Err(e) => (e.http_status(), e.to_api().hint.unwrap_or_default()),
        }
    }

    /// Polls `getDatabase` until the state is not `provisioning` (at most 5 s).
    pub(crate) async fn settled(s: &Services, c: &Context, id: NodeId) -> Database {
        for _ in 0..200 {
            let db = s.databases.get(c, id).await.unwrap();
            if db.status.state != ProviderState::Provisioning {
                return db;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("database {id} is still provisioning after 5 s");
    }

    async fn agent_ctx(w: &World, user: UserId, max_role: Role) -> Context {
        let agent =
            w.s.agents
                .register(
                    &ctx(w.team.id, user),
                    NewAgent {
                        name: format!("agent {}", uuid::Uuid::now_v7().simple()),
                        description: None,
                        scope: AgentScope {
                            subtree: None,
                            max_role,
                            expires_at: None,
                            budget: Budget::default(),
                        },
                    },
                )
                .await
                .unwrap();
        Context {
            tenant: w.team.id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(user),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    #[tokio::test]
    async fn create_provisions_and_becomes_ready() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let written =
            w.s.databases
                .create(&a, create(w.folder, "Plants", pg()))
                .await
                .unwrap();
        let db = written.value;
        assert_eq!(db.node.kind, NodeKind::Typed);
        assert_eq!(db.node.node_type.as_deref(), Some(NODE_TYPE));
        assert_eq!(db.manifest["extensions"], json!([]));
        assert_eq!(db.manifest["backups"], json!({ "pitr_days": 7 }));
        assert!(matches!(
            db.status.state,
            ProviderState::Provisioning | ProviderState::Ready
        ));
        assert!(written.change.seq.is_some());
        let id = db.node.id;
        let db = settled(&w.s, &a, id).await;
        assert_eq!(db.status.state, ProviderState::Ready);
        assert_eq!(db.status.observed_version_id, Some(db.manifest_version_id));
        assert!(db.status.message.is_none());
        let p = db.my_permissions.unwrap();
        assert!(p.change_schema && p.query_write && p.read_secret);
        // Team plan: 25 per member, 10 GB each.
        assert_eq!(db.limits.max_size_bytes, 10 * 1024 * 1024 * 1024);
        // The provider wrote the databases row and one role per kind.
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.engine, EngineKind::Postgres);
        assert_eq!(row.key_node_id, None);
        assert!(row.engine_name.starts_with("d_"), "{}", row.engine_name);
        assert_eq!(
            w.handles.databases.roles(w.team.id, id).len(),
            ruum_dbengine::RoleKind::ALL.len()
        );
        assert!(
            !format!("{:?}", w.handles.databases.roles(w.team.id, id)).contains(&id.to_string()),
            "role names are neutral"
        );
        // The journal: node.created and version.created.
        let events: Vec<String> = w
            .handles
            .journal
            .entries(w.team.id)
            .into_iter()
            .filter(|e| e.node_id == Some(id))
            .map(|e| e.event.as_str().to_string())
            .collect();
        assert_eq!(events, ["node.created", "version.created"]);
        // The usage counts it per engine.
        let u = w.s.databases.usage(w.team.id).await.unwrap();
        assert_eq!((u.postgres.count, u.sqlite.count, u.branches), (1, 0, 0));
        // Another tenant does not find it.
        let other =
            w.s.identity
                .upsert_from_login(&login("carol"))
                .await
                .unwrap();
        let carol = ctx(other.home_tenant_id, other.id);
        assert_eq!(code(w.s.databases.get(&carol, id).await).0, 404);
        // A node that is not a database is 404.
        assert_eq!(code(w.s.databases.get(&a, w.folder).await).0, 404);
    }

    #[tokio::test]
    async fn the_manifest_changes_with_the_rules() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let id =
            w.s.databases
                .create(&a, create(w.folder, "Plants", sqlite()))
                .await
                .unwrap()
                .value
                .node
                .id;
        let db = settled(&w.s, &a, id).await;
        let mut m = db.manifest.clone();
        m["data_classes"] = json!({ "main.plants.name": "normal" });
        // A stale If-Match: 412.
        let stale = Some(db.node.revision + 5);
        let req = |m: &Value| UpdateManifest {
            manifest: m.clone(),
            label: Some("classes".into()),
        };
        assert_eq!(
            code(w.s.databases.update_manifest(&a, id, req(&m), stale).await).0,
            412
        );
        let written =
            w.s.databases
                .update_manifest(&a, id, req(&m), Some(db.node.revision))
                .await
                .unwrap();
        let after = written.value;
        assert_ne!(after.manifest_version_id, db.manifest_version_id);
        assert_eq!(after.node.revision, db.node.revision + 1);
        // `listVersions` of the database: the manifest versions with the label, newest first
        // (review-D-1 B-1). Bob (edit on the folder) sees them too.
        let versions =
            w.s.databases
                .list_versions(&a, id, VersionFilter::default(), PageRequest::default())
                .await
                .unwrap();
        let listed: Vec<(VersionId, Option<&str>)> = versions
            .items
            .iter()
            .map(|v| (v.id, v.label.as_deref()))
            .collect();
        assert_eq!(
            listed,
            vec![
                (after.manifest_version_id, Some("classes")),
                (db.manifest_version_id, None)
            ]
        );
        assert!(
            versions
                .items
                .iter()
                .all(|v| v.actor.actor.id == w.alice.into())
        );
        let b = ctx(w.team.id, w.bob);
        assert_eq!(
            w.s.databases
                .list_versions(&b, id, VersionFilter::default(), PageRequest::default())
                .await
                .unwrap()
                .items
                .len(),
            2
        );
        assert!(w.s.databases.is_database(w.team.id, id).await.unwrap());
        assert!(
            !w.s.databases
                .is_database(w.team.id, w.folder)
                .await
                .unwrap()
        );
        assert_eq!(
            code(
                w.s.databases
                    .list_versions(
                        &a,
                        w.folder,
                        VersionFilter::default(),
                        PageRequest::default()
                    )
                    .await
            )
            .0,
            404
        );
        // A manifest checked against the old version, written after the new one came, is
        // refused (review-D-1 N-1): an agent without If-Match cannot revert a person's change.
        assert_eq!(
            code(
                w.handles
                    .databases
                    .put_manifest(&a, id, &db.manifest, None, db.manifest_version_id, None)
                    .await
            )
            .0,
            409
        );
        assert_eq!(
            w.s.databases.get(&a, id).await.unwrap().manifest_version_id,
            after.manifest_version_id
        );
        assert_eq!(after.manifest["data_classes"]["main.plants.name"], "normal");
        assert_eq!(after.status.state, ProviderState::Ready);
        assert_eq!(
            after.status.observed_version_id,
            Some(after.manifest_version_id)
        );
        // The engine and its version do not change; nor do the extensions.
        assert_eq!(
            code(
                w.s.databases
                    .update_manifest(&a, id, req(&pg()), None)
                    .await
            ),
            (422, "/engine: keep \"sqlite\"".into())
        );
        // An agent (max_role manage) may resend the manifest, not change the classes.
        let agent = agent_ctx(&w, w.alice, Role::Manage).await;
        assert!(
            w.s.databases
                .update_manifest(&agent, id, req(&after.manifest), None)
                .await
                .is_ok()
        );
        let mut other = after.manifest.clone();
        other["data_classes"] = json!({ "main.plants.name": "secret" });
        assert_eq!(
            code(
                w.s.databases
                    .update_manifest(&agent, id, req(&other), None)
                    .await
            ),
            (422, manifest::HINT_SUGGEST_CLASSES.into())
        );
        // An agent cannot create a database with classes either.
        let mut with = sqlite();
        with["data_classes"] = json!({ "main.t.c": "normal" });
        let edit_agent = agent_ctx(&w, w.alice, Role::Edit).await;
        assert_eq!(
            code(
                w.s.databases
                    .create(&edit_agent, create(w.folder, "Agent db", with))
                    .await
            ),
            (422, manifest::HINT_SUGGEST_CLASSES.into())
        );
        // Bob (edit) may not change the settings.
        let b = ctx(w.team.id, w.bob);
        assert_eq!(
            code(
                w.s.databases
                    .update_manifest(&b, id, req(&after.manifest), None)
                    .await
            )
            .0,
            403
        );
        // In the trash: suspended, and a manifest change is 409.
        w.s.nodes.trash(&a, id, None).await.unwrap();
        let trashed = w.s.databases.get(&a, id).await.unwrap();
        assert_eq!(trashed.status.state, ProviderState::Suspended);
        assert_eq!(trashed.status.reason.as_deref(), Some("in_trash"));
        assert_eq!(
            code(
                w.s.databases
                    .update_manifest(&a, id, req(&after.manifest), None)
                    .await
            )
            .0,
            409
        );
    }

    #[tokio::test]
    async fn guests_need_the_policy_and_agents_need_edit() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let b = ctx(w.team.id, w.bob);
        assert_eq!(
            code(
                w.s.databases
                    .create(&b, create(w.folder, "Bob's", sqlite()))
                    .await
            ),
            (403, "guests_create_resources".into())
        );
        let bob_agent = agent_ctx(&w, w.bob, Role::Edit).await;
        assert_eq!(
            code(
                w.s.databases
                    .create(&bob_agent, create(w.folder, "Bob's agent", sqlite()))
                    .await
            ),
            (403, "guests_create_resources".into())
        );
        // Nothing was made.
        assert_eq!(
            w.s.databases.usage(w.team.id).await.unwrap().sqlite.count,
            0
        );
        w.s.tenants
            .update(
                &a,
                None,
                Some(TenantPolicyChange {
                    guests_create_resources: Some(true),
                    ..TenantPolicyChange::default()
                }),
            )
            .await
            .unwrap();
        assert!(
            w.s.databases
                .create(&b, create(w.folder, "Bob's", sqlite()))
                .await
                .is_ok()
        );
        assert!(
            w.s.databases
                .create(&bob_agent, create(w.folder, "Bob's agent", sqlite()))
                .await
                .is_ok()
        );
        // An agent with max_role view gets 403.
        let viewer = agent_ctx(&w, w.alice, Role::View).await;
        assert_eq!(
            code(
                w.s.databases
                    .create(&viewer, create(w.folder, "V", sqlite()))
                    .await
            )
            .0,
            403
        );
        // A template is not available yet: 422, no node.
        let mut req = create(w.folder, "From template", sqlite());
        req.source = Some(CreateSource {
            kind: "template".into(),
            node_id: Some(NodeId::new()),
        });
        assert_eq!(code(w.s.databases.create(&a, req).await).0, 422);
        assert_eq!(
            w.s.databases.usage(w.team.id).await.unwrap().sqlite.count,
            2
        );
    }

    /// Card PLAN-2, T-314: a new database waits while the limit lock of its space is held
    /// (by a plan change or another counted write), and then checks the plan written under it.
    #[tokio::test]
    async fn a_new_database_waits_for_the_limit_lock() {
        use std::time::Duration;
        let w = world().await;
        let dora =
            w.s.identity
                .upsert_from_login(&login("dora"))
                .await
                .unwrap();
        let tenant = dora.home_tenant_id;
        let c = ctx(tenant, dora.id);
        let root = w.s.nodes.root(&c).await.unwrap().id;
        // Free allows one SQLite database; it has none yet.
        let hold = w.s.tenants.hold_limits(tenant).await.unwrap();
        let (dbs, cc) = (w.s.databases.clone(), c.clone());
        let first =
            tokio::spawn(async move { dbs.create(&cc, create(root, "one", sqlite())).await });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!first.is_finished(), "a new database waits for the lock");
        drop(hold);
        tokio::time::timeout(Duration::from_secs(10), first)
            .await
            .expect("the create goes on")
            .unwrap()
            .unwrap();
        assert_eq!(w.s.databases.usage(tenant).await.unwrap().sqlite.count, 1);
    }

    #[tokio::test]
    async fn the_plan_limits_the_count_per_engine() {
        let w = world().await;
        // A personal space is on the free plan: 1 SQLite and 1 Postgres.
        let dora =
            w.s.identity
                .upsert_from_login(&login("dora"))
                .await
                .unwrap();
        let c = ctx(dora.home_tenant_id, dora.id);
        let root = w.s.nodes.root(&c).await.unwrap().id;
        assert!(
            w.s.databases
                .create(&c, create(root, "one", sqlite()))
                .await
                .is_ok()
        );
        assert_eq!(
            code(
                w.s.databases
                    .create(&c, create(root, "two", sqlite()))
                    .await
            )
            .0,
            403
        );
        let e =
            w.s.databases
                .create(&c, create(root, "two", sqlite()))
                .await
                .unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::PlanLimitReached);
        assert!(
            w.s.databases
                .create(&c, create(root, "pg", pg()))
                .await
                .is_ok()
        );
        let u = w.s.databases.usage(dora.home_tenant_id).await.unwrap();
        assert_eq!((u.postgres.count, u.sqlite.count), (1, 1));
    }

    #[tokio::test]
    async fn an_engine_that_the_server_lacks_makes_no_node() {
        let mut w = world().await;
        let parts = DatabaseParts {
            engines: Engines::none(),
            keys: w.s.tenant_keys.clone(),
            store: w.handles.databases.clone(),
            typed: w.handles.typed.clone(),
            columns: w.s.databases.deps().columns.clone(),
            masking: w.s.databases.deps().masking.clone(),
            grants: w.s.databases.deps().grants.clone(),
            queries: Arc::new(query::MemoryQueryLog::new()),
        };
        install(&mut w.s, parts).unwrap();
        let a = ctx(w.team.id, w.alice);
        for (m, hint) in [
            (sqlite(), "/engine: use engine postgres"),
            (pg(), "/engine: this server"),
        ] {
            let (status, h) = code(w.s.databases.create(&a, create(w.folder, "X", m)).await);
            assert_eq!(status, 422);
            assert!(h.starts_with(hint), "{h}");
        }
        let children =
            w.s.nodes
                .list_children(&a, w.folder, Default::default(), Default::default())
                .await
                .unwrap();
        assert!(children.items.is_empty(), "no node was made");
    }

    #[tokio::test]
    async fn purged_drops_the_database_and_the_key() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        let id =
            w.s.databases
                .create(&a, create(w.folder, "Short lived", sqlite()))
                .await
                .unwrap()
                .value
                .node
                .id;
        settled(&w.s, &a, id).await;
        let provider = w.s.databases.deps().provider.clone();
        assert!(provider.holds_key(w.team.id, id));
        let row = w
            .handles
            .databases
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        assert!(engine.size_bytes(&row.database_ref()).await.is_ok());
        let hook = |kind| HookDelivery {
            hook: kind,
            tenant_id: w.team.id,
            node_id: Some(id),
            seq: Some(1),
            target_node_id: None,
            data: None,
            by: Actor::user(w.alice).into(),
            at: crate::now(),
        };
        provider
            .deliver_hook(crate::providers::DeliveryId::new(), hook(HookKind::Purged))
            .await
            .unwrap();
        assert!(!provider.holds_key(w.team.id, id));
        assert!(
            w.handles
                .databases
                .get(w.team.id, id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            engine.size_bytes(&row.database_ref()).await,
            Err(ruum_dbengine::EngineError::NotFound)
        ));
        // Again: idempotent.
        assert!(
            provider
                .deliver_hook(crate::providers::DeliveryId::new(), hook(HookKind::Purged))
                .await
                .is_ok()
        );
        // A copy of the purged database makes nothing (card P-3 builds copies: the hook starts
        // the work, and the copy fails without a source).
        let mut copied = hook(HookKind::Copied);
        let target = NodeId::new();
        copied.target_node_id = Some(target);
        assert!(
            !provider
                .deliver_hook(crate::providers::DeliveryId::new(), copied)
                .await
                .unwrap()
                .is_done()
        );
        for _ in 0..100 {
            if provider
                .get_typed_node_status(w.team.id, target)
                .await
                .is_ok_and(|s| s.state != ProviderState::Provisioning)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            provider
                .get_typed_node_status(w.team.id, target)
                .await
                .unwrap()
                .state,
            ProviderState::Failed
        );
        assert!(
            w.handles
                .databases
                .get(w.team.id, target)
                .await
                .unwrap()
                .is_none()
        );
        // A copy goes through the `copied` hook only, never `createTypedNode`.
        for source in [Source::Copy {
            node_id: id,
            data: Some(DataCopy::Full),
        }] {
            let r = provider
                .create_typed_node(
                    crate::providers::DeliveryId::new(),
                    CreateTypedNodeRequest {
                        tenant_id: w.team.id,
                        node_id: NodeId::new(),
                        parent_id: None,
                        type_name: NODE_TYPE.into(),
                        version_id: VersionId::new(),
                        manifest: sqlite(),
                        source,
                        by: Actor::user(w.alice).into(),
                    },
                )
                .await;
            assert_eq!(code(r).0, 422);
        }
        // A branch of the purged database starts (the platform checked the caller) and fails
        // without a source: no database (card D-3b).
        let branch = NodeId::new();
        let r = provider
            .create_typed_node(
                crate::providers::DeliveryId::new(),
                CreateTypedNodeRequest {
                    tenant_id: w.team.id,
                    node_id: branch,
                    parent_id: Some(id),
                    type_name: NODE_TYPE.into(),
                    version_id: VersionId::new(),
                    manifest: sqlite(),
                    source: Source::Branch {
                        node_id: id,
                        data: DataCopy::Full,
                    },
                    by: Actor::user(w.alice).into(),
                },
            )
            .await
            .unwrap();
        assert!(!r.is_done());
        for _ in 0..100 {
            if provider
                .get_typed_node_status(w.team.id, branch)
                .await
                .is_ok_and(|s| s.state != ProviderState::Provisioning)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            provider
                .get_typed_node_status(w.team.id, branch)
                .await
                .unwrap()
                .state,
            ProviderState::Failed
        );
        assert!(
            w.handles
                .databases
                .get(w.team.id, branch)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_reconciler_sends_a_lost_create_again() {
        let w = world().await;
        let a = ctx(w.team.id, w.alice);
        // A node whose create never reached the provider: made through the node store only.
        let manifest = manifest::check(&sqlite(), None, false).unwrap();
        let node =
            w.s.nodes
                .create_typed(
                    &a,
                    NewTyped {
                        parent_id: w.folder,
                        name: "Lost".into(),
                        node_type: NODE_TYPE.into(),
                        provider: PROVIDER_ID.into(),
                        manifest: manifest.clone(),
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value;
        w.handles
            .databases
            .created(&node, node.head_version.unwrap(), &manifest);
        let rec = crate::providers::reconciler::Reconciler::new(
            w.s.typed_nodes.clone(),
            w.s.providers.clone(),
        )
        .settled(Duration::ZERO);
        let round = rec.run_once().await.unwrap();
        assert_eq!(round.created, 1, "{round:?}");
        let db = settled(&w.s, &a, node.id).await;
        assert_eq!(db.status.state, ProviderState::Ready);
        assert!(
            w.handles
                .databases
                .get(w.team.id, node.id)
                .await
                .unwrap()
                .is_some()
        );
        // Nothing more to do.
        let round = rec.run_once().await.unwrap();
        assert_eq!((round.created, round.applied), (0, 0), "{round:?}");
    }

    // ------------------------------------------------------------ the Postgres store

    /// A tenant with a user, a root folder and a database node (`nodes`, `versions`,
    /// `typed_nodes`), written as the system. Returns (tenant, node, version).
    pub(crate) async fn seed_pg_database(
        pool: &sqlx::PgPool,
        engine: &str,
    ) -> (TenantId, NodeId, VersionId) {
        let (t, u, root, node, v) = (
            TenantId::new(),
            UserId::new(),
            NodeId::new(),
            NodeId::new(),
            VersionId::new(),
        );
        let manifest = json!({ "engine": engine, "version": if engine == "sqlite" { "3" } else { "17" }, "plan": "shared-small" });
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(&manifest);
        let mut tx = pool.begin().await.unwrap();
        for sql in [
            "set local ruum.system = 'on'",
            "set constraints all deferred",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.unwrap();
        }
        sqlx::query(
            "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
             values ($1, 't', 'team', 'team', $2, 'user', $3)",
        )
        .bind(t)
        .bind(root)
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, $3, true, 'x')",
        )
        .bind(u.0)
        .bind(t)
        .bind(format!("{}@example.test", u.0))
        .execute(&mut *tx)
        .await
        .unwrap();
        for (id, parent, kind, ty, head) in [
            (root, None, "folder", None, None),
            (node, Some(root), "typed", Some(NODE_TYPE), Some(v)),
        ] {
            sqlx::query(
                "insert into nodes (id, tenant_id, parent_id, name, kind, type, head_version, \
                 owner_id, created_kind, created_by, updated_kind, updated_by) \
                 values ($1, $2, $3, $4, $5::node_kind, $6, $7, $8, 'user', $8, 'user', $8)",
            )
            .bind(id)
            .bind(t)
            .bind(parent)
            .bind(id.to_string())
            .bind(kind)
            .bind(ty)
            .bind(head)
            .bind(u.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, actor_kind, actor) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, $6, \
             'user', $7)",
        )
        .bind(v)
        .bind(t)
        .bind(node)
        .bind(&bytes)
        .bind(bytes.len() as i64)
        .bind(hash.to_vec())
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        crate::providers::postgres::insert_typed_node(
            &mut tx,
            &crate::providers::store::NewTypedNode {
                tenant_id: t,
                node_id: node,
                provider: PROVIDER_ID.into(),
                type_name: NODE_TYPE.into(),
                desired_version: v,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (t, node, v)
    }

    pub(crate) fn row(t: TenantId, node: NodeId, engine: EngineKind) -> DatabaseRow {
        DatabaseRow {
            tenant_id: t,
            node_id: node,
            engine,
            engine_version: if engine == EngineKind::Sqlite {
                "3"
            } else {
                "17"
            }
            .into(),
            cluster: "memory".into(),
            engine_name: format!("d_{}", &uuid::Uuid::now_v7().simple().to_string()[16..]),
            branch_of: None,
            branch_data: None,
            key_node_id: None,
            extensions: Vec::new(),
            size_bytes: 4096,
        }
    }

    /// The Postgres store keeps every row with its tenant, with row-level security off, so only
    /// the tenant filters of its statements hold (the mutation
    /// `databases-tenant-filter-postgres` breaks one).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
        for table in [
            "databases",
            "database_roles",
            "typed_nodes",
            "versions",
            "nodes",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "alter table {table} no force row level security"
            )))
            .execute(&pool)
            .await
            .unwrap();
        }
        let store = PgDatabaseStore::new(pool.clone());
        let (a, na, va) = seed_pg_database(&pool, "postgres").await;
        let (b, nb, _) = seed_pg_database(&pool, "sqlite").await;
        let roles = vec![EngineRole {
            kind: ruum_dbengine::RoleKind::Read,
            binding: None,
            role_name: format!("r_{}", &uuid::Uuid::now_v7().simple().to_string()[16..]),
        }];
        // Before the provider writes the row, the node still counts (by its manifest).
        let u = store.usage(a).await.unwrap();
        assert_eq!((u.postgres.count, u.sqlite.count), (1, 0));
        store
            .insert(&row(a, na, EngineKind::Postgres), &roles)
            .await
            .unwrap();
        assert_eq!(
            code(store.insert(&row(a, na, EngineKind::Postgres), &[]).await).0,
            409
        );
        store
            .insert(&row(b, nb, EngineKind::Sqlite), &[])
            .await
            .unwrap();
        assert_eq!(
            store.get(a, na).await.unwrap().unwrap().engine,
            EngineKind::Postgres
        );
        // Tenant B never reads, lists, counts or deletes A's row, and the other way round.
        assert!(store.get(b, na).await.unwrap().is_none());
        assert!(store.get(a, nb).await.unwrap().is_none());
        assert_eq!(store.list_tenant(b).await.unwrap().len(), 1);
        assert_eq!(store.list_tenant(b).await.unwrap()[0].node_id, nb);
        let ua = store.usage(a).await.unwrap();
        assert_eq!(
            (ua.postgres.count, ua.postgres.size_bytes, ua.sqlite.count),
            (1, 4096, 0)
        );
        let ub = store.usage(b).await.unwrap();
        assert_eq!((ub.postgres.count, ub.sqlite.count), (0, 1));
        assert!(store.manifest(b, va).await.unwrap().is_none());
        assert_eq!(
            store.manifest(a, va).await.unwrap().unwrap()["engine"],
            "postgres"
        );
        assert!(store.delete(b, na).await.unwrap().is_none());
        assert!(store.get(a, na).await.unwrap().is_some());
        assert_eq!(store.delete(a, na).await.unwrap().unwrap().node_id, na);
        assert!(store.get(a, na).await.unwrap().is_none());
        let roles_left: i64 =
            sqlx::query_scalar("select count(*) from database_roles where node_id = $1")
                .bind(na)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(roles_left, 0);
        assert!(store.get(b, nb).await.unwrap().is_some());
    }

    /// `put_manifest` on Postgres: a new head version, the desired version of the row, the
    /// journal entry; `If-Match`, the trash and other tenants are refused.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_put_manifest_writes_one_unit(pool: sqlx::PgPool) {
        let store = PgDatabaseStore::new(pool.clone());
        let typed = crate::providers::postgres::PgTypedNodeStore::new(pool.clone());
        let (a, node, v1) = seed_pg_database(&pool, "sqlite").await;
        let (b, _, _) = seed_pg_database(&pool, "sqlite").await;
        let user: uuid::Uuid = {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
                .await
                .unwrap();
            sqlx::query_scalar("select owner_id from nodes where tenant_id = $1 and id = $2")
                .bind(a)
                .bind(node)
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        let c = ctx(a, UserId(user));
        let m = manifest::check(&sqlite(), None, false).unwrap();
        assert_eq!(
            code(store.put_manifest(&c, node, &m, None, v1, Some(9)).await).0,
            412
        );
        assert_eq!(
            code(
                store
                    .put_manifest(&ctx(b, UserId(user)), node, &m, None, v1, None)
                    .await
            )
            .0,
            404
        );
        let w = store
            .put_manifest(&c, node, &m, Some("same"), v1, Some(1))
            .await
            .unwrap();
        let v2 = w.value;
        assert!(w.change.seq.is_some());
        // A manifest checked against v1 after v2 came is refused, and writes nothing
        // (review-D-1 N-1).
        assert_eq!(
            code(store.put_manifest(&c, node, &m, None, v1, None).await).0,
            409
        );
        // `listVersions` of the node: both manifest versions, newest first, with the label;
        // other tenants see none.
        let page = store
            .list_versions(a, node, VersionFilter::default(), PageRequest::default())
            .await
            .unwrap();
        let listed: Vec<(VersionId, Option<&str>)> = page
            .items
            .iter()
            .map(|v| (v.id, v.label.as_deref()))
            .collect();
        assert_eq!(listed, vec![(v2, Some("same")), (v1, None)]);
        assert_eq!(page.items[0].actor.actor.id.0, user);
        let labeled = store
            .list_versions(
                a,
                node,
                VersionFilter {
                    actor_kind: None,
                    labeled: Some(true),
                },
                PageRequest {
                    cursor: None,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        assert_eq!(labeled.items.len(), 1);
        assert_eq!(labeled.items[0].id, v2);
        let first = store
            .list_versions(
                a,
                node,
                VersionFilter::default(),
                PageRequest {
                    cursor: None,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        assert_eq!(first.items[0].id, v2);
        let second = store
            .list_versions(
                a,
                node,
                VersionFilter::default(),
                PageRequest {
                    cursor: first.next_cursor.clone(),
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        assert_eq!(second.items[0].id, v1);
        assert!(second.next_cursor.is_none());
        assert!(
            store
                .list_versions(b, node, VersionFilter::default(), PageRequest::default())
                .await
                .unwrap()
                .items
                .is_empty()
        );
        let row = typed.get(a, node).await.unwrap().unwrap();
        assert_eq!(row.desired_version, v2);
        assert_eq!(store.manifest(a, v2).await.unwrap().unwrap(), m);
        let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
            .await
            .unwrap();
        let (head, revision, label): (VersionId, i64, Option<String>) = sqlx::query_as(
            "select n.head_version, n.revision, v.label from nodes n \
             join versions v on v.tenant_id = n.tenant_id and v.id = n.head_version \
             where n.tenant_id = $1 and n.id = $2",
        )
        .bind(a)
        .bind(node)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let data: Value = sqlx::query_scalar(
            "select data from journal where tenant_id = $1 and node_id = $2 \
             and type = 'version.created' order by seq desc limit 1",
        )
        .bind(a)
        .bind(node)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
        )
        .bind(a)
        .bind(node)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!((head, revision, label.as_deref()), (v2, 2, Some("same")));
        assert_eq!(data["previous_version_id"], json!(v1));
        assert_eq!(data["version_id"], json!(v2));
        assert_eq!(
            code(store.put_manifest(&c, node, &m, None, v2, None).await).0,
            409
        );
    }

    // ------------------------------------------------- a branch on the Postgres store (D-3a)

    /// A branch node of `source` in the source's tenant: a typed child of the source whose
    /// manifest names the source as `template`, with its `typed_nodes` row and no `databases`
    /// row (as `createDatabaseBranch` leaves it while the copy runs).
    async fn seed_pg_branch_node(
        pool: &sqlx::PgPool,
        t: TenantId,
        source: NodeId,
        source_version: VersionId,
    ) -> (NodeId, VersionId, UserId) {
        let (node, v) = (NodeId::new(), VersionId::new());
        let manifest = json!({
            "engine": "postgres", "version": "17", "plan": "shared-small",
            "template": { "node_id": source, "version_id": source_version },
        });
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(&manifest);
        let mut tx = pool.begin().await.unwrap();
        for sql in [
            "set local ruum.system = 'on'",
            "set constraints all deferred",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.unwrap();
        }
        let owner: uuid::Uuid =
            sqlx::query_scalar("select owner_id from nodes where tenant_id = $1 and id = $2")
                .bind(t)
                .bind(source)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, type, head_version, \
             owner_id, created_kind, created_by, updated_kind, updated_by) \
             values ($1, $2, $3, $4, 'typed', $5, $6, $7, 'user', $7, 'user', $7)",
        )
        .bind(node)
        .bind(t)
        .bind(source)
        .bind(node.to_string())
        .bind(NODE_TYPE)
        .bind(v)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, actor_kind, actor) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, $6, \
             'user', $7)",
        )
        .bind(v)
        .bind(t)
        .bind(node)
        .bind(&bytes)
        .bind(bytes.len() as i64)
        .bind(hash.to_vec())
        .bind(owner)
        .execute(&mut *tx)
        .await
        .unwrap();
        crate::providers::postgres::insert_typed_node(
            &mut tx,
            &crate::providers::store::NewTypedNode {
                tenant_id: t,
                node_id: node,
                provider: PROVIDER_ID.into(),
                type_name: NODE_TYPE.into(),
                desired_version: v,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (node, v, UserId(owner))
    }

    /// The `database_migrations` rows of a node: (id, name, status, restore_point_id, actor,
    /// checksum), in name and status order.
    #[allow(clippy::type_complexity)]
    async fn pg_migrations(
        pool: &sqlx::PgPool,
        t: TenantId,
        node: NodeId,
    ) -> Vec<(
        uuid::Uuid,
        String,
        String,
        Option<uuid::Uuid>,
        uuid::Uuid,
        Vec<u8>,
    )> {
        let mut tx = crate::journal::postgres::begin_tenant(pool, t)
            .await
            .unwrap();
        let rows = sqlx::query_as(
            "select id, name, status::text, restore_point_id, actor, checksum \
             from database_migrations where tenant_id = $1 and node_id = $2 \
             order by name, status::text",
        )
        .bind(t)
        .bind(node)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        rows
    }

    async fn pg_branch_at(
        pool: &sqlx::PgPool,
        t: TenantId,
        node: NodeId,
    ) -> Option<OffsetDateTime> {
        let mut tx = crate::journal::postgres::begin_tenant(pool, t)
            .await
            .unwrap();
        let at = sqlx::query_scalar(
            "select branch_at from databases where tenant_id = $1 and node_id = $2",
        )
        .bind(t)
        .bind(node)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        at
    }

    /// Review D-3a 2 and 4: `insert_branch` on the Postgres store writes the branch's
    /// `databases` row (`branch_at` set), copies of the source's applied migration rows only
    /// (a new ID each, no restore point) and the column rows, in one transaction; a second
    /// insert is `409` and writes nothing; a branch counts as a branch also while it has no
    /// row; a purge of the branch removes its rows and leaves the source's.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_writes_a_branch_in_one_transaction(pool: sqlx::PgPool) {
        use classes::{ColumnStore, Confirmation, LiveColumn, plan};
        let store = PgDatabaseStore::new(pool.clone());
        let (t, source, sv) = seed_pg_database(&pool, "postgres").await;
        store
            .insert(&row(t, source, EngineKind::Postgres), &[])
            .await
            .unwrap();
        let (branch, bv, user) = seed_pg_branch_node(&pool, t, source, sv).await;
        // Provisioning (no `databases` row yet): a branch, not a second Postgres database.
        let u = store.usage(t).await.unwrap();
        assert_eq!((u.branches, u.postgres.count), (1, 1), "{u:?}");
        // The source's migrations: one applied (with a restore point), one failed, one dry run.
        let rp = uuid::Uuid::now_v7();
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        sqlx::query(
            "insert into database_restore_points (id, tenant_id, node_id, reason, at, \
             actor_kind, actor) values ($1, $2, $3, 'before_migration', now(), 'user', $4)",
        )
        .bind(rp)
        .bind(t)
        .bind(source)
        .bind(user.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        for (name, status, restore) in [
            ("0001_people", "applied", Some(rp)),
            ("0002_broken", "failed", None),
            ("0002_broken", "dry_run", None),
        ] {
            sqlx::query(
                "insert into database_migrations (id, tenant_id, node_id, name, checksum, up_sql, \
                 data_classes, status, error, restore_point_id, actor_kind, actor, on_behalf_of) \
                 values ($1, $2, $3, $4, $5, 'create table people (email text)', \
                 '{\"public.people.email\": \"personal\"}'::jsonb, $6::migration_status, null, $7, \
                 'user', $8, null)",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(t)
            .bind(source)
            .bind(name)
            .bind(vec![7u8; 32])
            .bind(status)
            .bind(restore)
            .bind(user.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let source_migrations = pg_migrations(&pool, t, source).await;
        assert_eq!(source_migrations.len(), 3);
        // The branch's column rows: one confirmed as of the branch's first version.
        let now = crate::now();
        let live = vec![LiveColumn {
            column: ruum_dbengine::ColumnRef {
                schema: "public".into(),
                table: "people".into(),
                column: "email".into(),
            },
            data_type: "text".into(),
            identity: Some(ruum_dbengine::ColumnIdentity {
                rel_oid: 16400,
                attnum: 1,
                type_oid: 25,
                definition: None,
            }),
            parents: vec![],
            view: false,
        }];
        let mut columns = plan(&[], &live, now).rows;
        columns[0].unconfirmed_reason = None;
        columns[0].confirmed = Some(Confirmation {
            class: ruum_dbengine::DataClass::Personal,
            by: user,
            at: now,
            version: bv,
        });
        let mut b = row(t, branch, EngineKind::Postgres);
        b.branch_of = Some(source);
        b.branch_data = Some(crate::providers::DataCopy::SchemaOnly);
        b.key_node_id = Some(branch);
        let created = BranchCreated {
            by: crate::actor::Actor::user(user),
            constraints_left_out: 0,
            masked_as: Some(vec![classes::kept::MaskedColumn {
                schema: "public".into(),
                table: "people".into(),
                column: "email".into(),
                rel_oid: Some(1),
                attnum: Some(1),
                class: ruum_dbengine::DataClass::Personal,
            }]),
        };
        store
            .insert_branch(&b, &[], &columns, &created)
            .await
            .unwrap();
        assert!(pg_branch_at(&pool, t, branch).await.is_some());
        // Card MAIL-1: the classes of the masking stay with the branch, for its tenant only.
        assert_eq!(store.masked_as(t, branch).await.unwrap(), created.masked_as);
        assert_eq!(store.masked_as(t, source).await.unwrap(), None);
        assert_eq!(
            store.masked_as(TenantId::new(), branch).await.unwrap(),
            None
        );
        // Card D-3b: the journal entry on the source, in the same transaction.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        let entries: Vec<Value> = sqlx::query_scalar(
            "select data from journal where tenant_id = $1 and node_id = $2 \
             and type = 'database.branch_created'",
        )
        .bind(t)
        .bind(source)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0]["branch_id"], serde_json::json!(branch));
        assert_eq!(entries[0]["data"], "schema_only");
        assert_eq!(entries[0]["constraints_left_out"], 0);
        assert!(entries[0]["branch_at"].is_string());
        assert!(pg_branch_at(&pool, t, source).await.is_none());
        let copied = pg_migrations(&pool, t, branch).await;
        assert_eq!(copied.len(), 1, "only the applied row: {copied:?}");
        let applied = source_migrations.iter().find(|m| m.2 == "applied").unwrap();
        assert_eq!(copied[0].1, "0001_people");
        assert_eq!(copied[0].2, "applied");
        assert_ne!(copied[0].0, applied.0, "a new ID");
        assert_eq!(copied[0].3, None, "the restore point stays with the source");
        assert_eq!(applied.3, Some(rp));
        assert_eq!((copied[0].4, &copied[0].5), (user.0, &vec![7u8; 32]));
        let cols = classes::postgres::PgColumnStore::new(pool.clone());
        let stored = cols.list(t, branch).await.unwrap();
        assert_eq!(stored.len(), 1);
        let c = stored[0].confirmed.as_ref().expect("confirmed");
        assert_eq!(
            (c.class, c.version),
            (ruum_dbengine::DataClass::Personal, bv)
        );
        assert_eq!(stored[0].identity, live[0].identity);
        // A second insert is 409, and nothing more is written.
        assert_eq!(
            code(store.insert_branch(&b, &[], &columns, &created).await).0,
            409
        );
        assert_eq!(pg_migrations(&pool, t, branch).await.len(), 1);
        assert_eq!(cols.list(t, branch).await.unwrap().len(), 1);
        let u = store.usage(t).await.unwrap();
        assert_eq!((u.branches, u.postgres.count), (1, 1), "{u:?}");
        // A purge of the branch removes its rows; the source keeps its own.
        store.delete(t, branch).await.unwrap().unwrap();
        assert!(pg_migrations(&pool, t, branch).await.is_empty());
        assert!(cols.list(t, branch).await.unwrap().is_empty());
        assert_eq!(pg_migrations(&pool, t, source).await.len(), 3);
    }

    // ------------------------------------------------------- the key on the Postgres engine

    struct AllPersonal;

    #[async_trait]
    impl ruum_dbengine::CatalogSync for AllPersonal {
        async fn sync(
            &self,
            _catalog: &ruum_dbengine::Catalog,
        ) -> std::result::Result<ruum_dbengine::LensSpec, ruum_dbengine::EngineError> {
            // No column named: every column counts as personal (fails safe).
            Ok(ruum_dbengine::LensSpec::default())
        }
    }

    /// The pseudonym of `alice@example.com` as an agent without `read_personal` reads it from a
    /// database that the provider made (masked lens).
    async fn pseudonym_in(s: &Services, tenant: TenantId, id: NodeId) -> String {
        use ruum_dbengine::*;
        let row = s
            .databases
            .deps()
            .store
            .get(tenant, id)
            .await
            .unwrap()
            .unwrap();
        let engine = s.database_engines.get(row.engine).unwrap().clone();
        let key = s.tenant_keys.engine_key(tenant, None).await.unwrap();
        engine
            .apply_migration(
                &row.database_ref(),
                &key,
                &MigrationRequest {
                    up: "CREATE TABLE people (email text); \
                         INSERT INTO people VALUES ('alice@example.com');"
                        .into(),
                    timeout: Duration::from_secs(30),
                    dry_run: false,
                },
                &AllPersonal,
            )
            .await
            .unwrap();
        let out = engine
            .execute(
                &RoleRef::new(row.database_ref(), RoleKind::MaskedRead).unwrap(),
                &key,
                &StatementRequest {
                    sql: "SELECT email FROM people".into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(30),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        match &out.rows[0][0] {
            ruum_dbengine::Value::Text(t) => t.clone(),
            other => panic!("not a pseudonym: {other:?}"),
        }
    }

    /// Decision 0004-30, card D-1: `createDatabase` loads the tenant key through Q-4 and the
    /// engine installs it. Two databases of one tenant give the same pseudonym for the same
    /// value; a database of another tenant gives another one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn databases_of_a_tenant_share_the_tenant_key() {
        // In CI, and with RUUM_DBENGINE_REQUIRE_POSTGRES (the mutation check), the cluster is
        // required: a skip would let a broken key path pass.
        let required = std::env::var_os("CI").is_some()
            || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some();
        let Some(config) = ruum_dbengine::postgres::PostgresConfig::from_env() else {
            assert!(
                !required,
                "RUUM_DBHOST_URL is not set: this test needs the data cluster"
            );
            eprintln!("skipped: RUUM_DBHOST_URL is not set");
            return;
        };
        let engine = match ruum_dbengine::postgres::PostgresEngine::connect(config).await {
            Ok(e) => Arc::new(e) as Arc<dyn DatabaseEngine>,
            Err(e) => {
                assert!(!required, "the data cluster: {e}");
                eprintln!("skipped: the data cluster does not answer: {e}");
                return;
            }
        };
        let mut w = world().await;
        let parts = DatabaseParts {
            engines: Engines {
                postgres: Some(engine.clone()),
                sqlite: None,
            },
            keys: w.s.tenant_keys.clone(),
            store: w.handles.databases.clone(),
            typed: w.handles.typed.clone(),
            columns: w.s.databases.deps().columns.clone(),
            masking: w.s.databases.deps().masking.clone(),
            grants: w.s.databases.deps().grants.clone(),
            queries: Arc::new(query::MemoryQueryLog::new()),
        };
        install(&mut w.s, parts).unwrap();
        let a = ctx(w.team.id, w.alice);
        let mut ids = Vec::new();
        for name in ["One", "Two"] {
            let id =
                w.s.databases
                    .create(&a, create(w.folder, name, pg()))
                    .await
                    .unwrap()
                    .value
                    .node
                    .id;
            assert_eq!(
                settled(&w.s, &a, id).await.status.state,
                ProviderState::Ready
            );
            ids.push((w.team.id, id));
        }
        // Another tenant: Bob's personal space.
        let bob_home =
            w.s.identity
                .upsert_from_login(&login("frank"))
                .await
                .unwrap();
        let f = ctx(bob_home.home_tenant_id, bob_home.id);
        let root = w.s.nodes.root(&f).await.unwrap().id;
        let other =
            w.s.databases
                .create(&f, create(root, "Three", pg()))
                .await
                .unwrap()
                .value
                .node
                .id;
        assert_eq!(
            settled(&w.s, &f, other).await.status.state,
            ProviderState::Ready
        );
        ids.push((bob_home.home_tenant_id, other));
        let mut p = Vec::new();
        for (t, id) in &ids {
            p.push(pseudonym_in(&w.s, *t, *id).await);
        }
        assert!(
            crate::privacy::Pseudonym::parse(&p[0]).is_some(),
            "a masked read gives a pseudonym: {}",
            p[0]
        );
        assert_ne!(p[0], "alice@example.com");
        assert_eq!(
            p[0], p[1],
            "two databases of one tenant: the same pseudonym"
        );
        assert_ne!(p[0], p[2], "two tenants: different pseudonyms");
        // The pseudonym is the tenant key's (the Rust pseudonym of the same value).
        let key = w.s.tenant_keys.database_key(w.team.id, None).await.unwrap();
        let expected = crate::privacy::HmacPseudonymizer::new(key)
            .pseudonym_of_canonical("alice@example.com")
            .id()
            .to_string();
        assert_eq!(p[0], expected);
        for (t, id) in ids {
            let row = w.handles.databases.get(t, id).await.unwrap().unwrap();
            let _ = engine.drop_database(&row.database_ref()).await;
        }
    }
}
