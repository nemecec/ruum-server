//! Migrations of a database (card D-2; design 8.5, decision 19; decisions 0004-8, 0004-19,
//! 0004-26, 0004-34 f, 0004-35 and 0004-40 h): `listDatabaseMigrations` and
//! `applyDatabaseMigration`.
//!
//! A migration is a row of `database_migrations` (migration 0004): its name, the BLAKE3
//! checksum of `up`, `up` as sent, the author's classes, the status (`applied`, `failed`,
//! `dry_run`), the sanitized error, the restore point taken before it, and the actor with
//! `on_behalf_of`.
//!
//! # `listDatabaseMigrations` ([`DatabaseService::list_migrations`])
//!
//! `view`; every row of the database, newest first, one page at a time (the cursor names the
//! database, so a cursor of another database is `400`). `error` is stored sanitized only
//! ([`stored_error`]: the SQLSTATE and the fixed text of decision 0004-8 with object names, as
//! `query_failed` shows them to people without `manage`), so no reader, also not a manager,
//! gets the engine's `DETAIL`, `HINT`, `WHERE` or a value from it. The contract shows no `up`
//! (`DatabaseMigration` has no such field), so nothing of `up` is listed. `new_columns` is
//! filled in the answer of the run only: the table has no column for it (backlog D2-1).
//!
//! # `applyDatabaseMigration` ([`DatabaseService::apply_migration`])
//!
//! The checks, in this order; each refusal comes before anything later runs, is locked or is
//! written:
//!
//! 1. A share link: `403 user_required`. `view` on the database (else `404`), then the right of
//!    the contract's "Who": `edit` on a branch with `masked` or `schema_only` data, `manage` on
//!    a live database and on a branch with `full` data (`403`; a viewer never reaches the
//!    statement rules). A database in the trash is `409`; one without its `databases` row yet
//!    is `503 database_not_ready`. Guests follow the same rights: a migration makes no node, so
//!    `guests_create_resources` does not apply.
//! 2. An agent on real data (live, or a `full` branch) needs an active `write_live` grant
//!    ([`grants::active`]): `403 write_grant_required` with the grant prompt URL in `hint`,
//!    before any approval is made (an approval never replaces the grant, decision 0004-12 a).
//! 3. An agent's `dry_run` on real data: `403 user_required`, hint `dry_run_on_draft_branch`
//!    (decision 0004-26): nothing runs, nothing is locked, no approval is made.
//! 4. The body: the name pattern, `up` of 1 to 1 000 000 characters, `data_classes` keys of the
//!    form `<schema>.<table>.<column>`. Then the statement rules of `up`
//!    ([`rules::check_migration`]): transaction control, `SET`, `SET LOCAL`, `RESET`,
//!    `set_config`, role statements, `ruum_*` and qualified names are `422
//!    statement_not_allowed` with the statement's number in `message` (hint
//!    `remove_transaction_control` for transaction control). `CREATE SCHEMA` and `CREATE
//!    EXTENSION` pass the rules and fail on the engine rights (`422 migration_failed`).
//!    For a caller who is not a person with `manage` (every agent, a person with `edit` on a
//!    draft branch), also the catalog-text rule ([`rules::migration_catalog_text_refusal`]):
//!    `up` runs as the schema owner, and a draft branch keeps the source's function bodies,
//!    comments and non-secret defaults, so reading them (also from a DO body or with dynamic
//!    SQL) is `422 statement_not_allowed`, hint `catalog_text_needs_manage` (Kimi review of D-2,
//!    run 17). A caller of [`DatabaseService::run_migration`] (W-3a) checks it the same way.
//! 5. An agent on real data without `approval_id`: an applied migration of the same name
//!    answers its stored result (nothing runs); else a pending approval of A-2
//!    ([`DatabaseService::request_migration`]: reason `migration`, `planned_columns` from
//!    parsing `up`) and `202`; the `up` in that answer is normalized (`shown_statement` with
//!    `full = false`, S-32). With `approval_id`, the run takes it (step 7).
//!
//!    Before the request, and again right before the approval is taken: an `up` that could copy
//!    or rename a `secret` column is `403 class_read_required`
//!    ([`query::agent_statements::check_secret_reach`]).
//!
//! Then [`DatabaseService::run_migration`], the part that the app publish also calls:
//!
//! 6. The migration lock of the database (DB-2, [`super::DatabaseStore::lock_migrations`]),
//!    held until the end. A caller waits for it at most [`LOCK_WAIT`], then gets the retryable
//!    `503 database_not_ready` ([`lock_busy`]); on Postgres a waiter holds no connection, and
//!    a holder holds one of a small pool of its own, never one of the store's main pool. A branch of the same database takes the same lock from before its
//!    engine copy until its rows are written, so a branch never records a migration as applied
//!    whose schema change is not in its copy. Under the lock: a name runs once (the same name
//!    with the same checksum answers the stored result; another checksum is `409 conflict`;
//!    failed and dry runs may repeat); the approval is checked ([`check_take`]: the same agent,
//!    database, name and `up`, approved, unused and unexpired, else A-2's `404` or `409`); the
//!    database must be `ready` (else the caller waits up to 10 s, then `503
//!    database_not_ready`).
//! 7. The database shows `updating` while the migration runs (a status report of its own
//!    generation; the status goes back only if nobody reported another one in between).
//! 8. A restore point first (not for a dry run): the engine's
//!    `DatabaseEngine::create_restore_point`, then the `database_restore_points` row (reason
//!    `before_migration`, actor, `on_behalf_of`). Then the take of the approval, in a store
//!    transaction of its own, before the engine runs anything: the approval is spent by this
//!    run whatever follows (a failed `up`, a failed write of the row), so one approval gives at
//!    most one run of `up`. The contract gives an approval for one run and says nothing of a
//!    second; a person approves again.
//! 9. `DatabaseEngine::apply_migration` with the strict catalog sync of card Q-2 over card K-1's
//!    column sync: the engine drops the lens views, runs `up` as the owner in one transaction,
//!    syncs the catalog (new columns arrive unconfirmed; renamed, retyped, rebuilt, swapped and
//!    re-added columns return to unconfirmed, decision 0004-28) and rebuilds the lens views,
//!    also after a failed `up` (decision 0004-34 f).
//! 10. One store transaction ([`super::DatabaseStore::record_migration`]): the migration row and
//!     the journal entry (`database.migration_applied` with counts and IDs, or
//!     `database.migration_failed` with the SQLSTATE; never an engine message). A dry run
//!     writes its row (`dry_run`, or `failed`) and no journal entry: the database did not
//!     change.
//! 11. After an applied migration, the classes (decision 0004-40 h): the author's
//!     `data_classes` for columns that this migration added or reset are confirmed when the
//!     author is a person with `manage` (as `confirmColumnClasses` by that person), and are
//!     stored as suggestions otherwise (an agent, a person with `edit` on a draft branch); the
//!     classes a person confirmed in the approval's decision are confirmed as that person, for
//!     the columns that this migration added or reset (never for one that was there, card
//!     PUBLISH-2, DATABASES-3).
//!     Entries for columns that do not exist after the migration are ignored. A failed or dry
//!     run confirms nothing. The confirmation is card K-1's write (a manifest version, the
//!     column rows, `database.columns_confirmed`, the lens rebuild), so it runs after the
//!     migration row is committed, still under the migration lock and before the database
//!     shows the status from before the run (queries wait while it is `updating`). It is tried
//!     twice; if it fails, the columns stay unconfirmed (`personal`) and the server logs an error.
//!     A column decided as `secret` does not wait for it: the catalog sync of step 9 stores that
//!     class with the row of the column ([`DecidedSecrets`], backlog D2-4).
//!
//! A failed `up` (a failing statement, a deferred constraint at `COMMIT`, `CREATE SCHEMA` or
//! `CREATE EXTENSION`, a timeout) leaves the schema, the rows, the column rows and the lens as
//! before; the answer is `422 migration_failed` (`504 statement_timeout` for a timeout) with the
//! SQLSTATE, the engine's text only for a person with `manage`, the fixed text otherwise.
//!
//! **The catalog sync failed** (`EngineError::CatalogSync`): `up` is committed (a dry run is
//! rolled back), the lens is not rebuilt. The run tries `sync_lens` once more; if that fails
//! too, the migration is recorded with the fixed text [`LENS_PENDING`] in `error` (its status
//! stays `applied`, or `dry_run`), the database stays `updating` (reason `lens_rebuild`), and
//! the lens kinds fail closed (the engine keeps the views dropped). This holds for a dry run
//! too: the engine dropped the views for it, so `updating` is the truth until they are back
//! (review D-2, 5). After a failed `up` the engine rebuilds the lens as well, but it reports
//! only the failure of `up`, so the run calls `sync_lens` once more there too; if that fails,
//! the failed row's sanitized error ends with `; ` and [`LENS_PENDING`]
//! ([`with_lens_pending`]). [`DatabaseService::sweep_lens_rebuilds`] (every
//! [`LENS_SWEEP_EVERY`] on the server, [`run_lens_sweeper`]) runs `sync_lens` again for such
//! rows, takes the mark out of the text ([`without_lens_pending`]) and sets the database
//! `ready`.
//!
//! The database itself has the mark too (`databases.lens_pending`,
//! [`DatabaseService::apply_with_lens_mark`]): from before the engine drops the views until they are
//! built again, for each run here and for a schema change through `queryDatabase`. So it also stays
//! when the server dies. While it is there, no kind but `owner` reads, and no status question makes
//! the database `ready`.
//!
//! # The app publish (hand-over to card W-3a)
//!
//! [`DatabaseService::run_migration`] is steps 6 to 11 for a caller that is checked already:
//! "the platform, with the deployer's right" (decision 0006-3). [`MigrationRun`] names the
//! context recorded as the actor, the database row, the migration, whether the author's classes
//! count as confirmed, and an optional [`ApprovalUse`]: the approval it takes right before the
//! engine runs `up` (step 8). The app publish and the preview deploy call it without the
//! REST layer; card D-2 does not call it from `apps/`.
//!
//! An approved app publish carries the person's decision in [`DecidedElsewhere`]. Each pending
//! migration checks the live column classes under the database migration lock before it runs.

pub(super) mod store;
#[cfg(test)]
mod tests;

