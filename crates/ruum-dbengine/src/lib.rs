//! Ruum database engines (design section 16, step 2; `docs/STEP2.md` area 2).
//!
//! This file is the module border: the [`DatabaseEngine`] trait (a shared file of step 2). The
//! engines behind it are [`memory`] (a fake for unit tests: SQLite in memory, card E-1),
//! [`postgres`] (the shared data cluster, card E-2) and [`sqlite`] (files with replication, card
//! E-3). One conformance suite ([`conformance`]) tests every engine.
//!
//! The rules of the border (decisions 0004-29, 0004-30, 0004-32 and 0004-34):
//!
//! - The engine never sees a platform token. It gets the database, a role reference
//!   ([`RoleRef`]: database, kind, optional binding; never a bare kind) and the statement.
//! - It takes the pseudonym key of the database as a handle ([`PseudonymKey`]) when it creates
//!   a database, copies one (branch, copy, restore into a new node) and opens a connection for
//!   a statement or a migration (SQLite registers it per connection; Postgres has it in
//!   `ruum_mask.key`). No method returns a key.
//! - Untrusted SQL runs only in a session of the role of the request, in its own transaction,
//!   with the timeout. After each untrusted statement the engine checks that the transaction
//!   is still open ([`TransactionState`]); if not, it fails the request and closes the
//!   connection. Transaction control (`BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, ...) never
//!   leaves a partial migration or a statement without the timeout.
//! - [`DatabaseEngine::apply_migration`] runs the whole sequence of decision 0004-34 (f): drop
//!   the lens views, run `up` in an `owner` session, then read the catalog, sync it through the
//!   caller ([`CatalogSync`]) and rebuild the lens views, also after a failed `up`. No caller
//!   sequences these steps.
//! - An export leaves out the Ruum schemas, the roles and the grants, and never holds a key.

pub mod conformance;
pub mod error;
pub mod key;
mod lock;
pub mod memory;
pub mod model;
pub mod postgres;
pub mod role;
pub mod sqlite;

pub use error::EngineError;
pub use key::PseudonymKey;
pub use model::*;
pub use role::{RoleKind, RoleRef};

use async_trait::async_trait;

/// A database engine: Postgres on the shared data cluster, SQLite files, or the memory fake.
///
/// Every method that names an existing database takes a [`DatabaseRef`] and fails with
/// [`EngineError::NotFound`] when the engine has no database at that location for that tenant
/// and node.
#[async_trait]
pub trait DatabaseEngine: Send + Sync {
    /// The engine kind (`databases.engine`).
    fn kind(&self) -> EngineKind;

    /// Whether the engine masks every read of a restricted column in the engine itself (the lens
    /// of decision 0004-3): the Postgres engine (card Q-2) and the SQLite engine (card Q-3). The
    /// memory engine has no lens, so the query layer hides every value of an agent's result
    /// there (fail closed).
    fn has_lens(&self) -> bool {
        false
    }