use super::access::approvals::{
    ApprovalSubject, DatabaseApproval, DecidedClass, Take, approval_not_found, check_take,
    migration_hash,
};
use super::access::grants::{self, GrantKind};
pub use super::backups::{PublishRestore, PublishRestoreOf};
use super::classes::{
    ColumnRow, ConfirmItem, ConfirmRequest, DatabaseColumn, DecidedSecrets, UnconfirmedReason,
    effective_class, live_columns, user_schema,
};
use super::query::postgres_mask::parse_class_key;
use super::query::{self, GRANT_PROMPT_MINUTES, rules};
use super::{
    DatabaseRow, DatabaseService, DatabaseStatus, engine_not_available, in_trash, refuse_share_link,
};
use crate::actor::{Actor, Context};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{AgentId, NodeId, TenantId, UserId};
use crate::journal::{ChangeInfo, EventType, Written};
use crate::paging::{Cursor, Page, PageRequest};
use crate::providers::{DataCopy, ProviderState, ProviderStatus};
use async_trait::async_trait;
use ruum_dbengine::CatalogSync;
use ruum_dbengine::{
    ColumnRef, DataClass, DatabaseEngine, EngineError, MigrationRequest, RestorePointMark,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use uuid::Uuid;

/// The `error` of a migration whose run left the lens dropped (see the module docs): the whole
/// text of an applied or dry run, the end of a failed run's text after `; ` ([`with_lens_pending`]).
/// A fixed text: no engine text, no value.
pub const LENS_PENDING: &str =
    "the masking views of the database are being rebuilt, and masked reads wait";

/// The stored error of a run that left the lens dropped: [`LENS_PENDING`] after the run's own
/// error, if it has one.
pub fn with_lens_pending(error: Option<&str>) -> String {
    match error {
        Some(e) => format!("{e}; {LENS_PENDING}"),
        None => LENS_PENDING.to_string(),
    }
}

/// The stored error once the lens is rebuilt: `None` (not marked), `Some(None)` (the mark was
/// the whole text) or `Some(Some(error))` (the run's own error before the mark).
pub fn without_lens_pending(error: Option<&str>) -> Option<Option<String>> {
    let e = error?;
    if e == LENS_PENDING {
        return Some(None);
    }
    e.strip_suffix(LENS_PENDING)
        .and_then(|rest| rest.strip_suffix("; "))
        .map(|rest| Some(rest.to_string()))
}
/// The reason of the restore point before a migration (`restore_point_reason` of 0004).
pub const RESTORE_POINT_REASON: &str = "before_migration";
/// The start of the stored `error` of a failed run whose outcome is open (the engine's answer
/// leaves open whether `up` committed, [`EngineTouch::Maybe`]), and of the intent row that is
/// written before each run ([`RUN_STARTED`]). A publish refuses to run a name while such a `failed` row of
/// it remains (`409`, hint `migration_outcome_unknown`): a person checks the database first
/// (Kimi W-3a-m re-checks 1 and 2).
pub const OUTCOME_UNKNOWN: &str = "outcome_unknown";
/// The stored `error` of the intent row: a run that goes on now, or one that a server never
/// finished. [`DatabaseService::list_migrations`] tells them apart.
pub const RUN_STARTED: &str = "outcome_unknown: the run started";
/// How long the list of migrations tries the lock to learn whether a run goes on.
const LIST_LOCK_WAIT: Duration = Duration::from_millis(300);
/// The `reason` of the `updating` status while a migration runs.
pub const REASON_MIGRATION: &str = "migration";
/// The `reason` of the `updating` status while the lens waits for a rebuild.
pub const REASON_LENS_REBUILD: &str = "lens_rebuild";
/// The longest `up` (`ApplyDatabaseMigrationRequest.up`, characters).
pub const MAX_UP_CHARS: usize = 1_000_000;
/// The most entries of `data_classes`.
pub const MAX_DATA_CLASSES: usize = 2000;
/// How often the server rebuilds the lenses that a migration left dropped.
pub const LENS_SWEEP_EVERY: Duration = Duration::from_secs(30);
/// How long a migration waits for the migration lock of its database (another migration, a
/// branch copy, a lens rebuild of the sweeper) before `503 database_not_ready`.
pub const LOCK_WAIT: Duration = Duration::from_secs(10);
/// How long a branch waits for the migration lock of its source (it runs in the background).
pub const BRANCH_LOCK_WAIT: Duration = Duration::from_secs(15 * 60);
/// How long the lens sweeper waits for a migration lock; a busy database is tried next round.
pub const SWEEP_LOCK_WAIT: Duration = Duration::from_secs(2);
/// At most this many migration locks are held at the same time in one process (each holds one
/// connection of the Postgres store's lock pool, never one of its main pool); more wait, up to
/// their wait, then get [`lock_busy`].
pub const LOCK_CONNECTIONS: u32 = 8;

// ---------------------------------------------------------------------------- the model

/// `MigrationStatus` (`migration_status` of 0004).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStatus {
    Applied,
    Failed,
    RolledBack,
    DryRun,
}

impl MigrationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MigrationStatus::Applied => "applied",
            MigrationStatus::Failed => "failed",
            MigrationStatus::RolledBack => "rolled_back",
            MigrationStatus::DryRun => "dry_run",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "applied" => MigrationStatus::Applied,
            "failed" => MigrationStatus::Failed,
            "rolled_back" => MigrationStatus::RolledBack,
            "dry_run" => MigrationStatus::DryRun,
            other => return Err(Error::Internal(format!("bad migration status {other}"))),
        })
    }
}

/// A row of `database_migrations`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationRow {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub name: String,
    /// BLAKE3 of `up` ([`checksum`]).
    pub checksum: [u8; 32],
    /// `up` as sent. Never shown by this card's operations.
    pub up_sql: String,
    /// The author's classes, by `<schema>.<table>.<column>`.
    pub data_classes: Value,
    pub status: MigrationStatus,
    /// Sanitized ([`stored_error`]), or [`LENS_PENDING`].
    pub error: Option<String>,
    pub restore_point_id: Option<Uuid>,
    pub actor: Actor,
    pub at: OffsetDateTime,
}

impl MigrationRow {
    /// Whether the schema may have this migration: it is applied, or nobody knows the outcome.
    pub(crate) fn may_have_run(&self) -> bool {
        self.status == MigrationStatus::Applied
            || (self.status == MigrationStatus::Failed
                && self
                    .error
                    .as_deref()
                    .is_some_and(|e| e.starts_with(OUTCOME_UNKNOWN)))
    }
}

/// The checksum of `up`: BLAKE3 of its UTF-8 bytes (`DatabaseMigration.checksum`).
pub fn checksum(up: &str) -> [u8; 32] {
    *blake3::hash(up.as_bytes()).as_bytes()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Times in Postgres have microseconds; both stores keep that precision.
fn micros(t: OffsetDateTime) -> OffsetDateTime {
    t.replace_nanosecond(t.nanosecond() / 1000 * 1000)
        .unwrap_or(t)
}

/// `DatabaseMigration`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MigrationView {
    pub id: Uuid,
    pub node_id: NodeId,
    pub name: String,
    pub checksum: String,
    pub status: MigrationStatus,
    pub error: Option<String>,
    pub new_columns: Vec<DatabaseColumn>,
    /// What the run took from `PUBLIC` (`table t`, `routine f()`). Like `new_columns`, only in
    /// the answer of the run.
    pub closed_to_public: Vec<String>,
    pub restore_point_id: Option<Uuid>,
    pub by: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

impl MigrationView {
    pub fn of(row: &MigrationRow, new_columns: Vec<DatabaseColumn>) -> Self {
        Self {
            id: row.id,
            node_id: row.node_id,
            name: row.name.clone(),
            checksum: hex(&row.checksum),
            status: row.status,
            error: row.error.clone(),
            new_columns,
            closed_to_public: Vec::new(),
            restore_point_id: row.restore_point_id,
            by: row.actor,
            at: row.at,
        }
    }
}

/// `ApplyDatabaseMigrationRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct ApplyMigration {
    pub name: String,
    pub up: String,
    #[serde(default)]
    pub approval_id: Option<Uuid>,
    #[serde(default)]
    pub data_classes: Option<HashMap<String, DataClass>>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// What `applyDatabaseMigration` answers: the migration (`200`), or the approval an agent's
/// migration on real data waits for (`202`; nothing ran).
#[derive(Clone, Debug)]
pub enum Applied {
    Ran(Written<MigrationView>),
    Approval(DatabaseApproval),
}

/// An approval that a run takes right before the engine runs `up` (step 8 of the module docs).
#[derive(Clone, Debug)]
pub struct ApprovalUse {
    pub id: Uuid,
    /// The agent, the subject `migration` and the hash of the migration's name and `up`
    /// ([`migration_hash`]).
    pub take: Take,
}

/// A decision made elsewhere (card W-3b: `decideAppApproval` covers the migrations of an
/// agent's publish), or the classes a person confirms with their own publish (card PUBLISH-2).
/// Recorded on `database.migration_applied` and confirmed on new or reset
/// live columns as `decided_by`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecidedElsewhere {
    /// The approval of an agent's publish; `None` when a person confirms the classes with
    /// their own publish.
    pub approval_id: Option<Uuid>,
    pub decided_by: UserId,
    pub classes: Vec<DecidedClass>,
}

/// One planned migration to execute in [`DatabaseService::run_publish_batch`].
#[derive(Clone, Debug)]
pub struct PublishMigration {
    pub name: String,
    pub up: String,
    pub data_classes: HashMap<String, DataClass>,
}

/// Whether a migration in [`DatabaseService::run_publish_batch`] ran now or was already applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishMigrationStatus {
    Applied,
    AlreadyApplied,
}

/// How to restore one database to its state before [`DatabaseService::run_publish_batch`].
#[derive(Clone, Debug)]
pub struct PublishRollback {
    pub node_id: NodeId,
    pub mark: RestorePointMark,
    /// The `before_migration` restore point of the batch (the row of `mark`).
    pub restore_point_id: Uuid,
    pub migration_ids: Vec<Uuid>,
    /// The `applied` rows of the database when the batch ended, read under its lock (`None`
    /// when they could not be read): a rollback restores only while no other row is applied
    /// (Kimi W-3a-m re-checks 2 and 3, 10).
    pub applied_after: Option<HashSet<Uuid>>,
}

/// The publish that runs a [`DatabaseService::run_publish_batch`] (named on the journal of a
/// rollback restore).
#[derive(Clone, Copy, Debug)]
pub struct PublishOf {
    pub app_id: NodeId,
    pub deployment_id: Uuid,
}

/// What the publish checked before the live switch, checked again under the migration lock of
/// [`DatabaseService::run_publish_batch`] (Kimi W-3a-m, 1).
#[derive(Clone, Copy, Debug)]
pub struct PublishAuth<'a> {
    /// The names that may run new: the pending set of the preflight (for an agent, each one
    /// listed in its approval).
    pub allowed_new: &'a HashSet<String>,
    /// A person's publish: `manage` on the database, checked again before anything runs.
    pub require_manage: bool,
    /// Asked before each migration and before a failed batch is restored (card PUBLISH-2).
    pub guard: Option<&'a dyn PublishGuard>,
}

/// Whether a publish may still act on its live databases. When another server took it over, the live
/// app goes on writing, so no further migration runs and a failed batch is not restored.
#[async_trait::async_trait]
pub trait PublishGuard: Send + Sync + std::fmt::Debug {
    async fn holds(&self) -> bool;

    /// [`Self::holds`], and nobody takes the publish over until the answer drops (a restore). `None`
    /// when it does not hold.
    async fn hold(&self) -> Option<PublishHold>;
}

/// The guard of [`PublishGuard::hold`].
pub type PublishHold = Box<dyn std::any::Any + Send>;

impl PublishAuth<'_> {
    async fn holds(&self) -> bool {
        match self.guard {
            Some(g) => g.holds().await,
            None => true,
        }
    }

    async fn hold(&self) -> Option<PublishHold> {
        match self.guard {
            Some(g) => g.hold().await,
            None => Some(Box::new(())),
        }
    }
}

/// What a publish's run left behind for its caller ([`DatabaseService::run_publish_batch`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct RunTrace {
    /// Whether the engine may have changed the database.
    pub touched: EngineTouch,
    /// The row of the run (also when its write returned an error after the engine's success:
    /// the write may have committed).
    pub recorded: Option<Uuid>,
    /// The intent row written before the engine ran ([`OUTCOME_UNKNOWN`]), while it stays.
    pub intent: Option<Uuid>,
}

impl RunTrace {
    fn new() -> Self {
        Self {
            touched: EngineTouch::None,
            recorded: None,
            intent: None,
        }
    }
}

/// Whether a failed run may have changed the database (Kimi W-3a-m, 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EngineTouch {
    /// The engine was not called.
    None,
    /// The engine rolled `up` back (a statement error, a timeout, a refusal).
    Clean,
    /// `up` committed, or its outcome is open (the connection broke, the commit's answer was
    /// lost, the lens rebuild after a commit failed).
    Maybe,
}

/// The outcome of [`DatabaseService::run_publish_batch`] for one database.
#[derive(Clone, Debug)]
pub struct PublishBatchOutcome {
    /// One status per input migration, in input order.
    pub applied: Vec<PublishMigrationStatus>,
    /// What each input migration took from `PUBLIC`, in input order
    /// ([`MigrationView::closed_to_public`]).
    pub closed_to_public: Vec<Vec<String>>,
    /// Present when at least one new migration ran on the database.
    pub rollback: Option<PublishRollback>,
}

/// A failure during [`DatabaseService::run_publish_batch`], naming the failing migration's index.
#[derive(Debug)]
pub struct PublishBatchError {
    pub index: usize,
    pub error: Error,
    /// The batch stopped at `index` because the publish ran past its time budget.
    pub over_budget: bool,
    /// The migration at `index` was applied with another `up` (`409`, hint `migration_changed`).
    pub changed: bool,
    /// Set when the batch had changed the database: how its restore went.
    pub restore: Option<PublishRestore>,
}

/// A run of a migration for a caller that is checked already ([`DatabaseService::run_migration`]).
#[derive(Clone, Debug)]
pub struct MigrationRun<'a> {
    /// Recorded as the actor (and `on_behalf_of`) of the rows and the journal entry.
    pub ctx: &'a Context,
    pub db: DatabaseRow,
    pub name: String,
    pub up: String,
    /// The author's classes, by `<schema>.<table>.<column>` (checked keys).
    pub data_classes: HashMap<String, DataClass>,
    /// The author's classes count as confirmed (a person with `manage`); else they are stored
    /// as suggestions.
    pub author_confirms: bool,
    /// The caller may read the engine's error text (a person with `manage`).
    pub engine_text: bool,
    pub dry_run: bool,
    pub approval: Option<ApprovalUse>,
    /// A decision made outside D-2 (`decideAppApproval`), instead of `approval`.
    pub decided: Option<DecidedElsewhere>,
}

/// What [`super::DatabaseStore::record_migration`] writes in one transaction.
#[derive(Clone, Debug)]
pub struct MigrationRecord {
    pub row: MigrationRow,
    /// The journal entry (none for a dry run).
    pub event: Option<(EventType, Value)>,
    /// An approval to take first, with the time of its check, in the same transaction.
    /// [`DatabaseService::run_migration`] takes its approval before the engine run and passes
    /// none here.
    pub take: Option<(Uuid, Take, OffsetDateTime)>,
}

// ---------------------------------------------------------------------------- the lock

/// One held migration lock ([`MigrationLock`]).
#[async_trait]
pub trait LockGuard: Send {
    /// Releases the lock now.
    async fn release(self: Box<Self>);

    /// Whether the lock is still held (Postgres: its session still answers). A worker that
    /// outlives its lock must stop before its next step (review D-4, Kimi finding 3).
    async fn held(&mut self) -> bool {
        true
    }
}

/// The migration lock of one database (DB-2): a migration holds it while it runs, and a branch
/// of the database from before its engine copy until its rows are written. Dropping it releases
/// it too (Postgres: when the connection's transaction is rolled back); [`MigrationLock::release`]
/// releases it at once.
pub struct MigrationLock(Option<Box<dyn LockGuard>>);

impl MigrationLock {
    pub fn new(guard: impl LockGuard + 'static) -> Self {
        Self(Some(Box::new(guard)))
    }

    pub async fn release(mut self) {
        if let Some(g) = self.0.take() {
            g.release().await;
        }
    }

    /// [`LockGuard::held`].
    pub async fn held(&mut self) -> bool {
        match self.0.as_mut() {
            Some(g) => g.held().await,
            None => false,
        }
    }
}

impl std::fmt::Debug for MigrationLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MigrationLock")
    }
}

// ---------------------------------------------------------------------------- errors

fn validation(message: impl Into<String>, hint: &str) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message).with_hint(hint.to_string()))
}

/// Whether the error of a failed `up` means the engine rolled the transaction back for sure:
/// the server answered with an error, or the engine refused or cancelled the statement. A
/// broken connection (`NotReady`) or an engine fault (`Internal`, ...) may have come with the
/// `COMMIT`, and a statement that ended the transaction (`TransactionEnded`) may have committed
/// what ran before it, so their outcome is open (Kimi W-3a-m, 2).
fn rolled_back_by_engine(e: &EngineError) -> bool {
    matches!(
        e,
        EngineError::Sql { .. }
            | EngineError::Timeout
            | EngineError::StatementNotAllowed(_)
            | EngineError::PermissionDenied(_)
            | EngineError::ReadOnly
            | EngineError::MultipleStatements
    )
}

/// `403 user_required` for an agent's dry run on real data (decision 0004-26).
pub fn dry_run_refused() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::UserRequired,
            "an agent dry-runs a migration only on a branch with masked or schema_only data: a \
             dry run runs as the schema owner and takes the migration's locks",
        )
        .with_hint("dry_run_on_draft_branch"),
    )
}

/// `503 database_not_ready` (retryable): the migration lock of the database stayed busy for the
/// whole wait. Nothing ran.
pub fn lock_busy() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::DatabaseNotReady,
            "another migration, a branch copy or a lens rebuild of this database is running; \
             nothing ran",
        )
        .with_hint("retry")
        .with_retry_after(query::RETRY_AFTER_SECONDS),
    )
}

/// The migration locks of an automatic rollback, held from the read of the history
/// ([`guard_rollback`]) until the live switch is written. On Postgres the switch commits on the
/// transaction that owns the locks, so a server that lost its locks cannot commit the switch.
#[derive(Default)]
pub struct RollbackLocks {
    pub(crate) guards: Vec<MigrationLock>,
    pub(crate) transaction: Option<sqlx::Transaction<'static, sqlx::Postgres>>,
}

/// The hint of a rollback that would cross a schema change.
pub(crate) const ROLLBACK_SCHEMA_CHANGED: &str = "auto_rollback_migration";
/// The hint of a rollback for which Ruum cannot prove that it crosses none.
pub(crate) const ROLLBACK_HISTORY_UNPROVEN: &str = "auto_rollback_history_unproven";

pub(crate) fn rollback_schema_changed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the rollback crosses a migration or an in-place restore",
        )
        .with_hint(ROLLBACK_SCHEMA_CHANGED),
    )
}

pub(crate) fn rollback_history_unproven() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "Ruum cannot prove that the older release ran on the databases as they are now",
        )
        .with_hint(ROLLBACK_HISTORY_UNPROVEN),
    )
}

/// A change of a database's schema: an applied migration, a run whose outcome nobody knows, or a
/// finished in-place restore (but not the restore that undid a failed publish).
#[derive(Clone, Debug)]
pub struct SchemaChange {
    /// The name of a migration.
    pub name: Option<String>,
    /// When a migration's run started, or a restore ended.
    pub at: OffsetDateTime,
    /// The journal entry of the outcome. `None`: the journal gave it up (it is kept for
    /// [`crate::retention::JOURNAL_DAYS`]), the outcome was never written, or the row is a copy
    /// that came with a copied database.
    pub seq: Option<i64>,
}

/// What [`super::DatabaseStore::schema_history`] reads about one database.
#[derive(Clone, Debug, Default)]
pub struct SchemaHistory {
    /// The journal entry of the target's release, while the journal has it.
    pub release_seq: Option<i64>,
    pub changes: Vec<SchemaChange>,
}

/// The release that an automatic rollback goes back to.
#[derive(Clone, Copy)]
pub(crate) struct RollbackPoint<'a> {
    pub app: NodeId,
    pub deployment: Uuid,
    pub published_at: OffsetDateTime,
    /// `app_deployments.migrations`: the runs of its own publish.
    pub runs: &'a serde_json::Value,
}

/// Whether the schema of a database is the one that a release ran on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SchemaSince {
    Unchanged,
    /// The order of a change and the release cannot be told.
    Unproven,
    Changed,
}

/// How long before a release a change without a journal entry must have started to count as
/// older than it: more than any run takes, and more than the clocks of two servers differ.
const UNJOURNALED_MARGIN: time::Duration = time::Duration::days(1);

/// Compares each change with the release. The journal's sequence decides while it has both
/// entries. The journal gives up its oldest entries first, so a change that it still has is
/// newer than a release that it gave up. Without the entry of the change its time decides, with
/// a margin, and the runs of the release's own publish are older than the release.
pub(crate) fn schema_since(
    history: &SchemaHistory,
    node: NodeId,
    point: RollbackPoint<'_>,
) -> SchemaSince {
    let own = |name: &str| {
        point.runs.as_array().is_some_and(|runs| {
            runs.iter().any(|r| {
                r["status"] == "applied"
                    && r["database_id"] == serde_json::json!(node)
                    && r["name"] == name
            })
        })
    };
    history
        .changes
        .iter()
        .map(|c| match (c.seq, history.release_seq) {
            (Some(change), Some(release)) if change < release => SchemaSince::Unchanged,
            (Some(_), _) => SchemaSince::Changed,
            (None, _) if c.at + UNJOURNALED_MARGIN < point.published_at => SchemaSince::Unchanged,
            (None, _) if c.at > point.published_at => SchemaSince::Changed,
            (None, _) if c.name.as_deref().is_some_and(own) => SchemaSince::Unchanged,
            (None, _) => SchemaSince::Unproven,
        })
        .max()
        .unwrap_or(SchemaSince::Unchanged)
}

/// Takes the migration locks of `nodes` (sorted, without doubles) for an automatic rollback and
/// refuses it when the schema of one changed since `point`, or when nobody can tell. A lock that
/// is busy for [`SWEEP_LOCK_WAIT`] and a running restore are [`lock_busy`]: a later try decides.
pub(crate) async fn guard_rollback(
    store: &dyn super::DatabaseStore,
    tenant: TenantId,
    nodes: &[NodeId],
    point: RollbackPoint<'_>,
) -> Result<RollbackLocks> {
    let locks = store.lock_rollback_databases(tenant, nodes).await?;
    let mut since = SchemaSince::Unchanged;
    for &node in nodes {
        if store.restoring(tenant, node).await? {
            return Err(lock_busy());
        }
        let history = store
            .schema_history(tenant, node, point.app, point.deployment)
            .await?;
        since = since.max(schema_since(&history, node, point));
    }
    match since {
        SchemaSince::Unchanged => Ok(locks),
        SchemaSince::Changed => Err(rollback_schema_changed()),
        SchemaSince::Unproven => Err(rollback_history_unproven()),
    }
}

fn name_taken() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "a migration of this name was applied with another up",
        )
        .with_hint("/name: a name runs once; give the new migration a new name"),
    )
}

/// The `422 statement_not_allowed` (or `validation_failed`) of a refused statement of `up`.
fn refused_statement(n: usize, r: rules::Refusal) -> Error {
    let message = if n == 0 {
        r.message
    } else {
        format!("statement {n} of up: {}", r.message)
    };
    let mut p = ApiError::new(r.code.error_code(), message);
    p.hint = r.hint;
    Error::Api(p)
}

/// The migration name rule (`^[0-9]{4}_[a-z0-9_]{1,100}$`).
fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 6
        && b.len() <= 105
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'_'
        && b[5..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// A copy of an engine error, so one failure gives both the caller's answer and the stored,
/// sanitized text.
fn copy_engine_error(e: &EngineError) -> EngineError {
    use EngineError::*;
    match e {
        NotFound => NotFound,
        RestorePointNotFound => RestorePointNotFound,
        RestorePointLimit(cap) => RestorePointLimit(*cap),
        InvalidRole(s) => InvalidRole(s.clone()),
        ReadOnly => ReadOnly,
        Timeout => Timeout,
        MultipleStatements => MultipleStatements,
        StatementNotAllowed(s) => StatementNotAllowed(s.clone()),
        TransactionEnded => TransactionEnded,
        PermissionDenied(s) => PermissionDenied(s.clone()),
        Sql {
            code,
            message,
            in_routine,
        } => Sql {
            code: code.clone(),
            message: message.clone(),
            in_routine: *in_routine,
        },
        MigrationFailed(inner) => MigrationFailed(Box::new(copy_engine_error(inner))),
        CatalogSync(s) => CatalogSync(s.clone()),
        Unsupported(s) => Unsupported(s.clone()),
        NotReady => NotReady,
        Internal(s) => Internal(s.clone()),
    }
}

/// The text stored in `database_migrations.error` for a failed `up`: the SQLSTATE and the
/// sanitized message of `query_failed` for a reader without `manage` (decision 0004-8). Never
/// the engine's text.
pub fn stored_error(sanitized: &ApiError) -> String {
    match &sanitized.sqlstate {
        Some(s) => format!("SQLSTATE {s}: {}", sanitized.message),
        None => sanitized.message.clone(),
    }
}

/// The answer of a failed `up` for its caller: `422 migration_failed` with the SQLSTATE in
/// place of `query_failed`; a timeout stays `504 statement_timeout`.
fn failed_answer(e: Error) -> Error {
    match e {
        Error::Api(mut p) if p.code == ErrorCode::QueryFailed => {
            p.code = ErrorCode::MigrationFailed;
            p.message = format!(
                "the migration failed and was rolled back; the database is as before: {}",
                p.message
            );
            Error::Api(p)
        }
        Error::Api(p) => Error::Api(p),
        Error::Internal(_) => Error::Api(ApiError::new(
            ErrorCode::MigrationFailed,
            "the migration failed and was rolled back; the database is as before",
        )),
        other => other,
    }
}

// ---------------------------------------------------------------------------- the cursor

pub(super) fn page_cursor(kind: &str, node: NodeId, at: OffsetDateTime, id: Uuid) -> Cursor {
    use base64::Engine as _;
    Cursor(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!("{kind}.{node}.{}.{id}", at.unix_timestamp_nanos())),
    )
}