    /// Makes an empty database with neutral names and its roles (one per kind of
    /// [`RoleKind::ALL`]), and installs `key` as its pseudonym key.
    async fn create_database(
        &self,
        new: &NewDatabase,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError>;

    /// Drops the database and its roles, its app roles too. Its restore points go with it.
    async fn drop_database(&self, db: &DatabaseRef) -> Result<(), EngineError>;

    /// The reference of a database that does not exist yet, with a fresh neutral name for
    /// [`NewDatabase::engine_name`]. Nothing is made.
    fn new_database_ref(&self, tenant_id: uuid::Uuid, node_id: uuid::Uuid) -> DatabaseRef;

    /// Drops the database of exactly this cluster and name, which a caller named and did not
    /// finish (card DBCOPY): also a copy that still holds the tenant and node of its source, and
    /// one that is closed. True when it is gone (also when it never was there), false when it is
    /// marked as in use ([`DatabaseEngine::mark_in_use`]) and stays.
    ///
    /// `with_roles`: its roles go too when the database holds the tenant and node of `db`. Only
    /// for a node whose databases are all the caller's: an unfinished restore in place has the
    /// roles of the live database.
    async fn drop_unfinished(
        &self,
        db: &DatabaseRef,
        with_roles: bool,
    ) -> Result<bool, EngineError>;

    /// Marks a database as handed out to its node: [`DatabaseEngine::drop_unfinished`] never
    /// drops it. The platform's rows say the same; this mark still says it after the platform's
    /// database went back to an earlier time.
    async fn mark_in_use(&self, db: &DatabaseRef) -> Result<(), EngineError>;

    /// Which of these databases exist and have no mark of [`DatabaseEngine::mark_in_use`].
    async fn unmarked(&self, names: &[String]) -> Result<Vec<String>, EngineError>;

    /// The open databases of the engine whose names are not in `known`. Snapshots of restore
    /// points are not databases and are left out.
    async fn unknown_databases(
        &self,
        known: &[String],
    ) -> Result<Vec<UnknownDatabase>, EngineError>;

    /// The schema of the database, without the Ruum objects.
    async fn catalog(&self, db: &DatabaseRef) -> Result<Catalog, EngineError>;

    /// Reads one small thing from the database: `Ok` when it answers. The cost does not grow with the
    /// schema or the data. The server ends the read itself after `within`, also when the caller went
    /// away, so no read stays behind.
    async fn answers(
        &self,
        db: &DatabaseRef,
        within: std::time::Duration,
    ) -> Result<(), EngineError>;

    /// The definitions of the views `names` in the database's own schema, and of every view that
    /// they read, directly or through another view. The query layer reads from them which view
    /// columns are computed from a restricted column, so that a published view shows no pseudonym
    /// to the public (card PRIV-1). Not the materialized views: they hold stored values.
    ///
    /// A name that is no view is left out. More than `limits`: only the views of `names`, each
    /// without its text and columns ([`ViewDefinition::unread`]), so the core never receives more
    /// than the limits (Kimi's second review of PRIV-1, finding 1).
    async fn view_definitions(
        &self,
        db: &DatabaseRef,
        names: &[String],
        limits: ViewLimits,
    ) -> Result<Vec<ViewDefinition>, EngineError>;

    /// Whether a masked session (a kind whose lens hides a value: `masked_write`, `write`) may
    /// not write here: the database holds tenant code (functions, triggers, rules, policies,
    /// foreign tables, decision 0004-38). Draft branches do not exist yet; the card that builds
    /// them marks their engine copy so that this answers `false` there. Tenant code runs on the real rows, whatever lens the writer has, and can copy a
    /// value into a column the writer may read (review-Q-2-2 P-1, review-Q-2-3 R-1). The query
    /// layer refuses such writes with an answer; the engine refuses them again in the request's
    /// own transaction, before and after the statement. An engine without a lens shows an agent
    /// no value at all, so the default is `false`. An engine with a lens ([`Self::has_lens`])
    /// must answer itself: the conformance case [`conformance::tenant_code`] fails for one that
    /// keeps the default (review-Q-2-s21-2 N-2).
    async fn tenant_code_on_live(&self, db: &DatabaseRef) -> Result<bool, EngineError> {
        let _ = db;
        Ok(false)
    }

    /// The functions of the tenant and where a write starts them: an agent's change that reaches
    /// one is refused while the database has a `secret` column (backlog T-573). The default (none)
    /// is right only for an engine without a lens, as for [`Self::tenant_code_on_live`]; the same
    /// conformance case checks it.
    async fn code_sites(&self, db: &DatabaseRef) -> Result<CodeSites, EngineError> {
        let _ = db;
        Ok(CodeSites::default())
    }

    /// The size of the database in bytes (`databases.size_bytes`).
    async fn size_bytes(&self, db: &DatabaseRef) -> Result<u64, EngineError>;

    /// Runs one untrusted statement in a session of `role`, in its own transaction: read-only
    /// for [`StatementMode::Read`] and for the kinds that cannot write, cancelled after
    /// `timeout`, at most `max_rows` rows and `max_bytes` bytes of row values. `key` is the pseudonym key of the database (SQLite
    /// registers it on the connection it opens; Postgres has it installed).
    ///
    /// A failure at COMMIT (for example a deferred constraint) fails the request like a failed
    /// statement ([`EngineError::Sql`] with the engine's code). The transaction is rolled back,
    /// nothing of the statement stays, and the next request works.
    async fn execute(
        &self,
        role: &RoleRef,
        key: &PseudonymKey,
        request: &StatementRequest,
    ) -> Result<StatementOutcome, EngineError>;

    /// [`DatabaseEngine::execute`] for a reader who must not learn a hidden value from the order
    /// of the rows (backlog T-258): the engine reads no table in the order of an index. Without
    /// it, a scan of an index on a hidden column gives the rows in the order of that column,
    /// also when the statement never names it, and a row cap then keeps the lowest values.
    /// Sorting that the statement asks for still works. The default is a plain `execute`: an
    /// engine without planner options (the memory engine, for tests only) has no such promise.
    async fn execute_without_index_order(
        &self,
        role: &RoleRef,
        key: &PseudonymKey,
        request: &StatementRequest,
    ) -> Result<StatementOutcome, EngineError> {
        self.execute(role, key, request).await
    }

    /// Empties the plain tables `tables` of the database's own schema (names as the engine stores
    /// them) for a caller whose lens kind cannot run `TRUNCATE` (card A2W): the caller never gives
    /// a statement. Right before it empties them, in the same transaction and under a lock that
    /// keeps every other session out, the engine checks that each one is an ordinary table
    /// without a trigger, without partitions, parents or children, and with no foreign key from a
    /// table outside `tables`, and that the database holds no tenant code (decision 0004-38). So
    /// no code of the tenant runs with the rights of the owner, and no other table is touched.
    /// Else [`EngineError::StatementNotAllowed`] with [`TRUNCATE_PLAIN_TABLES`] (or
    /// `tenant_code_on_live`), and nothing changed. `check_only` makes the checks without a lock
    /// and changes nothing. The default is for an engine without `TRUNCATE` (SQLite).
    async fn truncate_tables(
        &self,
        db: &DatabaseRef,
        tables: &[String],
        timeout: std::time::Duration,
        check_only: bool,
    ) -> Result<(), EngineError> {
        let _ = (db, tables, timeout, check_only);
        Err(EngineError::StatementNotAllowed(
            TRUNCATE_PLAIN_TABLES.to_string(),
        ))
    }

    /// Applies a migration: drops the lens views, runs `up` in an `owner` session in one
    /// transaction (rolled back on any failure, and always for a dry run), then reads the
    /// catalog, calls `sync` and rebuilds the lens views from its answer, also after a failed
    /// `up` (decision 0004-34 f). A failed `up` gives [`EngineError::MigrationFailed`]; a
    /// failure at the COMMIT of `up` (for example a deferred constraint) is a failed `up`.
    ///
    /// [`EngineError::CatalogSync`] from this method means that `up` is committed, but the lens
    /// is not rebuilt (it stays dropped, so the lens kinds fail closed) and the database stays
    /// `updating`. The caller records the migration as applied and runs
    /// [`DatabaseEngine::sync_lens`] again later.
    async fn apply_migration(
        &self,
        db: &DatabaseRef,
        key: &PseudonymKey,
        request: &MigrationRequest,
        sync: &dyn CatalogSync,
    ) -> Result<MigrationOutcome, EngineError>;

    /// Reads the catalog, calls `sync` and rebuilds the lens views from its answer in one engine
    /// transaction: after a class confirmation (`MaskingRules::classes_changed`) or a schema
    /// change outside a migration. Returns the catalog it synced.
    async fn sync_lens(
        &self,
        db: &DatabaseRef,
        key: &PseudonymKey,
        sync: &dyn CatalogSync,
    ) -> Result<Catalog, EngineError>;

    /// Copies a database into a new one (a branch, `copyNode`, a template): the current state
    /// of `source`, with the data of `data`. A masked copy computes pseudonyms with
    /// `source_key`; the new database gets `key` installed before it is returned (decision
    /// 0004-25). The source keeps working afterwards (Postgres drains it first, decision
    /// 0004-27).
    ///
    /// The engine does not compare `new.tenant_id` with `source.tenant_id`. A copy into another
    /// tenant (for example a template of the Ruum gallery, design 2.7) is the platform's decision, made before
    /// this call; the new database belongs to `new.tenant_id` only. The same holds for
    /// [`DatabaseEngine::restore_into_new`].
    async fn copy_database(
        &self,
        source: &DatabaseRef,
        source_key: &PseudonymKey,
        new: &NewDatabase,
        data: &CopyData,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError>;

    /// True for engines that implement snapshot restore points.
    fn supports_restore_points(&self) -> bool {
        false
    }

    /// Records a restore point and returns its mark.
    async fn create_restore_point(&self, db: &DatabaseRef)
    -> Result<RestorePointMark, EngineError>;

    /// Enumerates physical snapshots, including a snapshot whose metadata write was interrupted.
    async fn restore_point_marks(
        &self,
        db: &DatabaseRef,
    ) -> Result<Vec<RestorePointMark>, EngineError>;

    /// Removes this database's snapshot. Repeating a completed drop succeeds.
    async fn drop_restore_point(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
    ) -> Result<(), EngineError>;

    /// Opens a database again that an interrupted in-place restore (or its drain) left closed
    /// to connections, so the recovery can install the safety snapshot. The caller must hold
    /// the platform's lock of the database (no restore of it runs). Opening an open database
    /// changes nothing.
    async fn reopen_after_interrupted_restore(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        let _ = db;
        Ok(())
    }

    /// Restores the state of `source` at a restore point into a new database, with `key`
    /// installed. Point-in-time restore at any time inside the window is card E-4.
    async fn restore_into_new(
        &self,
        source: &DatabaseRef,
        at: &RestorePointMark,
        new: &NewDatabase,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError>;

    /// Restores the state of the database at a restore point in place (the caller records a
    /// restore point first and refuses queries while it runs). `key` is installed again.
    async fn restore_in_place(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
        key: &PseudonymKey,
    ) -> Result<(), EngineError>;

    /// [`DatabaseEngine::restore_in_place`] that keeps the database as it was right before the
    /// swap as the snapshot of the restore point `safety` (in place of its earlier snapshot). So
    /// a write that an app commits after `safety` was made, and before the swap, stays in the
    /// safety point (review D-4, Kimi finding 1). The error says whether the live database may
    /// have changed already ([`RestoreFailure::changed`]); when it did not, no rollback is due.
    ///
    /// `fence` is the caller's proof that it still owns the restore (its platform lock). The
    /// engine checks it under its own lifecycle lock right before the swap and stops, unchanged,
    /// when it no longer holds: a worker that lost its lock never swaps after a recovery ran
    /// (review D-4, Kimi finding 3).
    async fn restore_in_place_keeping(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
        key: &PseudonymKey,
        safety: &RestorePointMark,
        fence: &dyn Fence,
    ) -> Result<(), RestoreFailure> {
        let _ = safety;
        if !fence.holds().await {
            return Err(RestoreFailure {
                error: EngineError::NotReady,
                changed: false,
            });
        }
        self.restore_in_place(db, at, key)
            .await
            .map_err(|error| RestoreFailure {
                error,
                changed: true,
            })
    }

    /// Exports the content of the database: no Ruum schema, no role, no grant, no key
    /// (decision 0004-29).
    async fn export(&self, db: &DatabaseRef, format: ExportFormat) -> Result<Export, EngineError>;

    // ------------------------------------------------------------------ app roles (card D-5)
    //
    // The role of an app binding (`app_read`, `app_write`; decisions 0004-14 and 0004-32): one
    // LOGIN role per (database, kind, binding), lens `base`, `CONNECT` on its own database only,
    // no right in the Ruum schemas (no `ruum_mask`, decision 0006-3), never a member
    // of a role (the second role of a binding inherits from the first one).
    // The engine keeps its own list of them with the database (Postgres: `ruum_meta.roles`), so
    // trash, restore, purge and copies find them without the platform's rows. A copy never
    // carries them: `copy_database`, `restore_into_new` and a restore point make no app role and
    // keep no grant of one. Every method is idempotent.

    /// Makes the app role of `binding` with `kind` (an app kind; else
    /// [`EngineError::InvalidRole`]), or returns the one that exists. Its grants: `SELECT` on the
    /// tables, views and sequences of the database's own schema (`app_write` also `INSERT`,
    /// `UPDATE`, `DELETE`), for later tables too.
    async fn create_app_role(
        &self,
        db: &DatabaseRef,
        kind: RoleKind,
        binding: uuid::Uuid,
    ) -> Result<AppRole, EngineError>;

    /// The app roles of a database.
    async fn app_roles(&self, db: &DatabaseRef) -> Result<Vec<AppRole>, EngineError>;

    /// A new random password for the app role `role` (a [`RoleRef::app`]), valid for
    /// `valid_for`; the old password stops working. The memory engine answers
    /// [`EngineError::Unsupported`]: an app has no network path to it.
    async fn app_credentials(
        &self,
        role: &RoleRef,
        valid_for: std::time::Duration,
    ) -> Result<AppCredentials, EngineError>;

    /// [`DatabaseEngine::app_credentials`] for one holder of the binding (card DB-RENEW: a
    /// deployment of the app). A new password replaces the one that the same holder had; the
    /// password of the holder before it keeps working, so two versions of an app do not cut
    /// each other off during a release. A third holder takes the place of the one whose
    /// password was issued longest ago. The returned role name can differ from
    /// [`AppRole::role_name`]; both roles have the same rights and end together. A role that goes
    /// to another holder loses its sessions first. `fence` says whether the holder may still get
    /// a password: it is asked while no other password of the binding can be issued, and when it
    /// says no, nothing changes ([`EngineError::PermissionDenied`] [`HOLDER_ENDED`]). The default
    /// knows no holders.
    async fn app_credentials_for(
        &self,
        role: &RoleRef,
        holder: uuid::Uuid,
        fence: &dyn Fence,
        valid_for: std::time::Duration,
    ) -> Result<AppCredentials, EngineError> {
        let _ = holder;
        if !fence.holds().await {
            return Err(EngineError::PermissionDenied(HOLDER_ENDED.to_string()));
        }
        self.app_credentials(role, valid_for).await
    }

    /// The passwords of the binding that others got before the current one of `holder` stop
    /// working after `keep_for` at the latest. Open sessions stay. A password issued after the
    /// one of `holder` is not touched.
    async fn end_older_app_credentials(
        &self,
        role: &RoleRef,
        holder: uuid::Uuid,
        keep_for: std::time::Duration,
    ) -> Result<(), EngineError> {
        let _ = (role, holder, keep_for);
        Ok(())
    }

    /// The app role may not log in any more, and its sessions end (its database is in the
    /// trash).
    async fn suspend_app_role(&self, role: &RoleRef) -> Result<(), EngineError>;

    /// The app role may log in again. Refused ([`EngineError::PermissionDenied`]) while the
    /// apps of its database are suspended ([`DatabaseEngine::suspend_app_access`]).
    async fn resume_app_role(&self, role: &RoleRef) -> Result<(), EngineError>;

    /// The apps of the database are suspended (it is in the trash): every app role may not log
    /// in, its sessions end, and the call fails while one still runs. The engine keeps this
    /// with the database, so an app role made afterwards is made suspended, and no password is
    /// issued ([`EngineError::PermissionDenied`] `app_role_suspended`) until
    /// [`DatabaseEngine::resume_app_access`]. A copy does not inherit it.
    async fn suspend_app_access(&self, db: &DatabaseRef) -> Result<(), EngineError>;

    /// The apps of the database may log in again (it left the trash).
    async fn resume_app_access(&self, db: &DatabaseRef) -> Result<(), EngineError>;

    /// Ends the sessions of the app role, takes back its grants and drops it. A role that does
    /// not exist is not an error.
    async fn drop_app_role(&self, role: &RoleRef) -> Result<(), EngineError>;
}

/// The longest name of a schema, table or column that the platform keeps a class for, in characters
/// (the identifier limit of Postgres, `NAMEDATALEN - 1`).
pub const MAX_NAME_CHARS: usize = 63;

/// Every table and column of `catalog` has a name of 1 to [`MAX_NAME_CHARS`] characters. An engine
/// without this limit of its own (SQLite) checks it on the catalog that a migration leaves, before it
/// commits: a column without a class row would lose a `secret` class with its rename (card A2W-2).
/// Not for a view: it holds no values, and SQLite names a column of it after its expression.
pub(crate) fn check_table_names(catalog: &Catalog) -> Result<(), EngineError> {
    let tables = catalog.tables.iter();
    for t in tables.filter(|t| t.kind == RelationKind::Table) {
        let columns = t.columns.iter().map(|c| ("column", &c.name));
        for (what, name) in std::iter::once(("table", &t.name)).chain(columns) {
            if !(1..=MAX_NAME_CHARS).contains(&name.chars().count()) {
                let start: String = name.chars().take(MAX_NAME_CHARS).collect();
                return Err(EngineError::StatementNotAllowed(format!(
                    "the name of a {what} has 1 to {MAX_NAME_CHARS} characters; this one starts \
                     with \"{start}\""
                )));
            }
        }
    }
    Ok(())
}

/// The rule that [`DatabaseEngine::truncate_tables`] names when it refuses a table.
pub const TRUNCATE_PLAIN_TABLES: &str = "truncate_plain_tables";

/// The default limit of live restore points per database. Above the 50 migrations that one app
/// deployment may run on its preview branch (W-2d `MAX_NEW_RUNS`), each of which makes a
/// restore point. Provisional: the person confirms it from the D-4 measurements.
pub const DEFAULT_RESTORE_POINT_CAP: usize = 64;

/// Why [`DatabaseEngine::app_credentials_for`] refuses a holder whose fence does not hold.
pub const HOLDER_ENDED: &str = "app_credential_holder_ended";

/// The caller's ownership of a running restore ([`DatabaseEngine::restore_in_place_keeping`]), or
/// its right to a password ([`DatabaseEngine::app_credentials_for`]).
#[async_trait]
pub trait Fence: Send + Sync {
    /// Whether the caller still owns the restore, or may still get the password.
    async fn holds(&self) -> bool;
}

/// A fence that always holds (tests, callers without a platform lock).
pub struct NoFence;

#[async_trait]
impl Fence for NoFence {
    async fn holds(&self) -> bool {
        true
    }
}

/// A failed [`DatabaseEngine::restore_in_place_keeping`].
#[derive(Debug)]
pub struct RestoreFailure {
    pub error: EngineError,
    /// False only when the live database is certainly as it was (the failure came before the
    /// swap); true when it may hold the restored data.
    pub changed: bool,
}

/// The limit of live restore points per database (snapshots of every reason and the staging
/// copies of restores): `RUUM_DATABASE_RESTORE_POINT_CAP`, else [`DEFAULT_RESTORE_POINT_CAP`].
/// It must be the same on every replica. A restore checks for room for its copies before it
/// starts; only the rollback of a failed restore may go one staging copy above it for its run
/// (a rollback is never refused). A copy of the database (a branch) counts too while it is made, and
/// one that failed and could not be dropped counts until the sweep of the restore points drops it.
pub fn restore_point_cap() -> usize {
    std::env::var("RUUM_DATABASE_RESTORE_POINT_CAP")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_RESTORE_POINT_CAP)
}

/// Full snapshots share the data host with live databases. Enforce the limit
/// under the same lock as creation, including for automatic points.
fn check_snapshot_capacity(count: usize) -> Result<(), EngineError> {
    let cap = restore_point_cap();
    if count >= cap {
        return Err(EngineError::RestorePointLimit(cap));
    }
    Ok(())
}