/// The position of a cursor of `node`'s list; a cursor of another list is `400`.
pub(crate) fn decode_cursor(node: NodeId, c: &Cursor) -> Result<(OffsetDateTime, Uuid)> {
    decode_page_cursor("m1", node, c)
}

pub(super) fn decode_page_cursor(
    kind: &str,
    node: NodeId,
    c: &Cursor,
) -> Result<(OffsetDateTime, Uuid)> {
    use base64::Engine as _;
    let bad = || {
        Error::Api(
            ApiError::new(ErrorCode::BadRequest, "the cursor is not valid")
                .with_hint("pass the next_cursor of the last page, or no cursor to start over"),
        )
    };
    let text = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c.0.as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(bad)?;
    let mut parts = text.splitn(4, '.');
    if parts.next() != Some(kind) {
        return Err(bad());
    }
    let of: NodeId = parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    if of != node {
        return Err(bad());
    }
    let nanos: i128 = parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    let id: Uuid = parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| bad())?;
    Ok((at, id))
}

/// One page of rows sorted newest first (at most `limit + 1` of them).
pub(crate) fn page_of(
    node: NodeId,
    mut items: Vec<MigrationRow>,
    limit: usize,
) -> Page<MigrationRow> {
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|r| page_cursor("m1", node, r.at, r.id))
    } else {
        None
    };
    Page { items, next_cursor }
}

// ---------------------------------------------------------------------------- classes

/// The live columns that a run added and the ones it returned to unconfirmed, from the column
/// rows before and after it.
fn touched(before: &[ColumnRow], after: &[ColumnRow]) -> (Vec<ColumnRef>, Vec<ColumnRef>) {
    let old: HashMap<&ColumnRef, &ColumnRow> = before
        .iter()
        .filter(|r| r.is_live())
        .map(|r| (&r.column, r))
        .collect();
    let (mut new, mut reset) = (Vec::new(), Vec::new());
    for r in after.iter().filter(|r| r.is_live()) {
        let is_reset = r
            .unconfirmed_reason
            .is_some_and(UnconfirmedReason::is_reset);
        match old.get(&r.column) {
            None if is_reset => reset.push(r.column.clone()),
            None => new.push(r.column.clone()),
            Some(b)
                if is_reset
                    && (b.confirmed.is_some()
                        || b.unconfirmed_reason != r.unconfirmed_reason
                        || b.identity != r.identity) =>
            {
                reset.push(r.column.clone())
            }
            // Reset and `secret` at once ([`DecidedSecrets`]), or a `secret` that a new definition
            // left as it was: a class that somebody decided with the migration still counts.
            Some(b) if r.confirmed.is_some() && another_place(b, r) => reset.push(r.column.clone()),
            Some(_) => {}
        }
    }
    (new, reset)
}

/// Whether the column of a name is another one, or another type or definition, than before.
fn another_place(before: &ColumnRow, after: &ColumnRow) -> bool {
    match (before.identity, after.identity) {
        (Some(a), Some(b)) => a != b,
        _ => before.data_type != after.data_type,
    }
}

/// `DatabaseColumn` of a column row (names of confirmers are left out).
fn column_view(row: &ColumnRow) -> DatabaseColumn {
    DatabaseColumn {
        schema: row.column.schema.clone(),
        table: row.column.table.clone(),
        column: row.column.column.clone(),
        data_type: row.data_type.clone(),
        data_class: effective_class(row),
        confirmed_class: row.confirmed.as_ref().map(|c| c.class),
        confirmed_by: row.confirmed.as_ref().map(|c| c.by),
        confirmed_by_display_name: None,
        confirmed_at: row.confirmed.as_ref().map(|c| c.at),
        suggestion: row
            .suggestion
            .as_ref()
            .map(|s| super::classes::ClassSuggestion {
                class: s.class,
                reason: s.reason.clone(),
                by: s.by,
                at: s.at,
            }),
    }
}

/// A column a dry run would add: unconfirmed, so `personal`.
fn dry_column(l: &super::classes::LiveColumn) -> DatabaseColumn {
    DatabaseColumn {
        schema: l.column.schema.clone(),
        table: l.column.table.clone(),
        column: l.column.column.clone(),
        data_type: l.data_type.clone(),
        data_class: DataClass::Personal,
        confirmed_class: None,
        confirmed_by: None,
        confirmed_by_display_name: None,
        confirmed_at: None,
        suggestion: None,
    }
}

fn column_of_key(key: &str) -> Option<ColumnRef> {
    parse_class_key(key).map(|(schema, table, column)| ColumnRef {
        schema,
        table,
        column,
    })
}

fn person_ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

// ---------------------------------------------------------------------------- the service

/// The status before a run marked the database `updating`, to put back after it.
pub(super) struct Marked {
    generation: i64,
    state: ProviderState,
    reason: Option<String>,
    message: Option<String>,
}

/// What the engine run gave.
struct Ran {
    status: MigrationStatus,
    error: Option<String>,
    /// The caller's answer of a failed `up`.
    problem: Option<Error>,
    sqlstate: Option<String>,
    lens_pending: bool,
    /// The columns a dry run would add.
    dry_columns: Vec<DatabaseColumn>,
    /// [`ruum_dbengine::MigrationOutcome::closed_to_public`].
    closed_to_public: Vec<String>,
}

/// The columns that a person decided to be `secret` with this run (the module docs, step 11): the
/// decider of its approval, or its author with `manage`.
fn decided_secrets(
    author: &Actor,
    author_confirms: bool,
    data_classes: &HashMap<String, DataClass>,
    decided: &[(ColumnRef, DataClass)],
    decider: Option<UserId>,
) -> Vec<(ColumnRef, UserId)> {
    let secret = |class: &DataClass| *class == DataClass::Secret;
    let by_decider = decider.into_iter().flat_map(|user| {
        decided
            .iter()
            .filter(move |(_, class)| secret(class))
            .map(move |(column, _)| (column.clone(), user))
    });
    let author = (author_confirms && author.is_user()).then_some(UserId(author.actor.id.0));
    let by_author = author.into_iter().flat_map(|user| {
        data_classes
            .iter()
            .filter(move |(_, class)| secret(class))
            .filter_map(move |(key, _)| Some((column_of_key(key)?, user)))
    });
    by_decider.chain(by_author).collect()
}

impl DatabaseService {
    /// `listDatabaseMigrations`: `view`; newest first.
    ///
    /// While a run goes on, its intent row is stored as `failed` with an open outcome, so that a
    /// server that stops leaves a trace (D2-5). Nobody may read `failed` of a run that goes on: a
    /// run holds the migration lock of the database, so while that lock is busy every intent row is
    /// left out (the clocks of the servers differ, so it need not be the newest row). The status
    /// of the database says `updating` meanwhile; a run whose lock broke goes on without it, so
    /// that status counts too.
    pub async fn list_migrations(
        &self,
        ctx: &Context,
        id: NodeId,
        page: PageRequest,
    ) -> Result<Page<MigrationView>> {
        refuse_share_link(ctx)?;
        let d = self.deps();
        self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::View).await?;
        let mut rows = d.store.list_migrations(ctx.tenant, id, &page).await?;
        let intent = |r: &MigrationRow| r.error.as_deref() == Some(RUN_STARTED);
        if rows.items.iter().any(intent) {
            let goes_on = match d
                .store
                .lock_migrations(ctx.tenant, id, LIST_LOCK_WAIT)
                .await
            {
                // No run goes on. Its row is final now, also when it ended since the read.
                Ok(lock) => {
                    let again = d.store.list_migrations(ctx.tenant, id, &page).await;
                    lock.release().await;
                    rows = again?;
                    let typed = self.typed_row(ctx.tenant, id).await?;
                    typed.state == ProviderState::Updating
                        && typed.reason.as_deref() == Some(REASON_MIGRATION)
                }
                Err(e) if e.to_api().code == ErrorCode::DatabaseNotReady => true,
                Err(e) => return Err(e),
            };
            if goes_on {
                rows.items.retain(|r| !intent(r));
            }
        }
        Ok(Page {
            items: rows
                .items
                .iter()
                .map(|r| MigrationView::of(r, Vec::new()))
                .collect(),
            next_cursor: rows.next_cursor,
        })
    }

    /// `applyDatabaseMigration`. See the module docs for the order of the checks.
    pub async fn apply_migration(
        &self,
        ctx: &Context,
        id: NodeId,
        req: ApplyMigration,
        public_url: &str,
    ) -> Result<Applied> {
        refuse_share_link(ctx)?;
        let d = self.deps();
        let node = self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::View).await?;
        let row = d.store.get(ctx.tenant, id).await?;
        let draft = row.as_ref().is_some_and(|r| {
            matches!(r.branch_data, Some(DataCopy::Masked | DataCopy::SchemaOnly))
        });
        let needed = if draft { Role::Edit } else { Role::Manage };
        authz::require(&*d.authz, &*d.nodes, ctx, id, needed).await?;
        if node.trashed_at.is_some() {
            return Err(in_trash());
        }
        let Some(row) = row else {
            return Err(query::not_ready_error().into());
        };
        let agent = ctx
            .actor
            .is_agent()
            .then_some(AgentId(ctx.actor.actor.id.0));
        let real = !draft;
        // 2. `write_live` before anything else of an agent on real data.
        if let Some(a) = agent
            && real
            && grants::active(
                &*d.grants,
                &*d.authz,
                ctx.tenant,
                id,
                a,
                GrantKind::WriteLive,
                crate::now(),
            )
            .await?
            .is_none()
        {
            return Err(query::write_grant_required(grants::grant_prompt_url(
                public_url,
                ctx.tenant,
                id,
                a,
                GrantKind::WriteLive,
                GRANT_PROMPT_MINUTES,
            ))
            .into());
        }
        // 3. An agent's dry run on real data (decision 0004-26).
        let dry_run = req.dry_run.unwrap_or(false);
        if agent.is_some() && real && dry_run {
            return Err(dry_run_refused());
        }
        // 4. The body and the statement rules.
        let classes = check_body(&req)?;
        let engine = row.engine;
        let up = req.up.clone();
        tokio::task::spawn_blocking(move || rules::check_migration(engine, &up))
            .await
            .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?
            .map_err(|(n, r)| refused_statement(n, r))?;
        let manage_person = ctx.actor.is_user() && node.my_role.is_some_and(|r| r >= Role::Manage);
        // The catalog's free-form text (function bodies, defaults, comments) is not behind the
        // lens and a draft branch keeps the source's: only a person with manage reads it in up.
        if !manage_person {
            let up = req.up.clone();
            if let Some((n, r)) = tokio::task::spawn_blocking(move || {
                rules::migration_catalog_text_refusal(engine, &up)
            })
            .await
            .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?
            {
                return Err(refused_statement(n, r));
            }
        }
        // 5. An agent on real data waits for a person.
        let mut approval = None;
        if let Some(a) = agent
            && real
            && !dry_run
        {
            if let Some(done) = d.store.applied_migration(ctx.tenant, id, &req.name).await? {
                return replay(&done, checksum(&req.up)).map(Applied::Ran);
            }
            self.check_agent_secrets(&row, &req.up).await?;
            let Some(approval_id) = req.approval_id else {
                let (pending, _) = self
                    .request_migration(ctx, &row, &req.name, &req.up, &classes)
                    .await?;
                return Ok(Applied::Approval(pending));
            };
            let key = d.queries.keys.tenant_key(ctx.tenant).await?;
            approval = Some(ApprovalUse {
                id: approval_id,
                take: Take {
                    agent: a,
                    subject: ApprovalSubject::Migration,
                    statement_hash: migration_hash(&key, id, &req.name, &req.up),
                },
            });
        }
        let run = MigrationRun {
            ctx,
            db: row,
            name: req.name,
            up: req.up,
            data_classes: classes,
            author_confirms: manage_person,
            engine_text: manage_person,
            dry_run,
            approval,
            decided: None,
        };
        self.run_migration(run).await.map(Applied::Ran)
    }

    /// An agent's migration on real data never moves the values of a `secret` column to a place
    /// without a class ([`query::agent_statements::check_secret_reach`], card A2W).
    pub(crate) async fn check_agent_secrets(&self, db: &DatabaseRow, up: &str) -> Result<()> {
        use query::agent_statements::{check_secret_reach, classes_now};
        let engine = self
            .deps()
            .engines
            .get(db.engine)
            .ok_or_else(|| engine_not_available(db.engine))?;
        let classes = classes_now(self, db.tenant_id, db.node_id, db.engine).await?;
        let at = db.database_ref();
        check_secret_reach(db.engine, up, &classes, Some((&**engine, &at))).await
    }

    /// Steps 6 to 11 of the module docs, for a caller that is checked already (the REST
    /// operation above; the app publish of card W-3a). Holds the migration lock of the database
    /// for the whole run.
    pub async fn run_migration(&self, run: MigrationRun<'_>) -> Result<Written<MigrationView>> {
        let d = self.deps();
        let engine = d
            .engines
            .get(run.db.engine)
            .cloned()
            .ok_or_else(|| engine_not_available(run.db.engine))?;
        let lock = d
            .store
            .lock_migrations(run.db.tenant_id, run.db.node_id, LOCK_WAIT)
            .await?;
        let result = self.run_locked(&run, &*engine).await;
        lock.release().await;
        result
    }

    /// Runs a publish deployment's migrations on one live database in order under one migration
    /// lock (card W-3a-m).
    ///
    /// Under the lock, before anything runs, the pending set (the names the database has not
    /// applied) is computed again and checked against the publish's own check: every pending
    /// name must be in `auth.allowed_new` (the pending set of the preflight; for an agent each
    /// of them is listed in the approval), else `409 conflict` (hint `approval_stale` for an
    /// agent, `live_migrations_changed` for a person) and nothing runs; with
    /// `auth.require_manage` the caller must hold `manage` on the database now (a grant taken
    /// away since the preflight counts). A name applied with another `up` is refused
    /// ([`PublishBatchError::changed`]).
    ///
    /// Already-applied migrations (same name and checksum) are skipped with
    /// [`PublishMigrationStatus::AlreadyApplied`]. If any new migration needs to run, one restore
    /// point is taken before the first new migration runs. When a migration fails after an
    /// earlier one of the batch committed, or when the failing run itself may have committed
    /// (its row could not be written, or the engine's answer leaves the outcome open), the
    /// database is restored to that point ([`Self::restore_after_failed_publish`]) and
    /// [`PublishBatchError::restore`] tells how that went.
    // One call per database and publish: the size of the error does not matter.
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub async fn run_publish_batch(
        &self,
        ctx: &Context,
        db: &DatabaseRow,
        migrations: &[PublishMigration],
        author_confirms: bool,
        engine_text: bool,
        decided: Option<&DecidedElsewhere>,
        auth: PublishAuth<'_>,
        publish: PublishOf,
        deadline: Instant,
    ) -> std::result::Result<PublishBatchOutcome, PublishBatchError> {
        if migrations.is_empty() {
            return Ok(PublishBatchOutcome {
                applied: Vec::new(),
                closed_to_public: Vec::new(),
                rollback: None,
            });
        }
        let fail = |index: usize, error: Error| PublishBatchError {
            index,
            error,
            over_budget: false,
            changed: false,
            restore: None,
        };
        let d = self.deps();
        let engine = d
            .engines
            .get(db.engine)
            .cloned()
            .ok_or_else(|| fail(0, engine_not_available(db.engine)))?;
        let mut lock = d
            .store
            .lock_migrations(db.tenant_id, db.node_id, LOCK_WAIT)
            .await
            .map_err(|error| fail(0, error))?;

        let mut statuses = vec![PublishMigrationStatus::AlreadyApplied; migrations.len()];
        let mut closed_to_public = vec![Vec::new(); migrations.len()];
        let mut pending_indices = Vec::new();
        let mut seen = HashSet::with_capacity(migrations.len());
        for (idx, m) in migrations.iter().enumerate() {
            if !seen.insert(m.name.as_str()) {
                lock.release().await;
                return Err(fail(idx, name_taken()));
            }
            match d
                .store
                .applied_migration(db.tenant_id, db.node_id, &m.name)
                .await
            {
                Ok(Some(done)) => {
                    if done.checksum != checksum(&m.up) {
                        lock.release().await;
                        return Err(PublishBatchError {
                            changed: true,
                            ..fail(idx, name_taken())
                        });
                    }
                }
                Ok(None) => pending_indices.push(idx),
                Err(error) => {
                    lock.release().await;
                    return Err(fail(idx, error));
                }
            }
        }

        if pending_indices.is_empty() {
            lock.release().await;
            return Ok(PublishBatchOutcome {
                closed_to_public: vec![Vec::new(); statuses.len()],
                applied: statuses,
                rollback: None,
            });
        }

        // The authorization of the preflight, checked again under the lock (Kimi W-3a-m, 1):
        // another publish's rollback may have made an applied migration pending since, and a
        // person's `manage` may be gone.
        let first_idx = pending_indices[0];
        if let Some(&idx) = pending_indices
            .iter()
            .find(|&&i| !auth.allowed_new.contains(migrations[i].name.as_str()))
        {
            lock.release().await;
            let hint = if decided.is_some_and(|d| d.approval_id.is_some()) {
                "approval_stale"
            } else {
                "live_migrations_changed"
            };
            return Err(fail(
                idx,
                Error::Api(
                    ApiError::new(
                        ErrorCode::Conflict,
                        "the migrations that would run on the live database changed since the \
                         publish was checked; nothing ran: publish again",
                    )
                    .with_hint(hint),
                ),
            ));
        }
        match self
            .outcome_unknown(db.tenant_id, db.node_id, &pending_indices, migrations)
            .await
        {
            Ok(None) => {}
            Ok(Some(idx)) => {
                lock.release().await;
                return Err(fail(
                    idx,
                    Error::Api(
                        ApiError::new(
                            ErrorCode::Conflict,
                            "an earlier run of this migration on the live database ended with an \
                             unknown outcome (it may have committed); nothing ran: a person \
                             checks the database; if the migration's changes are missing, apply \
                             it with applyDatabaseMigration; if they are there, later changes \
                             need a new migration name",
                        )
                        .with_hint("migration_outcome_unknown"),
                    ),
                ));
            }
            Err(error) => {
                lock.release().await;
                return Err(fail(first_idx, error));
            }
        }
        if auth.require_manage
            && let Err(error) =
                authz::require(&*d.authz, &*d.nodes, ctx, db.node_id, Role::Manage).await
        {
            lock.release().await;
            return Err(fail(first_idx, error));
        }

        if let Err(error) = self.wait_serving(db.tenant_id, db.node_id).await {
            lock.release().await;
            return Err(fail(first_idx, error));
        }
        let marked = self
            .mark_updating(db.tenant_id, db.node_id, REASON_MIGRATION)
            .await;

        let mark = match engine.create_restore_point(&db.database_ref()).await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(tenant = %db.tenant_id, node = %db.node_id, error = %e, "the restore point before a migration failed");
                self.unmark(db.tenant_id, db.node_id, marked).await;
                lock.release().await;
                return Err(fail(
                    first_idx,
                    Error::api(
                        ErrorCode::Unavailable,
                        "the database could not record a restore point; nothing ran; try again",
                    ),
                ));
            }
        };
        let restore_point_id = match d
            .store
            .insert_restore_point(ctx, db.node_id, RESTORE_POINT_REASON, &mark)
            .await
        {
            Ok(id) => id,
            Err(error) => {
                self.unmark(db.tenant_id, db.node_id, marked).await;
                lock.release().await;
                return Err(fail(first_idx, error));
            }
        };

        let mut applied_ids = Vec::with_capacity(pending_indices.len());
        let mut batch_lens_pending = false;
        for &idx in &pending_indices {
            let m = &migrations[idx];
            let run = MigrationRun {
                ctx,
                db: db.clone(),
                name: m.name.clone(),
                up: m.up.clone(),
                data_classes: m.data_classes.clone(),
                author_confirms,
                engine_text,
                dry_run: false,
                approval: None,
                decided: decided.cloned(),
            };
            // The time budget of the publish, checked before each migration (as W-2d does for
            // a preview): a run is never cut in the middle, so its outcome is always known.
            let over_budget = Instant::now() >= deadline;
            let mut trace = RunTrace::new();
            let ran = if over_budget {
                Err(Error::api(
                    ErrorCode::StatementTimeout,
                    "the migrations of the publish ran past their time budget",
                ))
            } else if !auth.holds().await {
                Err(Error::api(
                    ErrorCode::Conflict,
                    "another server took this publish over",
                ))
            } else {
                self.run_one_locked(
                    &run,
                    &*engine,
                    Some(restore_point_id),
                    false,
                    &mut batch_lens_pending,
                    &mut trace,
                )
                .await
            };
            match ran {
                Ok(written) => {
                    statuses[idx] = PublishMigrationStatus::Applied;
                    applied_ids.push(written.value.id);
                    closed_to_public[idx] = written.value.closed_to_public;
                }
                Err(error) => {
                    // Kimi W-3a-m, 2: a run that committed (its row failed) or may have
                    // committed is undone too, also when it is the first of the batch.
                    // The row of a run whose outcome is open (`failed`, marked
                    // `outcome_unknown`) is undone with the batch: a restore that ends well
                    // marks it `rolled_back`, else it stays the fence of its name.
                    // An unresolved intent row is in the list too.
                    let mut undo = applied_ids.clone();
                    for id in [trace.recorded, trace.intent].into_iter().flatten() {
                        if trace.touched == EngineTouch::Maybe && !undo.contains(&id) {
                            undo.push(id);
                        }
                    }
                    let changed = !applied_ids.is_empty() || trace.touched == EngineTouch::Maybe;
                    // Held to the end of the restore.
                    let hold = if changed { auth.hold().await } else { None };
                    let restore = if hold.is_some() {
                        let r = self
                            .restore_after_failed_publish(
                                ctx,
                                db,
                                &*engine,
                                restore_point_id,
                                &mark,
                                PublishRestoreOf {
                                    app_id: publish.app_id,
                                    deployment_id: publish.deployment_id,
                                    migration_ids: undo,
                                },
                                &mut lock,
                            )
                            .await;
                        Some(r)
                    } else {
                        None
                    };
                    if batch_lens_pending && !restore.as_ref().is_some_and(PublishRestore::restored)
                    {
                        self.mark_updating(db.tenant_id, db.node_id, REASON_LENS_REBUILD)
                            .await;
                    } else {
                        self.unmark(db.tenant_id, db.node_id, marked).await;
                    }
                    lock.release().await;
                    return Err(PublishBatchError {
                        over_budget,
                        restore,
                        ..fail(idx, error)
                    });
                }
            }
        }

        if batch_lens_pending {
            self.mark_updating(db.tenant_id, db.node_id, REASON_LENS_REBUILD)
                .await;
        } else {
            self.unmark(db.tenant_id, db.node_id, marked).await;
        }
        let applied_after = self.applied_rows(db.tenant_id, db.node_id).await.ok();
        lock.release().await;
        Ok(PublishBatchOutcome {
            applied: statuses,
            closed_to_public,
            rollback: Some(PublishRollback {
                node_id: db.node_id,
                mark,
                restore_point_id,
                migration_ids: applied_ids,
                applied_after,
            }),
        })
    }

    /// Resolves the intent row of `trace` (deletes it: the run's own row tells the outcome),
    /// retrying twice. A write that fails leaves the name fenced: safe, a person looks at it.
    async fn resolve_intent(&self, tenant: TenantId, node: NodeId, trace: &mut RunTrace) {
        let Some(id) = trace.intent else { return };
        let d = self.deps();
        for attempt in 0..3 {
            match d.store.drop_migration_intents(tenant, node, &[id]).await {
                Ok(_) => {
                    trace.intent = None;
                    return;
                }
                Err(e) => {
                    tracing::warn!(%tenant, %node, attempt,
                        error = %crate::providers::store::error_text(&e),
                        "the intent row of a publish run was not resolved");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
        tracing::error!(%tenant, %node, intent = %id,
            "the intent row of a publish run stays; publishes of this name are refused until it is resolved");
    }

    /// The first of `pending` (indexes into `migrations`) that has a `failed` row with an open
    /// outcome ([`OUTCOME_UNKNOWN`]) on the database. Such a row goes only when its run's
    /// outcome becomes known (deleted) or a restore undid it (`rolled_back`); a newer row of
    /// the name does not lift it (Kimi W-3a-m re-check 2, 9). Reads every row of the database.
    async fn outcome_unknown(
        &self,
        tenant: TenantId,
        node: NodeId,
        pending: &[usize],
        migrations: &[PublishMigration],
    ) -> Result<Option<usize>> {
        let d = self.deps();
        let names: HashSet<&str> = pending
            .iter()
            .map(|&i| migrations[i].name.as_str())
            .collect();
        let mut cursor = None;
        loop {
            let page = d
                .store
                .list_migrations(
                    tenant,
                    node,
                    &PageRequest {
                        cursor,
                        limit: Some(200),
                    },
                )
                .await?;
            for row in &page.items {
                if names.contains(row.name.as_str())
                    && row.status == MigrationStatus::Failed
                    && row
                        .error
                        .as_deref()
                        .is_some_and(|e| e.starts_with(OUTCOME_UNKNOWN))
                {
                    return Ok(pending
                        .iter()
                        .copied()
                        .find(|&i| migrations[i].name == row.name));
                }
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(None)
    }

    /// Of the migrations `names` of a release that was cut off (card PUBLISH-2), the ones that ran
    /// on the live database `node` or that may have run ([`OUTCOME_UNKNOWN`]), sorted.
    pub(crate) async fn left_by_a_cut_release(
        &self,
        tenant: TenantId,
        node: NodeId,
        names: &HashSet<&str>,
    ) -> Result<Vec<String>> {
        let d = self.deps();
        let mut out = std::collections::BTreeSet::new();
        let mut cursor = None;
        loop {
            let page = d
                .store
                .list_migrations(
                    tenant,
                    node,
                    &PageRequest {
                        cursor,
                        limit: Some(200),
                    },
                )
                .await?;
            for row in page.items {
                let unknown = row.status == MigrationStatus::Failed
                    && row
                        .error
                        .as_deref()
                        .is_some_and(|e| e.starts_with(OUTCOME_UNKNOWN));
                if names.contains(row.name.as_str())
                    && (unknown || row.status == MigrationStatus::Applied)
                {
                    out.insert(row.name);
                }
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(out.into_iter().collect()),
            }
        }
    }

    /// The `applied` migration rows of a database.
    async fn applied_rows(&self, tenant: TenantId, node: NodeId) -> Result<HashSet<Uuid>> {
        let d = self.deps();
        let mut out = HashSet::new();
        let mut cursor = None;
        loop {
            let page = d
                .store
                .list_migrations(
                    tenant,
                    node,
                    &PageRequest {
                        cursor,
                        limit: Some(200),
                    },
                )
                .await?;
            out.extend(
                page.items
                    .iter()
                    .filter(|m| m.status == MigrationStatus::Applied)
                    .map(|m| m.id),
            );
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(out),
            }
        }
    }

    /// Undoes a committed [`DatabaseService::run_publish_batch`] on one database when a later
    /// database or step of the same publish failed: under the database's migration lock, the
    /// restore of [`Self::restore_after_failed_publish`] (journaled, with a safety point, never
    /// without one). Returns what happened, for the publish's answer.
    pub async fn rollback_publish_batch(
        &self,
        ctx: &Context,
        rb: &PublishRollback,
        publish: PublishOf,
    ) -> PublishRestore {
        let tenant = ctx.tenant;
        let d = self.deps();
        let kept = |reason: &'static str| {
            tracing::error!(%tenant, node = %rb.node_id, reason,
                "a failed publish could not restore a live database; it keeps the publish's migrations");
            PublishRestore::Kept { reason }
        };
        let db = match d.store.get(tenant, rb.node_id).await {
            Ok(Some(row)) => row,
            Ok(None) => return kept("database_gone"),
            Err(e) => {
                tracing::warn!(%tenant, node = %rb.node_id,
                    error = %crate::providers::store::error_text(&e),
                    "could not load a database to roll back publish migrations");
                return kept("database_unavailable");
            }
        };
        let Some(engine) = d.engines.get(db.engine).cloned() else {
            return kept("engine_unavailable");
        };
        let mut lock = match d.store.lock_migrations(tenant, rb.node_id, LOCK_WAIT).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(%tenant, node = %rb.node_id,
                    error = %crate::providers::store::error_text(&e),
                    "could not take the migration lock to roll back publish migrations");
                return kept("database_busy");
            }
        };
        // Kimi W-3a-m re-check 2, 10: the batch released its lock when it finished. A
        // migration applied since (another publish, applyDatabaseMigration: an applied row that
        // was not there when the batch ended; no clock is compared) or a restore that runs now
        // would be undone too, with its rows left as they are: keep the batch then.
        let changed = match (
            &rb.applied_after,
            self.applied_rows(tenant, rb.node_id).await,
        ) {
            (Some(after), Ok(now)) => !now.is_subset(after),
            _ => true,
        };
        if changed {
            lock.release().await;
            return kept("database_changed_since");
        }
        if !matches!(d.store.restoring(tenant, rb.node_id).await, Ok(false)) {
            lock.release().await;
            return kept("restore_running");
        }
        let marked = self
            .mark_updating(tenant, rb.node_id, REASON_MIGRATION)
            .await;
        let restore = self
            .restore_after_failed_publish(
                ctx,
                &db,
                &*engine,
                rb.restore_point_id,
                &rb.mark,
                PublishRestoreOf {
                    app_id: publish.app_id,
                    deployment_id: publish.deployment_id,
                    migration_ids: rb.migration_ids.clone(),
                },
                &mut lock,
            )
            .await;
        self.unmark(tenant, rb.node_id, marked).await;
        lock.release().await;
        restore
    }

    async fn run_locked(
        &self,
        run: &MigrationRun<'_>,
        engine: &dyn DatabaseEngine,
    ) -> Result<Written<MigrationView>> {
        let mut lens_pending = false;
        let mut trace = RunTrace::new();
        self.run_one_locked(run, engine, None, true, &mut lens_pending, &mut trace)
            .await
    }

    /// One D-2 run under a held migration lock. `trace` tells a caller whose run failed
    /// whether the engine may have changed the database, and which rows it wrote.
    ///
    /// Every run but a dry run first writes an intent row: `failed`, error [`RUN_STARTED`] (if
    /// that write fails, nothing runs; D2-5). Once the outcome is known (the
    /// run's row is written and the engine applied `up`, or rolled it back for sure) the intent
    /// is deleted; otherwise it stays, and a publish refuses the name until a restore that undid
    /// it marks it `rolled_back` (Kimi W-3a-m re-check 2).
    async fn run_one_locked(
        &self,
        run: &MigrationRun<'_>,
        engine: &dyn DatabaseEngine,
        pre_restore_point: Option<Uuid>,
        manage_status: bool,
        lens_pending_out: &mut bool,
        trace: &mut RunTrace,
    ) -> Result<Written<MigrationView>> {
        let d = self.deps();
        let (ctx, db) = (run.ctx, &run.db);
        let (tenant, node) = (db.tenant_id, db.node_id);
        let sum = checksum(&run.up);
        // A name runs once.
        if !run.dry_run
            && let Some(done) = d.store.applied_migration(tenant, node, &run.name).await?
        {
            return replay(&done, sum);
        }
        if run.approval.is_some() && run.decided.is_some() {
            return Err(Error::Internal(
                "a migration run cannot take both an approval and an external decision".into(),
            ));
        }
        // The approval: checked now, taken with the migration row (or decided elsewhere).
        let at = micros(crate::now());
        let mut decided: Vec<(ColumnRef, DataClass)> = Vec::new();
        let mut decider = None;
        let mut external_approval_id = None;
        if let Some(u) = &run.approval {
            let a = d
                .approvals
                .get(tenant, node, u.id)
                .await?
                .ok_or_else(approval_not_found)?;
            check_take(&a, &u.take, at)?;
            self.require_approver(tenant, node, u.id).await?;
            decided = a
                .planned_columns
                .iter()
                .filter_map(|c| {
                    c.decided_class.map(|k| {
                        (
                            ColumnRef {
                                schema: c.schema.clone(),
                                table: c.table.clone(),
                                column: c.column.clone(),
                            },
                            k,
                        )
                    })
                })
                .collect();
            decider = a.decided_by;
        } else if let Some(ext) = &run.decided {
            decided = ext
                .classes
                .iter()
                .map(|c| {
                    (
                        ColumnRef {
                            schema: c.schema.clone(),
                            table: c.table.clone(),
                            column: c.column.clone(),
                        },
                        c.class,
                    )
                })
                .collect();
            decider = Some(ext.decided_by);
            external_approval_id = ext.approval_id;
        }
        let marked = if !manage_status {
            None
        } else {
            self.wait_serving(tenant, node).await?;
            self.mark_updating(tenant, node, REASON_MIGRATION).await
        };
        // D2-5 / W-3a-m: record a durable open-outcome intent row before the engine runs `up`,
        // for both publish runs and direct `applyDatabaseMigration` runs. Resolved once the
        // outcome is known (committed row written, or rolled back for sure); stays as a fence if
        // the server stops or the store write fails after `up` committed.
        if !run.dry_run {
            let intent = MigrationRow {
                id: Uuid::now_v7(),
                tenant_id: tenant,
                node_id: node,
                name: run.name.clone(),
                checksum: sum,
                up_sql: run.up.clone(),
                data_classes: serde_json::to_value(&run.data_classes).unwrap_or_else(|_| json!({})),
                status: MigrationStatus::Failed,
                error: Some(RUN_STARTED.into()),
                restore_point_id: pre_restore_point,
                actor: ctx.actor,
                at,
            };
            let id = intent.id;
            if let Err(e) = d
                .store
                .record_migration(
                    ctx,
                    MigrationRecord {
                        row: intent,
                        event: None,
                        take: None,
                    },
                    &*d.approvals,
                )
                .await
            {
                if manage_status {
                    self.unmark(tenant, node, marked).await;
                }
                return Err(e);
            }
            trace.intent = Some(id);
        }
        let take = run.approval.as_ref().map(|u| (u.id, u.take.clone()));
        let ran = self
            .run_engine(
                run,
                engine,
                take,
                pre_restore_point,
                decided_secrets(
                    &run.ctx.actor,
                    run.author_confirms,
                    &run.data_classes,
                    &decided,
                    decider,
                ),
                &mut trace.touched,
            )
            .await;
        let (ran, restore_point_id, before, after) = match ran {
            Ok(v) => v,
            Err(e) => {
                // Nothing ran, or the engine rolled back for sure: the intent goes (Kimi W-3a-m
                // re-check 3, 11). An open outcome keeps it.
                if trace.touched != EngineTouch::Maybe {
                    self.resolve_intent(tenant, node, trace).await;
                }
                if manage_status {
                    self.unmark(tenant, node, marked).await;
                }
                return Err(e);
            }
        };
        let (new_cols, reset_cols) = touched(&before, &after);
        let event = match ran.status {
            MigrationStatus::Applied => Some((
                EventType::DatabaseMigrationApplied,
                json!({
                    "migration_id": Uuid::nil(),
                    "name": run.name,
                    "checksum": hex(&sum),
                    "restore_point_id": restore_point_id,
                    "approval_id": run.approval.as_ref().map(|u| u.id).or(external_approval_id),
                    "new_columns": new_cols.len(),
                    "reset_columns": reset_cols.len(),
                }),
            )),
            MigrationStatus::Failed if !run.dry_run => Some((
                EventType::DatabaseMigrationFailed,
                json!({
                    "migration_id": Uuid::nil(),
                    "name": run.name,
                    "checksum": hex(&sum),
                    "sqlstate": ran.sqlstate,
                    "statement_index": null,
                }),
            )),
            _ => None,
        };
        let row = MigrationRow {
            id: Uuid::now_v7(),
            tenant_id: tenant,
            node_id: node,
            name: run.name.clone(),
            checksum: sum,
            up_sql: run.up.clone(),
            data_classes: serde_json::to_value(&run.data_classes).unwrap_or_else(|_| json!({})),
            status: ran.status,
            error: ran.error.clone(),
            restore_point_id,
            actor: ctx.actor,
            at,
        };
        let event = event.map(|(e, mut data)| {
            data["migration_id"] = json!(row.id);
            (e, data)
        });
        // The approval was taken before the engine run (see `run_engine`).
        let record = MigrationRecord {
            row,
            event,
            take: None,
        };
        let mut recorded = d
            .store
            .record_migration(ctx, record.clone(), &*d.approvals)
            .await;
        // A committed `up` without its row would run again (Kimi W-3a-m, 2): try the row
        // again, and take a row that a lost acknowledgement wrote already.
        if ran.status == MigrationStatus::Applied {
            for _ in 0..2 {
                if recorded.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                if let Ok(Some(done)) = d.store.applied_migration(tenant, node, &run.name).await
                    && done.checksum == sum
                {
                    trace.recorded = Some(done.id);
                    self.resolve_intent(tenant, node, trace).await;
                    if manage_status {
                        self.unmark(tenant, node, marked).await;
                    }
                    return replay(&done, sum);
                }
                recorded = d
                    .store
                    .record_migration(ctx, record.clone(), &*d.approvals)
                    .await;
            }
        }
        let (row, entry) = match recorded {
            Ok(v) => v,
            Err(e) => {
                if trace.touched == EngineTouch::Maybe {
                    // The last write may have committed although it answered with an error: the
                    // caller undoes this row with its restore (Kimi W-3a-m re-checks 2 and 3).
                    trace.recorded = Some(record.row.id);
                } else {
                    // A sure rollback: nothing changed, the intent goes (re-check 3, 11).
                    self.resolve_intent(tenant, node, trace).await;
                }
                if ran.status == MigrationStatus::Applied {
                    // The schema changed, but its row is missing: say so loudly. The approval
                    // is spent already, so an agent cannot run `up` again with it; a person
                    // looks at it (backlog D2-5).
                    tracing::error!(
                        %tenant,
                        %node,
                        error = %crate::providers::store::error_text(&e),
                        "a migration was applied, but its row could not be written"
                    );
                }
                *lens_pending_out |= ran.lens_pending;
                if manage_status {
                    self.unmark(tenant, node, marked).await;
                }
                return Err(e);
            }
        };
        trace.recorded = Some(row.id);
        // The outcome is known (applied, or rolled back for sure): the intent is resolved.
        if ran.status == MigrationStatus::Applied || trace.touched == EngineTouch::Clean {
            self.resolve_intent(tenant, node, trace).await;
        }
        // The classes before the database serves again (Kimi review D-2, 3): queries wait
        // while it is `updating`, so no reader sees a decided column with its unconfirmed class
        // in between.
        if ran.status == MigrationStatus::Applied {
            let mine: HashSet<ColumnRef> = new_cols.iter().chain(&reset_cols).cloned().collect();
            self.migration_classes(run, &mine, decided, decider).await;
        }
        if ran.lens_pending {
            *lens_pending_out = true;
            if manage_status {
                self.mark_updating(tenant, node, REASON_LENS_REBUILD).await;
            }
        } else if manage_status {
            self.unmark(tenant, node, marked).await;
        }
        if let Some(p) = ran.problem {
            return Err(p);
        }
        let new_columns = if run.dry_run {
            ran.dry_columns
        } else {
            let rows = d.columns.list(tenant, node).await.unwrap_or_default();
            rows.iter()
                .filter(|r| r.is_live() && new_cols.contains(&r.column))
                .map(column_view)
                .collect()
        };
        let change = match &entry {
            Some(e) => ChangeInfo {
                seq: Some(e.seq),
                actor: e.actor,
                at: e.at,
            },
            None => ChangeInfo {
                seq: None,
                actor: row.actor,
                at: row.at,
            },
        };
        Ok(Written {
            value: MigrationView {
                closed_to_public: ran.closed_to_public,
                ..MigrationView::of(&row, new_columns)
            },
            change,
        })
    }

    /// The restore point, the take of the approval and the engine run (steps 8 and 9). Returns
    /// what ran, the restore point and the column rows before and after the run.
    ///
    /// The approval is taken (marked `used`) after the restore point and before the engine
    /// runs `up`, in a store transaction of its own (Kimi review D-2, 1): one approval gives at
    /// most one run of `up`, also when the server stops, or the store fails, between the
    /// engine's commit and the migration row. A take that fails runs nothing.
    async fn run_engine(
        &self,
        run: &MigrationRun<'_>,
        engine: &dyn DatabaseEngine,
        take: Option<(Uuid, Take)>,
        pre_restore_point: Option<Uuid>,
        secrets: Vec<(ColumnRef, UserId)>,
        touched: &mut EngineTouch,
    ) -> Result<(Ran, Option<Uuid>, Vec<ColumnRow>, Vec<ColumnRow>)> {
        let d = self.deps();
        let (ctx, db) = (run.ctx, &run.db);
        let (tenant, node) = (db.tenant_id, db.node_id);
        let restore_point_id = if run.dry_run {
            None
        } else if let Some(id) = pre_restore_point {
            Some(id)
        } else {
            let mark = engine
                .create_restore_point(&db.database_ref())
                .await
                .map_err(crate::databases::backups::snapshot_error)?;
            Some(
                d.store
                    .insert_restore_point(ctx, node, RESTORE_POINT_REASON, &mark)
                    .await?,
            )
        };
        let before = d.columns.list(tenant, node).await?;
        let key = d.queries.keys.engine_key(tenant, db.key_node_id).await?;
        let mut sync = crate::privacy::postgres::strict_sync(self, tenant, node, db.engine).await?;
        sync.running(&run.up);
        if !run.dry_run
            && !secrets.is_empty()
            && let Some(typed) = d.typed.get(tenant, node).await?
        {
            sync.deciding(DecidedSecrets {
                columns: secrets,
                version: typed.desired_version,
            });
        }
        if let Some((id, _)) = &take {
            // Again: the wait and the restore point take a while (card A2W). Only an agent has an
            // approval; it was asked for on real data, where the migration needs `manage`.
            query::agent_statements::access_now(self, ctx, db, Role::Manage, "").await?;
            self.require_approver(tenant, node, *id).await?;
        }
        if ctx.actor.is_agent()
            && !matches!(
                db.branch_data,
                Some(DataCopy::Masked | DataCopy::SchemaOnly)
            )
        {
            self.check_agent_secrets(db, &run.up).await?;
        }
        if let Some((id, take)) = &take {
            let at = micros(crate::now());
            d.approvals.take(tenant, node, *id, take, at).await?;
        }
        let request = MigrationRequest {
            up: run.up.clone(),
            timeout: Duration::from_millis(d.settings.statement_timeout_ms),
            dry_run: run.dry_run,
        };
        let ok_status = if run.dry_run {
            MigrationStatus::DryRun
        } else {
            MigrationStatus::Applied
        };
        let mut ran = Ran {
            status: ok_status,
            error: None,
            problem: None,
            sqlstate: None,
            lens_pending: false,
            dry_columns: Vec::new(),
            closed_to_public: Vec::new(),
        };
        let (applied, lens_pending) = self
            .apply_with_lens_mark(engine, db, &key, &request, &sync)
            .await?;
        *touched = match &applied {
            Err(EngineError::MigrationFailed(inner)) if rolled_back_by_engine(inner) => {
                EngineTouch::Clean
            }
            _ => EngineTouch::Maybe,
        };
        ran.lens_pending = lens_pending;
        match applied {
            Ok(outcome) => {
                ran.closed_to_public = outcome.closed_to_public;
                if run.dry_run {
                    let had: HashSet<&ColumnRef> = before
                        .iter()
                        .filter(|r| r.is_live())
                        .map(|r| &r.column)
                        .collect();
                    ran.dry_columns = live_columns(&outcome.catalog, user_schema(db.engine))
                        .iter()
                        .filter(|l| !had.contains(&l.column))
                        .map(dry_column)
                        .collect();
                }
            }
            // `up` is committed (or a dry run rolled back).
            Err(EngineError::CatalogSync(_)) => {}
            Err(EngineError::MigrationFailed(inner)) => {
                let copy = copy_engine_error(&inner);
                let sanitized = query::engine_problem(copy, false).to_api();
                ran.status = MigrationStatus::Failed;
                ran.sqlstate = sanitized.sqlstate.clone();
                ran.error = Some(if rolled_back_by_engine(&inner) {
                    stored_error(&sanitized)
                } else {
                    format!("{OUTCOME_UNKNOWN}: {}", stored_error(&sanitized))
                });
                ran.problem = Some(failed_answer(query::engine_problem(
                    *inner,
                    run.engine_text,
                )));
            }
            // Nothing ran (the engine paused the database).
            Err(EngineError::NotReady) => return Err(query::not_ready_error().into()),
            Err(e) => {
                tracing::warn!(%tenant, %node, error = %e, "a migration did not run");
                return Err(Error::Internal(
                    "the database engine could not run the migration".into(),
                ));
            }
        }
        // For the sweeper of a server of the previous release, which reads only this text.
        if ran.lens_pending {
            ran.error = Some(with_lens_pending(ran.error.as_deref()));
        }
        if let Err(e) = sync.columns().finish().await {
            tracing::warn!(
                %tenant,
                %node,
                error = %crate::providers::store::error_text(&e),
                "the masking rules were not told of the migration's classes"
            );
        }
        let after = d.columns.list(tenant, node).await?;
        Ok((ran, restore_point_id, before, after))
    }

    /// Runs `apply_migration` with the durable mark of the masking views (`databases.lens_pending`):
    /// set before the engine drops the views, taken back only when they are built again. So a
    /// server that dies in between, or a rebuild that fails, leaves a mark that
    /// [`Self::sweep_lens_rebuilds`] of any server heals. A run that left the views dropped gets one
    /// more try here (also after a failed `up`: the engine reports only that failure, Kimi review
    /// D-2, 4). Returns the engine's answer, and whether the views still wait for the sweeper.
    ///
    /// The caller holds the migration lock. An error of the store before the run: nothing ran.
    pub(super) async fn apply_with_lens_mark(
        &self,
        engine: &dyn DatabaseEngine,
        db: &DatabaseRow,
        key: &ruum_dbengine::PseudonymKey,
        request: &MigrationRequest,
        sync: &dyn CatalogSync,
    ) -> Result<(
        std::result::Result<ruum_dbengine::MigrationOutcome, EngineError>,
        bool,
    )> {
        let store = &self.deps().store;
        let (tenant, node) = (db.tenant_id, db.node_id);
        let new_mark = store.set_database_lens_pending(tenant, node, true).await?;
        let applied = engine
            .apply_migration(&db.database_ref(), key, request, sync)
            .await;
        let built = match &applied {
            Ok(_) => true,
            // The engine paused the database before it changed anything: the views are as before.
            Err(EngineError::NotReady) => new_mark,
            Err(first) => match engine.sync_lens(&db.database_ref(), key, sync).await {
                Ok(_) => true,
                Err(e) => {
                    tracing::warn!(
                        %tenant,
                        %node,
                        first = %first,
                        error = %e,
                        "the lens was not rebuilt after a schema change; the sweeper tries again"
                    );
                    false
                }
            },
        };
        if !built {
            return Ok((applied, true));
        }
        let cleared = store.set_database_lens_pending(tenant, node, false).await;
        if let Err(e) = &cleared {
            tracing::warn!(
                %tenant,
                %node,
                error = %crate::providers::store::error_text(e),
                "the mark of a rebuilt lens was not cleared; the sweeper clears it"
            );
        }
        Ok((applied, cleared.is_err()))
    }

    /// The classes of an applied migration (step 11 of the module docs). Failures are logged:
    /// the columns stay unconfirmed, so `personal`.
    async fn migration_classes(
        &self,
        run: &MigrationRun<'_>,
        mine: &HashSet<ColumnRef>,
        decided: Vec<(ColumnRef, DataClass)>,
        decider: Option<UserId>,
    ) {
        let d = self.deps();
        let (tenant, node) = (run.db.tenant_id, run.db.node_id);
        let live: HashSet<ColumnRef> = match d.columns.list(tenant, node).await {
            Ok(rows) => rows
                .into_iter()
                .filter(|r| r.is_live())
                .map(|r| r.column)
                .collect(),
            Err(e) => {
                tracing::warn!(%tenant, %node, error = %crate::providers::store::error_text(&e), "the classes of a migration: no column rows");
                return;
            }
        };
        let mut author: Vec<(ColumnRef, DataClass)> = run
            .data_classes
            .iter()
            .filter_map(|(k, c)| column_of_key(k).map(|col| (col, *c)))
            .filter(|(col, _)| mine.contains(col) && live.contains(col))
            .collect();
        author.sort_by(|a, b| a.0.cmp(&b.0));
        if !author.is_empty() {
            if run.author_confirms {
                self.confirm_as(run.ctx, node, &author, None).await;
            } else {
                let reason = format!("the author's class in migration {}", run.name);
                let items: Vec<(ColumnRef, DataClass, String)> = author
                    .iter()
                    .map(|(c, k)| (c.clone(), *k, reason.clone()))
                    .collect();
                if let Err(e) = d
                    .columns
                    .suggest(tenant, node, &items, run.ctx.actor, crate::now())
                    .await
                {
                    tracing::warn!(%tenant, %node, error = %crate::providers::store::error_text(&e), "the author's classes of a migration were not stored");
                }
            }
        }
        // DATABASES-3: confirm only columns this migration actually added or reset, never an
        // existing untouched column matched by `IF NOT EXISTS`.
        let decided: Vec<(ColumnRef, DataClass)> = decided
            .into_iter()
            .filter(|(c, _)| live.contains(c) && mine.contains(c))
            .collect();
        if let Some(user) = decider
            && !decided.is_empty()
        {
            let approval_id = run
                .approval
                .as_ref()
                .map(|a| a.id)
                .or_else(|| run.decided.as_ref().and_then(|d| d.approval_id));
            self.confirm_as(&person_ctx(tenant, user), node, &decided, approval_id)
                .await;
        }
    }

    /// Confirms `columns` as the person in `ctx` (card K-1's `confirmColumnClasses`, with its
    /// checks: a user with `manage`).
    async fn confirm_as(
        &self,
        ctx: &Context,
        node: NodeId,
        columns: &[(ColumnRef, DataClass)],
        approval_id: Option<Uuid>,
    ) {
        let req = ConfirmRequest {
            columns: columns
                .iter()
                .map(|(c, k)| ConfirmItem {
                    schema: c.schema.clone(),
                    table: c.table.clone(),
                    column: c.column.clone(),
                    class: *k,
                })
                .collect(),
        };
        // One retry: a failure leaves the columns unconfirmed (`personal`; a decided `secret` is
        // stored already), and the person confirms them again (backlog D2-4).
        let mut last = None;
        for _ in 0..2 {
            match self
                .confirm_columns_locked(ctx, node, req.clone(), approval_id)
                .await
            {
                Ok(_) => return,
                Err(e) => last = Some(e),
            }
        }
        if let Some(e) = last {
            tracing::error!(
                tenant = %ctx.tenant,
                %node,
                error = %crate::providers::store::error_text(&e),
                "the classes of a migration were not confirmed; its secret columns stay secret, the others personal"
            );
        }
    }

    /// Waits until the database serves (`ready` or `degraded`), at most `not_ready_wait`.
    async fn wait_serving(&self, tenant: TenantId, node: NodeId) -> Result<()> {
        let deadline = Instant::now() + self.deps().queries.not_ready_wait;
        loop {
            let typed = self.typed_row(tenant, node).await?;
            match DatabaseStatus::of(&typed, false).state {
                ProviderState::Ready | ProviderState::Degraded => return Ok(()),
                ProviderState::Provisioning | ProviderState::Updating => {}
                ProviderState::Suspended | ProviderState::Failed | ProviderState::Deleted => {
                    return Err(Error::Api(
                        ApiError::new(ErrorCode::Conflict, "the database does not serve")
                            .with_hint("see the status of the database (getDatabase)"),
                    ));
                }
            }
            if Instant::now() >= deadline {
                return Err(query::not_ready_error().into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Reports `updating` (reason `reason`) one generation above the stored status. Returns
    /// what to put back, or `None` when nothing was stored (also for a database that does not
    /// serve, for example in the trash: it keeps its status).
    pub(super) async fn mark_updating(
        &self,
        tenant: TenantId,
        node: NodeId,
        reason: &str,
    ) -> Option<Marked> {
        let d = self.deps();
        let row = d.typed.get(tenant, node).await.ok()??;
        if !row.state.serves() {
            return None;
        }
        let status = ProviderStatus {
            node_id: node,
            state: ProviderState::Updating,
            generation: row.generation + 1,
            observed_version_id: row.observed_version,
            reason: Some(reason.to_string()),
            message: None,
            detail: None,
            export: None,
            at: crate::now(),
        };
        match d.typed.report(tenant, &status).await {
            Ok(crate::providers::store::ReportOutcome::Stored) => Some(Marked {
                generation: status.generation,
                state: if row.state == ProviderState::Updating {
                    ProviderState::Ready
                } else {
                    row.state
                },
                reason: if row.state == ProviderState::Updating {
                    None
                } else {
                    row.reason
                },
                message: row.message,
            }),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(%tenant, %node, error = %crate::providers::store::error_text(&e), "could not mark the database updating");
                None
            }
        }
    }

    /// Puts back the status before [`Self::mark_updating`], unless someone reported another one
    /// since. While the masking views wait for a rebuild, the database stays `updating` (reason
    /// `lens_rebuild`) instead. The caller holds the migration lock, so an `updating` of a
    /// migration or a rebuild is its own, also when a manifest change of the same run reported it
    /// again under a newer generation.
    pub(super) async fn unmark(&self, tenant: TenantId, node: NodeId, marked: Option<Marked>) {
        let d = self.deps();
        if d.store.has_lens_pending(tenant, node).await.unwrap_or(true) {
            self.mark_updating(tenant, node, REASON_LENS_REBUILD).await;
            return;
        }
        let Some(m) = marked else { return };
        let Ok(Some(row)) = d.typed.get(tenant, node).await else {
            return;
        };
        let ours = matches!(
            row.reason.as_deref(),
            Some(REASON_MIGRATION | REASON_LENS_REBUILD)
        );
        if row.state != ProviderState::Updating || !(ours || row.generation == m.generation) {
            return;
        }
        let status = ProviderStatus {
            node_id: node,
            state: m.state,
            generation: row.generation + 1,
            observed_version_id: row.observed_version,
            reason: m.reason,
            message: m.message,
            detail: None,
            export: None,
            at: crate::now(),
        };
        self.store_status(tenant, status).await;
    }

    /// Rebuilds the lens of every database whose masking views are unbuilt (`databases.lens_pending`
    /// or a legacy [`LENS_PENDING`] migration row), clears the marks and sets the database `ready`
    /// again. Returns how many databases it rebuilt.
    pub async fn sweep_lens_rebuilds(&self) -> Result<usize> {
        let d = self.deps();
        let mut targets: HashMap<(TenantId, NodeId), Vec<Uuid>> = HashMap::new();
        for (tenant, node) in d.store.database_lens_pending().await? {
            targets.entry((tenant, node)).or_default();
        }
        for (tenant, node, id) in d.store.lens_pending().await? {
            targets.entry((tenant, node)).or_default().push(id);
        }
        let mut n = 0;
        for ((tenant, node), migration_ids) in targets {
            match self.rebuild_lens(tenant, node, &migration_ids).await {
                Ok(true) => n += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!(
                    %tenant,
                    %node,
                    error = %crate::providers::store::error_text(&e),
                    "the lens rebuild after a schema change failed again"
                ),
            }
        }
        Ok(n)
    }

    /// `sync_lens` with the strict sync, then the end of the marks and of `updating`, all under the
    /// migration lock: a schema change that starts next sets its own mark, which this must not
    /// take. False when there was nothing to do: another server was faster, or a schema change runs
    /// now (its mark is set while it runs, and it takes it back itself).
    async fn rebuild_lens(&self, tenant: TenantId, node: NodeId, rows: &[Uuid]) -> Result<bool> {
        let d = self.deps();
        let lock = match d.store.lock_migrations(tenant, node, SWEEP_LOCK_WAIT).await {
            Ok(lock) => lock,
            Err(e) if e.to_api().code == ErrorCode::DatabaseNotReady => return Ok(false),
            Err(e) => return Err(e),
        };
        let done = async {
            if !d.store.has_lens_pending(tenant, node).await? {
                return Ok(false);
            }
            if let Some(row) = d.store.get(tenant, node).await? {
                let engine = d
                    .engines
                    .get(row.engine)
                    .cloned()
                    .ok_or_else(|| engine_not_available(row.engine))?;
                let key = d.queries.keys.engine_key(tenant, row.key_node_id).await?;
                let sync =
                    crate::privacy::postgres::strict_sync(self, tenant, node, row.engine).await?;
                engine
                    .sync_lens(&row.database_ref(), &key, &sync)
                    .await
                    .map_err(|e| Error::Internal(format!("the lens rebuild: {e}")))?;
                sync.columns().finish().await?;
            }
            d.store
                .set_database_lens_pending(tenant, node, false)
                .await?;
            for id in rows {
                d.store.clear_lens_pending(tenant, node, *id).await?;
            }
            if let Some(row) = d.typed.get(tenant, node).await? {
                let ready = Marked {
                    generation: row.generation,
                    state: ProviderState::Ready,
                    reason: None,
                    message: None,
                };
                self.unmark(tenant, node, Some(ready)).await;
            }
            Ok(true)
        }
        .await;
        lock.release().await;
        done
    }
}

/// The stored result of an applied migration of the same name: the same checksum answers it;
/// another checksum is `409 conflict`.
fn replay(done: &MigrationRow, sum: [u8; 32]) -> Result<Written<MigrationView>> {
    if done.checksum != sum {
        return Err(name_taken());
    }
    Ok(Written {
        value: MigrationView::of(done, Vec::new()),
        change: ChangeInfo {
            seq: None,
            actor: done.actor,
            at: done.at,
        },
    })
}

/// Step 4 of the module docs without the statement rules: the name, the size of `up`, the
/// keys of `data_classes`. Returns the classes.
fn check_body(req: &ApplyMigration) -> Result<HashMap<String, DataClass>> {
    if !valid_name(&req.name) {
        return Err(validation(
            "a migration name looks like 0003_add_plant_tags (four digits, _, then lowercase \
             letters, digits and _)",
            "/name",
        ));
    }
    let chars = req.up.chars().count();
    if chars == 0 || chars > MAX_UP_CHARS {
        return Err(validation(
            format!("up has 1 to {MAX_UP_CHARS} characters"),
            "/up",
        ));
    }
    let classes = req.data_classes.clone().unwrap_or_default();
    if classes.len() > MAX_DATA_CLASSES {
        return Err(validation(
            format!("data_classes has at most {MAX_DATA_CLASSES} entries"),
            "/data_classes",
        ));
    }
    for key in classes.keys() {
        if column_of_key(key).is_none() {
            return Err(validation(
                "a key of data_classes is <schema>.<table>.<column>",
                "/data_classes",
            ));
        }
    }
    Ok(classes)
}

/// Runs [`DatabaseService::sweep_lens_rebuilds`] every [`LENS_SWEEP_EVERY`], as a task of the
/// server. One failed round does not stop the task.
pub async fn run_lens_sweeper(service: Arc<DatabaseService>) {
    let mut tick = tokio::time::interval(LENS_SWEEP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let s = service.clone();
        match tokio::spawn(async move { s.sweep_lens_rebuilds().await }).await {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!(databases = n, "lenses rebuilt after migrations"),
            Ok(Err(e)) => tracing::warn!(error = %e, "the lens sweep failed a round"),
            Err(e) => tracing::warn!(error = %e, "the lens sweep round panicked"),
        }
    }
}
