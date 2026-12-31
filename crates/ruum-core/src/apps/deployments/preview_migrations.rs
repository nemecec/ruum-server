//! The migrations of a preview (card W-2d; decision 19, decision 30, 0006-5; `docs/STEP3.md`
//! "Deploy, publish, roll back" and rule 6 of "How an app runs").
//!
//! `migrations` in `app.yaml` maps a database binding to a folder of the archive with files
//! `NNNN_name.sql` (`contracts/manifests/app.schema.json`). A preview runs them, in the order of
//! their names, on **the preview's branch** of that binding (the masked branch that the stage
//! `bindings` made or reused, card B-1d), after the stage `bindings` and before `build`,
//! `image` and `start`. Never on the live database, never on a branch with `full` data.
//!
//! # Before the `202` ([`planned`], [`check_targets`])
//!
//! A direct `422 validation_failed` with `error.details.pointer` (`/migrations/<binding>`), and
//! nothing stored, when: the key names no binding of the manifest; the binding is an API
//! binding, or its role is not `edit`; the binding's target is not a database (after the
//! resolution of card B-1); the folder has no file `NNNN_name.sql`; a `.sql` file of the folder
//! does not follow the name rule of `AppMigrationRun.name` (`^[0-9]{4}_[a-z0-9_]{1,80}$`; stricter
//! than the 100 of `applyDatabaseMigration`), is not UTF-8, is empty or longer than [`MAX_UP_CHARS`]; or its `-- ruum:classes` header does
//! not parse ([`crate::templates::manifest::parse_classes_header`]). Then `details.file` names
//! the file of the archive. Other files of the folder (a README) are left out. At most
//! [`MAX_MIGRATIONS`] migrations per deployment.
//!
//! # The stage `migrations` ([`AppService::migrations_stage`])
//!
//! Per binding, in the order of the keys: the preview's active `database_branch` row of that
//! binding, whose target must be a branch (`branch_of` set) with data `masked` or
//! `schema_only` (fail closed, else `migrations_failed`); the deployer (the actor pair of the
//! deploy; an agent with its user's right intersected with its scope) must hold `edit` on it
//! (`403 permission_denied`, hint `binding_not_allowed`). Then per migration, in name order:
//!
//! - a migration whose name the branch has applied with the same checksum is skipped (a branch
//!   copies the applied migration rows of its source, and a superseding preview of the same
//!   `draft` reuses the branch); with another checksum the stage fails with `409 conflict`,
//!   hint `migration_changed` (never a silent skip);
//! - the statement rules of D-2 ([`rules::check_migration`]) and, unless the deployer is a
//!   person with `manage` on the branch, the catalog-text rule
//!   ([`rules::migration_catalog_text_refusal`]), as `applyDatabaseMigration` checks them:
//!   `422 statement_not_allowed` (or `validation_failed`);
//! - [`DatabaseService::run_migration`] (card D-2's engine path: the migration lock, a restore
//!   point, one transaction, the statement and lock timeouts and the wall-clock limit of the
//!   engine, the catalog sync and the lens views rebuilt after it) with the deployer as the
//!   recorded actor. The header's classes are confirmed when the deployer is a person with
//!   `manage` on the branch and stored as suggestions otherwise, as D-2 does for a branch.
//!   The engine's own error text is never in the stage (`engine_text: false`): the stage
//!   message is shown to everyone with `edit` on the app.
//!
//! A failed migration fails the stage: D-2 rolls that migration back, so the branch keeps the
//! state it had before it (migrations of the same deploy that ran before it stay applied and
//! are skipped by the next preview of the same draft). The stage error is machine-readable:
//! `code` (`migration_failed`, `statement_timeout`, `statement_not_allowed`, `conflict`,
//! `database_not_ready`, ...), `hint` and `details` with `pointer`, `binding`, `migration`,
//! `file` and, for a failed `up`, `sqlstate`.
//!
//! The manifest has no seed data field (`app.schema.json` has none), so nothing runs after the
//! migrations.
//!
//! # Publish
//!
//! At publish (`publishAppDeployment`, card W-3a-m), new migrations run on the live databases
//! ([`AppService::run_live_migrations`]): the databases in the order of their binding names
//! (they are independent), within one database in file name order, under the database's
//! migration lock, after one `before_migration` restore point per database. Already-applied
//! migrations with matching checksums are skipped (`already_applied`); a name applied with
//! another text is refused (`409`, hint `migration_changed`).
//!
//! Before the live switch the publish checks the targets, the checksums, [`MAX_NEW_RUNS`], the
//! statement rules and the right to run the pending ones (`manage` on the live database for a
//! person, the approval's list for an agent). Under each migration lock the pending set is
//! computed again: a name the check did not see is refused (`409`, hint `approval_stale` for an
//! agent, `live_migrations_changed` for a person), and a person's `manage` is checked again.
//!
//! A failed migration, or a failure after the migrations (the live hooks, the release write),
//! restores each live database that the publish changed to its restore point, newest first,
//! as D-4's in-place restore does it (`database.restore_started` with `trigger:
//! publish_failed`, a `before_restore` safety point that keeps the writes the live app made
//! during the publish, `database.restored`, the runs `rolled_back` in the transaction of the
//! outcome). A database is never restored without its safety point: when that point cannot be
//! made, the database keeps the publish's migrations (rows `applied`). The error's
//! `details.rollback` tells per database what happened (`restored`, `kept`, `restore_failed`,
//! `recovering`) with the restore and the safety point; the live deployment does not change.
//!
//! The classes in a header are never confirmed by a publish, whoever presses the button: they
//! are the author's suggestions (design 8.5; card PUBLISH-2, DATABASES-1). An agent's publish
//! confirms what its approval decided. A person's publish confirms what the request names in
//! `classes`, which must cover every column that the pending migrations add, rename or retype
//! ([`AppService::person_classes`]; else `409`, hint `classes_needed`, before anything runs).
//!
//! The meter counts the runs of the databases that finished their batch, also when a later
//! step fails and they are restored; the runs of the failing database are not counted.
//!
//! # Limits
//!
//! At most [`MAX_MIGRATIONS`] migrations per deployment (the bindings that name one folder
//! share its texts, so the planned SQL is never larger than the unpacked archive). Of them, at
//! most [`MAX_NEW_RUNS`] that the branches have not applied, counted before any runs (else
//! `quota_exceeded`, hint `too_many_migrations`, and nothing runs): each run makes a restore
//! point, on Postgres a full copy of the branch. [`MIGRATIONS_BUDGET`] for all of them: the
//! budget is checked before each migration, then the stage fails with `504
//! statement_timeout`, hint `migrations_too_slow`. A migration that starts within the budget
//! runs to the end of D-2's run: its restore point, its `up` (the engine's statement and
//! wall-clock limits), the catalog sync and the lens rebuild. The restore point and the lens
//! rebuild have no deadline of their own in D-2, so the budget is not a hard bound on the
//! stage (backlog row of the review fix of W-2d). The branch (not in the trash, `masked` or
//! `schema_only`) and the deployer's rights are checked again before each migration.
//!
//! # Meters
//!
//! Every migration that ran the engine in this stage (applied or failed; not the skipped ones,
//! and not a name that another run applied with the same text while this one waited for the
//! migration lock) counts one `migrations` run, charged to the deployer.

use super::super::AppService;
use super::super::approvals::{ApprovedMigrations, ClassItem, confirmed_by_publisher};
use super::super::archive::{self, Limits, Unpacked};
use super::super::bindings::{Resolved, ResolvedKind};
use super::super::store::{BindingKind, BindingRow, DeploymentRow, release_run_lost};
use super::normal_archive_path;
use super::runs::RunGuard;
use super::stages::StageError;
use crate::actor::Context;
use crate::authz::{self, Role};
use crate::blobs::{Manifest as BlobManifest, ManifestFormat};
use crate::databases::DatabaseRow;
use crate::databases::access::approvals::{LiveColumns, planned_columns_on};
use crate::databases::migrations::{
    DecidedElsewhere, MigrationRun, PublishAuth, PublishMigration, PublishMigrationStatus,
    PublishOf, PublishRollback, checksum,
};
use crate::databases::query::rules;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::providers::DataCopy;
use crate::usage::{Charged, Meter, UsageEvent};
use futures::TryStreamExt;
use ruum_dbengine::{DataClass, EngineKind};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use uuid::Uuid;

/// The longest `up` of one migration file, in characters (`applyDatabaseMigration`).
pub const MAX_UP_CHARS: usize = crate::databases::migrations::MAX_UP_CHARS;
/// The most migrations of one deployment (all bindings together).
pub const MAX_MIGRATIONS: usize = 500;
/// The most class entries of one migration's header (`applyDatabaseMigration`).
pub const MAX_DATA_CLASSES: usize = crate::databases::migrations::MAX_DATA_CLASSES;
/// The most migrations of one deployment that reach the engine (the ones its branches have not
/// applied), checked before any of them runs. Each run makes a restore point (D-2), on
/// Postgres a full copy of the branch, so this bounds the copies one deployment makes (review
/// of W-2d, Kimi fresh pass 2). Provisional: to be set from a benchmark with the person.
pub const MAX_NEW_RUNS: usize = 50;
/// The time budget of the migrations of one deployment (review of W-2d, Kimi 1). It is checked
/// before each migration: a migration that starts within it runs to the end of D-2's run (the
/// restore point, `up` within the engine's wall-clock limit of ten statement timeouts, the
/// catalog sync and the lens rebuild; the restore point and the lens rebuild have no deadline
/// of their own), so a stage holds its deployment slot this long plus one D-2 run.
pub const MIGRATIONS_BUDGET: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Test seam: a smaller budget for the deployments of one app.
#[cfg(test)]
pub(crate) static TEST_BUDGETS: std::sync::Mutex<Option<HashMap<NodeId, std::time::Duration>>> =
    std::sync::Mutex::new(None);

fn budget_of(app: NodeId) -> std::time::Duration {
    #[cfg(test)]
    if let Some(b) = TEST_BUDGETS
        .lock()
        .ok()
        .and_then(|m| m.as_ref().and_then(|m| m.get(&app).copied()))
    {
        return b;
    }
    let _ = app;
    MIGRATIONS_BUDGET
}

/// One migration of the archive, checked before the `202`.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMigration {
    /// The binding (a key of `migrations`).
    pub binding: String,
    /// The name (the file name without `.sql`), the name of the migration row.
    pub name: String,
    /// The path of the file in the archive.
    pub file: String,
    /// The file's text (shared by the bindings that name the same folder).
    pub up: Arc<str>,
    /// The classes of its `-- ruum:classes` header.
    pub classes: Arc<HashMap<String, DataClass>>,
}

/// The migrations and planned columns of a publish summary ([`AppService::plan_review_migrations`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ReviewMigrationsPlan {
    pub migrations: Vec<Value>,
    pub planned_columns: Vec<Value>,
    pub unconfirmed_columns: usize,
    pub hidden_databases: usize,
    /// Internal fingerprint of all pending migrations (including databases the caller cannot
    /// view), used only for `summary_hash` and never returned to the caller.
    pub fingerprint: Vec<Value>,
}

/// The columns that the migrations of a publish add, rename or retype, each once (the last
/// migration that touches it says how), as `AppApproval.changes.planned_columns` lists them.
#[derive(Default)]
struct ColumnPlan {
    items: Vec<Value>,
    positions: HashMap<(Uuid, String, String, String), usize>,
}

impl ColumnPlan {
    /// `live`: the columns of `db` before this migration ([`planned_columns_on`]).
    fn add(
        &mut self,
        db: &DatabaseRow,
        m: &PlannedMigration,
        live: &mut LiveColumns,
    ) -> Result<()> {
        for col in planned_columns_on(db.engine, &m.up, &m.classes, live)? {
            let item = json!({
                "database_id": db.node_id,
                "schema": col.schema,
                "table": col.table,
                "column": col.column,
                "change": col.change,
                "type": col.data_type,
                "suggested_class": col.suggested_class,
                "current_class": col.current_class,
            });
            let key = (db.node_id.0, col.schema, col.table, col.column);
            match self.positions.get(&key) {
                Some(&at) => self.items[at] = item,
                None => {
                    self.positions.insert(key, self.items.len());
                    self.items.push(item);
                }
            }
        }
        Ok(())
    }
}

/// The `migrations` map of a manifest (empty when missing).
fn migration_map(manifest: &Value) -> BTreeMap<String, String> {
    manifest
        .get("migrations")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// True when the manifest has migrations.
pub fn has_migrations(manifest: &Value) -> bool {
    !migration_map(manifest).is_empty()
}

/// The `422` of a migration problem found before the `202`.
fn invalid(message: impl Into<String>, binding: &str, file: Option<&str>) -> Error {
    let pointer = format!("/migrations/{binding}");
    let mut details = json!({ "stage": "validate", "pointer": pointer, "binding": binding });
    if let Some(f) = file {
        details["file"] = json!(f);
    }
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(pointer)
            .with_details(details),
    )
}

/// The role a binding needs for migrations: `edit` (the app role `app_write`).
const MIGRATION_ROLE: Role = Role::Edit;

/// True when a binding with this role may have migrations. Every check of the role (the
/// manifest, the resolved binding, the granted row) goes through here.
fn allows_migrations(role: Option<Role>) -> bool {
    role == Some(MIGRATION_ROLE)
}

/// The role of a binding spec of the manifest (`view` or `edit`).
fn manifest_role(spec: &Value) -> Option<Role> {
    match spec.get("role").and_then(Value::as_str) {
        Some("view") => Some(Role::View),
        Some("edit") => Some(Role::Edit),
        _ => None,
    }
}

/// The longest part of a migration name after `NNNN_`: the app contract's
/// `AppMigrationRun.name` (`^[0-9]{4}_[a-z0-9_]{1,80}$`), stricter than the 100 of
/// `applyDatabaseMigration` (review of W-2d, 3).
pub const MAX_NAME_SUFFIX: usize = 80;

/// The migration name rule of a deployment (`^[0-9]{4}_[a-z0-9_]{1,80}$`, `AppMigrationRun.name`).
pub(crate) fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 6
        && b.len() <= 5 + MAX_NAME_SUFFIX
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'_'
        && b[5..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The manifest rules of `migrations` that need no lookup: each key names a node binding of
/// the manifest with role `edit`.
fn check_manifest(manifest: &Value) -> Result<()> {
    for binding in migration_map(manifest).keys() {
        let Some(spec) = manifest.pointer(&format!("/bindings/{binding}")) else {
            return Err(invalid(
                format!("migrations names {binding}, which is not a binding of app.yaml"),
                binding,
                None,
            ));
        };
        if spec.get("node").is_none() {
            return Err(invalid(
                format!(
                    "the binding {binding} is not a database binding; migrations run only on a database"
                ),
                binding,
                None,
            ));
        }
        if !allows_migrations(manifest_role(spec)) {
            return Err(invalid(
                format!("migrations need the binding {binding} with role edit"),
                binding,
                None,
            ));
        }
    }
    Ok(())
}

/// The migrations of the archive (see the module docs): the manifest rules, then the files of
/// each folder in name order. A direct `422` for any problem.
///
/// Each folder is read once, and the bindings that name the same folder share its texts
/// ([`Arc`]; review of W-2d, 1): the planned SQL is never larger than the unpacked archive
/// (each entry belongs to one folder, and the archive refuses duplicate names), so the plan's
/// archive limit bounds it. The number of migrations is checked before a folder's texts are
/// copied.
pub(crate) fn planned(unpacked: &Unpacked, manifest: &Value) -> Result<Vec<PlannedMigration>> {
    check_manifest(manifest)?;
    let mut folders: HashMap<String, Vec<FolderFile>> = HashMap::new();
    let mut out = Vec::new();
    for (binding, dir) in migration_map(manifest) {
        let dir = normal_archive_path(&dir);
        if !folders.contains_key(&dir) {
            let files = read_folder(unpacked, &dir, &binding)?;
            folders.insert(dir.clone(), files);
        }
        let files = &folders[&dir];
        if out.len() + files.len() > MAX_MIGRATIONS {
            return Err(invalid(
                format!("a deployment has at most {MAX_MIGRATIONS} migrations"),
                &binding,
                None,
            ));
        }
        for f in files {
            out.push(PlannedMigration {
                binding: binding.clone(),
                name: f.name.clone(),
                file: f.file.clone(),
                up: f.up.clone(),
                classes: f.classes.clone(),
            });
        }
    }
    Ok(out)
}

/// One checked migration file of a folder.
struct FolderFile {
    name: String,
    file: String,
    up: Arc<str>,
    classes: Arc<HashMap<String, DataClass>>,
}

/// The migration files directly in `dir`, checked, in name order (`binding`: for the `422`).
fn read_folder(unpacked: &Unpacked, dir: &str, binding: &str) -> Result<Vec<FolderFile>> {
    let mut files: Vec<(&str, &[u8])> = unpacked
        .entries
        .iter()
        .map(|e| (e.name.as_str(), &e.data[..]))
        .filter(|(name, _)| {
            let parent = name.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
            parent == dir && name.ends_with(".sql")
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    if files.is_empty() {
        return Err(invalid(
            format!("the folder {dir:?} of migrations.{binding} has no file NNNN_name.sql"),
            binding,
            None,
        ));
    }
    if files.len() > MAX_MIGRATIONS {
        return Err(invalid(
            format!("a deployment has at most {MAX_MIGRATIONS} migrations"),
            binding,
            None,
        ));
    }
    let mut out = Vec::with_capacity(files.len());
    for (path, data) in files {
        let file = path.rsplit_once('/').map(|(_, f)| f).unwrap_or(path);
        let name = file.strip_suffix(".sql").unwrap_or(file);
        if !valid_name(name) {
            return Err(invalid(
                format!(
                    "a migration file is named like 0003_add_plant_tags.sql (four digits, _, then \
                     1 to {MAX_NAME_SUFFIX} lowercase letters, digits and _)"
                ),
                binding,
                Some(path),
            ));
        }
        let Ok(up) = std::str::from_utf8(data) else {
            return Err(invalid(
                "a migration file is not UTF-8 text",
                binding,
                Some(path),
            ));
        };
        let chars = up.chars().count();
        if up.trim().is_empty() || chars > MAX_UP_CHARS {
            return Err(invalid(
                format!("a migration file has 1 to {MAX_UP_CHARS} characters"),
                binding,
                Some(path),
            ));
        }
        let header = crate::templates::manifest::parse_classes_header(up).map_err(|e| {
            invalid(
                format!("the -- ruum:classes header of a migration file: {e}"),
                binding,
                Some(path),
            )
        })?;
        if header.len() > MAX_DATA_CLASSES {
            return Err(invalid(
                format!("the -- ruum:classes header has at most {MAX_DATA_CLASSES} entries"),
                binding,
                Some(path),
            ));
        }
        let mut classes = HashMap::new();
        for (k, v) in header {
            let class: DataClass = serde_json::from_value(Value::String(v)).map_err(|_| {
                invalid(
                    "the -- ruum:classes header names a class that is not normal, personal or secret",
                    binding,
                    Some(path),
                )
            })?;
            classes.insert(k, class);
        }
        out.push(FolderFile {
            name: name.to_string(),
            file: path.to_string(),
            up: Arc::from(up),
            classes: Arc::new(classes),
        });
    }
    Ok(out)
}

/// After the resolution of the bindings (before the `202`): the target of every binding with
/// migrations is a database (card B-1d), with role `edit` after the preview cap.
pub(crate) fn check_targets(manifest: &Value, resolved: &[Resolved]) -> Result<()> {
    for binding in migration_map(manifest).keys() {
        let ok = resolved.iter().any(|r| {
            r.name == *binding && r.kind == ResolvedKind::Database && allows_migrations(r.role)
        });
        if !ok {
            return Err(invalid(
                format!(
                    "migrations run only on a database binding with role edit; {binding} is not one"
                ),
                binding,
                None,
            ));
        }
    }
    Ok(())
}

/// Converts a migration [`StageError`] into an [`Error::Api`] for synchronous live publishes,
/// preserving `code`, `hint`, `sqlstate`, `retry_after`, and `"stage"`/`"reason"` in `details`.
pub(super) fn stage_to_api(e: StageError, retry_after: Option<u64>) -> Error {
    let mut details = e.details;
    if let Some(obj) = details.as_object_mut() {
        obj.insert("stage".into(), json!(e.stage));
        obj.insert("reason".into(), json!(e.reason));
    }
    let sqlstate = details
        .get("sqlstate")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut api = ApiError::new(e.code, e.message);
    api.hint = e.hint;
    api.sqlstate = sqlstate;
    api.details = Some(Box::new(details));
    api.retry_after = retry_after;
    Error::Api(api)
}

/// The plan and the preflight check pending SQL against the live database's classes.
async fn check_live_migration(
    databases: &crate::databases::DatabaseService,
    ctx: &Context,
    live_db: &DatabaseRow,
    m: &PlannedMigration,
    allow_catalog_text: bool,
    label: &str,
) -> Result<()> {
    check_statement_rules(m, live_db.engine, allow_catalog_text, label)
        .await
        .map_err(|e| stage_to_api(e, None))?;
    if ctx.actor.is_agent() {
        databases
            .check_agent_secrets(live_db, &m.up)
            .await
            .map_err(|e| stage_to_api(run_failed(m, &e), None))?;
    }
    Ok(())
}

/// Validates a planned migration's SQL statements (and catalog-text rule when `!allow_catalog_text`).
async fn check_statement_rules(
    m: &PlannedMigration,
    engine: EngineKind,
    allow_catalog_text: bool,
    context: &str,
) -> std::result::Result<(), StageError> {
    let up = Arc::clone(&m.up);
    let checked = tokio::task::spawn_blocking(move || {
        rules::check_migration(engine, &up)?;
        if !allow_catalog_text
            && let Some(refusal) = rules::migration_catalog_text_refusal(engine, &up)
        {
            return Err(refusal);
        }
        Ok(())
    })
    .await
    .map_err(|e| {
        tracing::warn!(error = %e, "the statement check of a {context} stopped");
        target_failed(&m.binding)
    })?;
    if let Err((n, r)) = checked {
        return Err(refused(m, n, r));
    }
    Ok(())
}

/// At most this many archive rereads of publishes and approval requests
/// ([`AppService::deployment_migrations`]) run at the same time in one process, and at most
/// [`ARCHIVE_READS_PER_TENANT`] of one tenant; a read waits at most [`ARCHIVE_READ_WAIT`] for a
/// slot, then gets `503` (Kimi W-3a-m, 6). Provisional, to be set from a benchmark with the person.
pub const ARCHIVE_READS: usize = 4;
/// See [`ARCHIVE_READS`].
pub const ARCHIVE_READS_PER_TENANT: usize = 2;
/// See [`ARCHIVE_READS`].
pub const ARCHIVE_READ_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// The slots of the publish summaries (`getAppDeploymentChanges`, backlog S-107), apart from
/// [`ARCHIVE_READS`]: somebody who only looks never takes the slot of a publish. A summary also
/// waits for the slot of its tenant, up to [`ARCHIVE_READ_WAIT`]. Provisional as well.
pub const SUMMARY_ARCHIVE_READS: usize = 2;
/// See [`SUMMARY_ARCHIVE_READS`].
pub const SUMMARY_ARCHIVE_READS_PER_TENANT: usize = 1;

/// For whom an archive is read again: each has slots of its own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ArchiveUse {
    /// A publish, or the approval request of an agent.
    Publish,
    /// The summary of a publish.
    Summary,
}

struct ArchiveSlots {
    process: Arc<tokio::sync::Semaphore>,
    per_tenant: usize,
    /// Whether a read waits for the slot of its tenant, or gets `503` at once.
    waits_for_tenant: bool,
    tenants: std::sync::Mutex<HashMap<TenantId, Arc<tokio::sync::Semaphore>>>,
}

impl ArchiveSlots {
    fn new(process: usize, per_tenant: usize, waits_for_tenant: bool) -> Self {
        Self {
            process: Arc::new(tokio::sync::Semaphore::new(process)),
            per_tenant,
            waits_for_tenant,
            tenants: Default::default(),
        }
    }
}

static PUBLISH_SLOTS: std::sync::LazyLock<ArchiveSlots> =
    std::sync::LazyLock::new(|| ArchiveSlots::new(ARCHIVE_READS, ARCHIVE_READS_PER_TENANT, false));
static SUMMARY_SLOTS: std::sync::LazyLock<ArchiveSlots> = std::sync::LazyLock::new(|| {
    ArchiveSlots::new(
        SUMMARY_ARCHIVE_READS,
        SUMMARY_ARCHIVE_READS_PER_TENANT,
        true,
    )
});

/// The slots of one tenant while somebody uses or waits for them: the last one that lets go
/// removes them from the map, also when its request was dropped while it waited.
struct TenantSlots {
    of: &'static ArchiveSlots,
    tenant: TenantId,
    slots: Option<Arc<tokio::sync::Semaphore>>,
}

impl Drop for TenantSlots {
    fn drop(&mut self) {
        if let Ok(mut t) = self.of.tenants.lock() {
            self.slots = None;
            if t.get(&self.tenant)
                .is_some_and(|s| Arc::strong_count(s) == 1)
            {
                t.remove(&self.tenant);
            }
        }
    }
}

/// A slot of [`ARCHIVE_READS`] or [`SUMMARY_ARCHIVE_READS`], given back on drop.
pub(crate) struct ArchiveRead {
    // Dropped in this order: the permits hold the semaphore that `_tenant` counts.
    _process_permit: tokio::sync::OwnedSemaphorePermit,
    _tenant_permit: tokio::sync::OwnedSemaphorePermit,
    _tenant: TenantSlots,
}

impl ArchiveRead {
    pub(crate) async fn take(tenant: TenantId, for_: ArchiveUse) -> Result<Self> {
        let of: &'static ArchiveSlots = match for_ {
            ArchiveUse::Publish => &PUBLISH_SLOTS,
            ArchiveUse::Summary => &SUMMARY_SLOTS,
        };
        let busy = || {
            let mut e = ApiError::new(
                ErrorCode::Unavailable,
                "too many deployment archives are being read now; try again",
            );
            e.retry_after = Some(5);
            Error::Api(e)
        };
        let slots = of
            .tenants
            .lock()
            .map_err(|_| Error::Internal("archive read slots poisoned".into()))?
            .entry(tenant)
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(of.per_tenant)))
            .clone();
        let of_tenant = TenantSlots {
            of,
            tenant,
            slots: Some(slots.clone()),
        };
        let until = tokio::time::Instant::now() + ARCHIVE_READ_WAIT;
        let tenant_permit = if of.waits_for_tenant {
            match tokio::time::timeout_at(until, slots.acquire_owned()).await {
                Ok(Ok(p)) => p,
                _ => return Err(busy()),
            }
        } else {
            slots.try_acquire_owned().map_err(|_| busy())?
        };
        match tokio::time::timeout_at(until, of.process.clone().acquire_owned()).await {
            Ok(Ok(process_permit)) => Ok(Self {
                _process_permit: process_permit,
                _tenant_permit: tenant_permit,
                _tenant: of_tenant,
            }),
            _ => Err(busy()),
        }
    }
}

/// The pending migration names per live database that a publish's preflight checked.
pub(super) type LivePending = HashMap<NodeId, std::collections::HashSet<String>>;

/// Adds `details.rollback` (one entry per live database that the failed publish had changed,
/// [`crate::databases::migrations::PublishRestore::details`]) to the error of a failed publish (card W-3a-m, review 3): a
/// client sees whether the live databases were restored, and where writes made during the
/// publish are kept (the safety point), or that a database keeps the publish's migrations.
pub(super) fn with_rollback(err: Error, report: Vec<Value>) -> Error {
    if report.is_empty() {
        return err;
    }
    let mut api = match err {
        Error::Api(a) => a,
        other => {
            let rollback = Value::Array(report.clone());
            tracing::error!(%rollback, error = %other,
                "a failed publish restored live databases after an internal error");
            other.to_api()
        }
    };
    let mut details = api.details.map(|d| *d).unwrap_or_else(|| json!({}));
    if let Some(obj) = details.as_object_mut() {
        obj.insert("rollback".into(), Value::Array(report));
    }
    api.details = Some(Box::new(details));
    Error::Api(api)
}

/// Result of applying a publish deployment's migrations on its live databases.
#[derive(Clone, Debug, Default)]
pub(super) struct LiveMigrationsRun {
    /// `AppMigrationRun` entries for `DeploymentRow.migrations`.
    pub runs: Vec<Value>,
    /// Number of migrations newly executed on live databases (for `app.deployed`).
    pub applied_count: usize,
}

/// A failed stage `migrations` with the details of the migration (or the binding).
fn stage_error(
    reason: &'static str,
    code: ErrorCode,
    hint: Option<String>,
    message: impl Into<String>,
    binding: &str,
    m: Option<&PlannedMigration>,
) -> StageError {
    let mut e = StageError::new("migrations", reason, message);
    e.code = code;
    e.hint = hint;
    let mut details = json!({ "pointer": format!("/migrations/{binding}"), "binding": binding });
    if let Some(m) = m {
        details["migration"] = json!(m.name);
        details["file"] = json!(m.file);
    }
    e.details = details;
    e
}

/// The failure of the stage before any migration ran (fail closed, no detail of the cause).
fn target_failed(binding: &str) -> StageError {
    stage_error(
        "migrations_failed",
        ErrorCode::Internal,
        None,
        "the database branch of this preview could not be found for its migrations",
        binding,
        None,
    )
}

/// A refusal of the statement rules as a stage error.
fn refused(m: &PlannedMigration, n: usize, r: rules::Refusal) -> StageError {
    let message = if n == 0 {
        format!("migration {}: {}", m.name, r.message)
    } else {
        format!("migration {}, statement {n}: {}", m.name, r.message)
    };
    stage_error(
        "migration_refused",
        r.code.error_code(),
        r.hint,
        message,
        &m.binding,
        Some(m),
    )
}

/// The error of `run_migration` as a stage error. Its messages hold the SQLSTATE and D-2's
/// fixed text (the run asked for no engine text), never a value.
pub(super) fn run_failed(m: &PlannedMigration, err: &Error) -> StageError {
    match err {
        Error::Api(a) => {
            let (reason, hint) = match a.code {
                ErrorCode::MigrationFailed => ("migration_failed", Some("migration_failed".into())),
                ErrorCode::StatementTimeout => {
                    ("migration_timed_out", Some("migration_failed".into()))
                }
                // D-2's other conflicts (the database does not serve: trashed, failed); a
                // name taken with another `up` is told apart by the caller.
                ErrorCode::Conflict => ("migrations_failed", a.hint.clone()),
                ErrorCode::StatementNotAllowed
                | ErrorCode::ClassReadRequired
                | ErrorCode::ValidationFailed => ("migration_refused", a.hint.clone()),
                _ => ("migrations_failed", a.hint.clone()),
            };
            let mut e = stage_error(
                reason,
                a.code,
                hint,
                format!("migration {}: {}", m.name, a.message),
                &m.binding,
                Some(m),
            );
            if let Some(s) = &a.sqlstate {
                e.details["sqlstate"] = json!(s);
            }
            e
        }
        other => {
            tracing::warn!(error = %other, migration = %m.name, "a migration did not run");
            stage_error(
                "migrations_failed",
                ErrorCode::Internal,
                None,
                format!("migration {} could not run", m.name),
                &m.binding,
                Some(m),
            )
        }
    }
}

/// The stage error of a migration whose name the branch applied with another text.
fn changed(m: &PlannedMigration) -> StageError {
    stage_error(
        "migration_changed",
        ErrorCode::Conflict,
        Some("migration_changed".into()),
        changed_message(m),
        &m.binding,
        Some(m),
    )
}

/// The stage error when the migrations of one deployment ran longer than their budget
/// ([`MIGRATIONS_BUDGET`]); the rest did not run.
fn over_budget(m: &PlannedMigration, budget: std::time::Duration, of: &str) -> StageError {
    stage_error(
        "migrations_timed_out",
        ErrorCode::StatementTimeout,
        Some("migrations_too_slow".into()),
        format!(
            "the migrations of {of} ran longer than {} s in all; migration {} and the ones \
             after it did not run",
            budget.as_secs(),
            m.name
        ),
        &m.binding,
        Some(m),
    )
}

/// The stage error when a deployment has more new migrations than [`MAX_NEW_RUNS`].
fn too_many(m: &PlannedMigration) -> StageError {
    stage_error(
        "too_many_migrations",
        ErrorCode::QuotaExceeded,
        Some("too_many_migrations".into()),
        format!(
            "this preview has more than {MAX_NEW_RUNS} migrations that its database branch has \
             not applied; none ran: deploy fewer new migrations at a time"
        ),
        &m.binding,
        Some(m),
    )
}

/// True when `run_migration` ran the engine: a real run writes a journal entry; D-2's answer
/// for a name that the database applied with the same text has none (`change.seq` is `None`).
pub(super) fn ran_the_engine(
    written: &crate::journal::Written<crate::databases::migrations::MigrationView>,
) -> bool {
    written.change.seq.is_some()
}

fn changed_message(m: &PlannedMigration) -> String {
    format!(
        "migration {} was changed after this preview's database branch applied it; a migration \
         that ran never changes: put the change in a new migration file, or deploy without the \
         draft label to get a new branch",
        m.name
    )
}

impl AppService {
    /// The stage `migrations` of a preview (see the module docs). `granted`: the rows that the
    /// stage `bindings` wrote for `deployment`.
    pub(crate) async fn migrations_stage(
        &self,
        ctx: &Context,
        app: NodeId,
        deployment: Uuid,
        planned: &[PlannedMigration],
        granted: &[BindingRow],
    ) -> std::result::Result<(), StageError> {
        let mut ran: i64 = 0;
        let result = self
            .run_preview_migrations(ctx, planned, granted, budget_of(app), &mut ran)
            .await;
        if ran > 0 {
            self.record_migrations_meter(ctx, app, Some(deployment), ran)
                .await;
        }
        result
    }

    async fn record_migrations_meter(
        &self,
        ctx: &Context,
        app: NodeId,
        deployment: Option<Uuid>,
        ran: i64,
    ) {
        match Charged::deployer(ctx.actor) {
            Ok(charged) => {
                let event = UsageEvent {
                    tenant: ctx.tenant,
                    app,
                    deployment,
                    charged,
                    meter: Meter::Migrations,
                    quantity: ran,
                    at: crate::now(),
                };
                if let Err(e) = self.deps.usage.record(event).await {
                    tracing::warn!(tenant = %ctx.tenant, error = %e,
                        "could not record the migrations meter");
                }
            }
            Err(e) => tracing::warn!(tenant = %ctx.tenant, error = %e,
                "the migrations of a deployment have no deployer to charge"),
        }
    }

    /// Reads the archive of `dep` from the blob store, unpacks it on the blocking pool, and
    /// parses its `migrations` folders. Returns `Vec::new()` without touching the blob store
    /// when `manifest` names no `migrations`.
    pub(super) async fn deployment_migrations(
        &self,
        tenant: TenantId,
        dep: &DeploymentRow,
        manifest: &Value,
        for_: ArchiveUse,
    ) -> Result<Vec<PlannedMigration>> {
        if !has_migrations(manifest) {
            return Ok(Vec::new());
        }
        let limits = Limits::of(&self.plan_limits(tenant).await?);
        let size = usize::try_from(dep.archive.size.max(0))
            .map_err(|_| Error::Internal("deployment archive size overflow".into()))?;
        if size as u64 > limits.max_total_bytes {
            return Err(Error::Api(ApiError::new(
                ErrorCode::PayloadTooLarge,
                "the deployment archive exceeds the plan archive limit",
            )));
        }
        // Bounded per tenant and per process (Kimi W-3a-m, 6): an agent that asks for the
        // approval of one publish again and again rereads the archive each time.
        let slot = ArchiveRead::take(tenant, for_).await?;
        let blob_manifest = BlobManifest::decode(ManifestFormat::ChunksV1, &dep.archive.chunks)?;
        let mut stream = std::pin::pin!(crate::blobs::logic::stream_chunks(
            self.deps.blobs.clone(),
            tenant,
            blob_manifest.chunks,
            None,
        ));
        // One buffer of the stored size; more bytes than that fail at once.
        let mut bytes = Vec::with_capacity(size);
        while let Some(c) = stream.try_next().await? {
            if bytes.len() + c.len() > size {
                return Err(Error::Internal(format!(
                    "the archive of deployment {} is longer than its stored size",
                    dep.id
                )));
            }
            bytes.extend_from_slice(&c);
        }
        if bytes.len() != size || *blake3::hash(&bytes).as_bytes() != dep.archive.content_hash {
            return Err(Error::Internal(format!(
                "the archive of deployment {} did not match its stored checksum",
                dep.id
            )));
        }
        let manifest = manifest.clone();
        tokio::task::spawn_blocking(move || {
            // Until the work ends, also when the request that asked for it is gone by then.
            let _slot = slot;
            let unpacked = archive::unpack(&bytes, &limits).map_err(|r| r.into_error())?;
            planned(&unpacked, &manifest)
        })
        .await
        .map_err(|e| Error::Internal(format!("deployment archive unpack task failed: {e}")))?
    }

    /// Plans `changes.migrations`, `changes.planned_columns`, and `changes.unconfirmed_columns`
    /// for an agent's publish approval request (card W-3b).
    ///
    /// Already-applied migrations with matching checksums are excluded from `changes.migrations`
    /// (they will not run). A changed checksum is refused immediately (`409 conflict`, hint
    /// `migration_changed`). Pending migrations have their SQL statement rules (including the
    /// agent catalog-text check) validated here before the approval is stored.
    pub(crate) async fn plan_approval_migrations(
        &self,
        ctx: &Context,
        dep: &DeploymentRow,
        manifest: &Value,
        resolved: &[Resolved],
    ) -> Result<(Vec<Value>, Vec<Value>, usize)> {
        let planned_migs = self
            .deployment_migrations(ctx.tenant, dep, manifest, ArchiveUse::Publish)
            .await?;
        if planned_migs.is_empty() {
            return Ok((Vec::new(), Vec::new(), 0));
        }
        let targets = self
            .live_migration_targets(ctx, &planned_migs, resolved)
            .await
            .map_err(|e| stage_to_api(e, None))?;
        let Some(db_bindings) = self.db() else {
            return Err(stage_to_api(target_failed(&planned_migs[0].binding), None));
        };
        let store = db_bindings.databases.deps().store.clone();
        let mut new_runs = 0usize;
        let mut migrations_json = Vec::new();
        let mut columns = ColumnPlan::default();

        for (live_db, list) in targets {
            let mut live = db_bindings.databases.live_columns(&live_db).await?;
            for m in list {
                let applied = store
                    .applied_migration(ctx.tenant, live_db.node_id, &m.name)
                    .await?;
                if let Some(done) = applied {
                    if done.checksum != checksum(&m.up) {
                        return Err(stage_to_api(changed(m), None));
                    }
                    continue;
                }
                new_runs += 1;
                if new_runs > MAX_NEW_RUNS {
                    return Err(stage_to_api(too_many(m), None));
                }
                check_live_migration(
                    &db_bindings.databases,
                    ctx,
                    &live_db,
                    m,
                    false,
                    "approval migration",
                )
                .await?;
                migrations_json.push(json!({
                    "binding": m.binding,
                    "database_id": live_db.node_id,
                    "name": m.name,
                    "status": "pending",
                }));
                columns.add(&live_db, m, &mut live)?;
            }
        }
        let unconfirmed = columns.items.len();
        Ok((migrations_json, columns.items, unconfirmed))
    }

    /// Plans migrations and planned columns for a caller's publish change summary
    /// (`getAppDeploymentChanges`), respecting the caller's read rights on each target database.
    ///
    /// Databases the caller can `view` contribute their pending migrations and planned columns
    /// (checksum conflicts still return `409 migration_changed`). Databases the caller cannot
    /// `view` are never named or listed: if any migration for such a database is pending (or its
    /// target cannot be verified as already applied), `hidden_databases` is incremented and only
    /// `fingerprint` records the internal pending state for `summary_hash`. `known`: the migrations
    /// of `dep` when the caller has read its archive already; else it is read in a slot of
    /// [`SUMMARY_ARCHIVE_READS`].
    pub(crate) async fn plan_review_migrations(
        &self,
        ctx: &Context,
        dep: &DeploymentRow,
        manifest: &Value,
        recorded_targets: &BTreeMap<String, NodeId>,
        readable_targets: &BTreeMap<String, NodeId>,
        known: Option<&[PlannedMigration]>,
    ) -> Result<ReviewMigrationsPlan> {
        let read;
        let planned_migs = match known {
            Some(m) => m,
            None => {
                read = self
                    .deployment_migrations(ctx.tenant, dep, manifest, ArchiveUse::Summary)
                    .await?;
                &read
            }
        };
        if planned_migs.is_empty() {
            return Ok(ReviewMigrationsPlan::default());
        }
        let Some(db_bindings) = self.db() else {
            return Err(stage_to_api(target_failed(&planned_migs[0].binding), None));
        };
        let store = db_bindings.databases.deps().store.clone();
        let mut by_binding: BTreeMap<&str, Vec<&PlannedMigration>> = BTreeMap::new();
        for m in planned_migs {
            by_binding.entry(m.binding.as_str()).or_default().push(m);
        }
        let mut out = ReviewMigrationsPlan::default();
        let mut columns = ColumnPlan::default();
        let mut new_runs = 0usize;

        for (binding, list) in by_binding {
            let readable = readable_targets.get(binding);
            let target_id = readable.or_else(|| recorded_targets.get(binding)).copied();
            let live_db = match target_id {
                Some(id) => match db_bindings.row(ctx.tenant, id).await? {
                    Some(b) if b.branch_of.is_none() => Some(b),
                    _ => None,
                },
                None => None,
            };

            if readable.is_some()
                && let Some(live_db) = &live_db
            {
                let mut live = db_bindings.databases.live_columns(live_db).await?;
                for m in list {
                    let applied = store
                        .applied_migration(ctx.tenant, live_db.node_id, &m.name)
                        .await?;
                    if let Some(done) = applied {
                        if done.checksum != checksum(&m.up) {
                            return Err(stage_to_api(changed(m), None));
                        }
                        continue;
                    }
                    new_runs += 1;
                    if new_runs > MAX_NEW_RUNS {
                        return Err(stage_to_api(too_many(m), None));
                    }
                    out.migrations.push(json!({
                        "binding": m.binding,
                        "database_id": live_db.node_id,
                        "name": m.name,
                        "status": "pending",
                    }));
                    out.fingerprint.push(json!({
                        "binding": m.binding,
                        "database_id": live_db.node_id,
                        "name": m.name,
                        "checksum": checksum(&m.up),
                    }));
                    columns.add(live_db, m, &mut live)?;
                }
            } else {
                // Caller cannot view this database (or target is unresolved). Never leak database
                // ID, migration names, or column names; record only whether any migration is
                // pending so unchanged already-applied databases do not produce false hidden notes.
                let mut any_pending = false;
                if let Some(live_db) = live_db {
                    for m in list {
                        let applied = store
                            .applied_migration(ctx.tenant, live_db.node_id, &m.name)
                            .await?;
                        if let Some(done) = applied
                            && done.checksum == checksum(&m.up)
                        {
                            continue;
                        }
                        any_pending = true;
                        out.fingerprint.push(json!({
                            "binding": m.binding,
                            "database_id": live_db.node_id,
                            "name": m.name,
                            "checksum": checksum(&m.up),
                        }));
                    }
                } else {
                    any_pending = true;
                    for m in list {
                        out.fingerprint.push(json!({
                            "binding": m.binding,
                            "database_id": Value::Null,
                            "name": m.name,
                            "checksum": checksum(&m.up),
                        }));
                    }
                }
                if any_pending {
                    out.hidden_databases += 1;
                }
            }
        }
        out.unconfirmed_columns = columns.items.len();
        out.planned_columns = columns.items;
        Ok(out)
    }

    /// The classes that the person of `ctx` confirms with their own publish (card PUBLISH-2,
    /// DATABASES-1), checked against the columns that the pending migrations (`allowed`) make or
    /// change. `None` when the request has no `classes`, or nothing to confirm: then the classes
    /// of the migrations' headers stay suggestions. Call it after
    /// [`Self::preflight_live_migrations`], which checks `manage` on each of these databases.
    pub(super) async fn person_classes(
        &self,
        ctx: &Context,
        migrations: &[PlannedMigration],
        resolved: &[Resolved],
        allowed: &LivePending,
        classes: Option<&[ClassItem]>,
    ) -> Result<Option<ApprovedMigrations>> {
        let Some(classes) = classes else {
            return Ok(None);
        };
        let user = crate::actor::require_user_actor(ctx)?;
        let mut columns = ColumnPlan::default();
        if !allowed.is_empty()
            && let Some(db_bindings) = self.db()
        {
            let targets = self
                .live_migration_targets(ctx, migrations, resolved)
                .await
                .map_err(|e| stage_to_api(e, None))?;
            for (live_db, list) in targets {
                let Some(names) = allowed.get(&live_db.node_id) else {
                    continue;
                };
                let mut live = db_bindings.databases.live_columns(&live_db).await?;
                for m in list.into_iter().filter(|m| names.contains(&m.name)) {
                    columns.add(&live_db, m, &mut live)?;
                }
            }
        }
        let decided = confirmed_by_publisher(user, &columns.items, classes)?;
        Ok((!columns.items.is_empty()).then_some(decided))
    }

    /// Pre-flight check of live migrations before taking the app switch lock or copying static
    /// site files: verifies target live databases, checks checksums and [`MAX_NEW_RUNS`], enforces
    /// `manage` (for a person) or approval coverage (for an agent) when any migration is new, and
    /// checks statement rules.
    ///
    /// Returns the pending names per live database: the batch of each database runs only
    /// these, checked again under its migration lock ([`PublishAuth`]).
    pub(super) async fn preflight_live_migrations(
        &self,
        ctx: &Context,
        resolved: &[Resolved],
        migrations: &[PlannedMigration],
        approved: Option<&ApprovedMigrations>,
    ) -> Result<LivePending> {
        let mut allowed = LivePending::new();
        if migrations.is_empty() {
            return Ok(allowed);
        }
        let is_user = ctx.actor.is_user();
        if !is_user && approved.is_none() {
            return Err(Error::user_required());
        }
        let targets = self
            .live_migration_targets(ctx, migrations, resolved)
            .await
            .map_err(|e| stage_to_api(e, None))?;
        let Some(db_bindings) = self.db() else {
            return Err(stage_to_api(target_failed(&migrations[0].binding), None));
        };
        let store = db_bindings.databases.deps().store.clone();
        let mut new_runs = 0usize;
        for (live_db, list) in targets {
            let mut pending = Vec::new();
            for m in &list {
                match store
                    .applied_migration(ctx.tenant, live_db.node_id, &m.name)
                    .await?
                {
                    Some(done) if done.checksum != checksum(&m.up) => {
                        return Err(stage_to_api(changed(m), None));
                    }
                    Some(_) => {}
                    None => {
                        new_runs += 1;
                        if new_runs > MAX_NEW_RUNS {
                            return Err(stage_to_api(too_many(m), None));
                        }
                        pending.push(*m);
                    }
                }
            }
            if pending.is_empty() {
                continue;
            }
            allowed
                .entry(live_db.node_id)
                .or_default()
                .extend(pending.iter().map(|m| m.name.clone()));
            if is_user {
                if authz::require(
                    &*self.deps.authz,
                    &*self.deps.nodes,
                    ctx,
                    live_db.node_id,
                    Role::Manage,
                )
                .await
                .is_err()
                {
                    return Err(stage_to_api(
                        stage_error(
                            "binding_not_allowed",
                            ErrorCode::PermissionDenied,
                            Some("binding_not_allowed".into()),
                            format!(
                                "the deployer needs manage on the live database of binding {}",
                                pending[0].binding
                            ),
                            &pending[0].binding,
                            None,
                        ),
                        None,
                    ));
                }
            } else {
                let covered = approved.and_then(|am| {
                    am.databases
                        .iter()
                        .find(|d| d.database_id == live_db.node_id)
                });
                let all_listed = pending.iter().all(|m| {
                    covered.is_some_and(|adb| {
                        adb.migrations
                            .iter()
                            .any(|am| am.binding == m.binding && am.name == m.name)
                    })
                });
                if !all_listed {
                    return Err(Error::Api(
                        ApiError::new(
                            ErrorCode::Conflict,
                            "the approval does not cover every migration that would run on live",
                        )
                        .with_hint("approval_stale"),
                    ));
                }
            }
            for m in pending {
                check_live_migration(
                    &db_bindings.databases,
                    ctx,
                    &live_db,
                    m,
                    is_user,
                    "live migration",
                )
                .await?;
            }
        }
        Ok(allowed)
    }

    /// Runs `migrations` on the bound live databases in order, recording [`PublishRollback`]
    /// entries in `rollbacks`. If any migration fails or the budget is exhausted, rolls back any
    /// previously completed databases of this publish before returning `Err`.
    ///
    /// The databases run in the order of their binding names (they are independent); within one
    /// database the migrations run in file name order. `allowed`: the pending names of the
    /// preflight per database ([`PublishAuth`]). A failure answers with the stage error, its
    /// `details.rollback` telling per database what the rollback did ([`crate::databases::migrations::PublishRestore`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_live_migrations(
        &self,
        ctx: &Context,
        app: NodeId,
        guard: &RunGuard,
        resolved: &[Resolved],
        migrations: &[PlannedMigration],
        approved: Option<&ApprovedMigrations>,
        allowed: &LivePending,
        rollbacks: &mut Vec<PublishRollback>,
    ) -> Result<LiveMigrationsRun> {
        if migrations.is_empty() {
            return Ok(LiveMigrationsRun::default());
        }
        let is_user = ctx.actor.is_user();
        let deployment = guard.run.deployment;
        let targets = self
            .live_migration_targets(ctx, migrations, resolved)
            .await
            .map_err(|e| stage_to_api(e, None))?;
        let Some(db_bindings) = self.db() else {
            return Err(stage_to_api(target_failed(&migrations[0].binding), None));
        };
        let budget = budget_of(app);
        // Checked before each migration, never in the middle of one (a cut run would leave its
        // outcome, and so the rollback of its database, unknown).
        let deadline = std::time::Instant::now() + budget;
        let mut runs = Vec::with_capacity(migrations.len());
        let mut applied_count = 0usize;
        let publish = PublishOf {
            app_id: app,
            deployment_id: deployment,
        };
        let none = std::collections::HashSet::new();

        for (live_db, list) in targets {
            // Another server may have taken this release over since the last batch (card
            // PUBLISH-2): it told about the migrations that ran by then.
            if !guard.holds().await {
                return Err(release_run_lost());
            }
            let batch: Vec<PublishMigration> = list
                .iter()
                .map(|m| PublishMigration {
                    name: m.name.clone(),
                    up: m.up.to_string(),
                    data_classes: (*m.classes).clone(),
                })
                .collect();
            let decided = approved.map(|am| {
                let classes = am
                    .databases
                    .iter()
                    .find(|d| d.database_id == live_db.node_id)
                    .map(|d| d.classes.clone())
                    .unwrap_or_default();
                DecidedElsewhere {
                    approval_id: am.approval_id,
                    decided_by: am.decided_by,
                    classes,
                }
            });
            let auth = PublishAuth {
                allowed_new: allowed.get(&live_db.node_id).unwrap_or(&none),
                require_manage: is_user,
                guard: Some(guard),
            };
            let batch_res = db_bindings
                .databases
                .run_publish_batch(
                    ctx,
                    &live_db,
                    &batch,
                    // Who presses Publish is not who wrote the header: its classes are
                    // suggestions, and `decided` holds what a person chose (DATABASES-1).
                    false,
                    is_user,
                    decided.as_ref(),
                    auth,
                    publish,
                    deadline,
                )
                .await;

            match batch_res {
                Ok(outcome) => {
                    if let Some(rb) = outcome.rollback {
                        rollbacks.push(rb);
                    }
                    let closed = outcome.closed_to_public.iter();
                    for ((m, status), closed) in list.iter().zip(&outcome.applied).zip(closed) {
                        let status_str = match status {
                            PublishMigrationStatus::Applied => {
                                applied_count += 1;
                                "applied"
                            }
                            PublishMigrationStatus::AlreadyApplied => "already_applied",
                        };
                        let mut run = json!({
                            "binding": m.binding,
                            "database_id": live_db.node_id,
                            "name": m.name,
                            "status": status_str,
                        });
                        if !closed.is_empty() {
                            run["closed_to_public"] = json!(closed);
                        }
                        runs.push(run);
                    }
                }
                Err(batch_err) => {
                    // No database is restored any more once another server took over: the live app
                    // goes on writing to it.
                    let Some(_hold) = guard.hold().await else {
                        return Err(release_run_lost());
                    };
                    // The failing database first (its batch restored itself), then the
                    // databases that finished, newest first.
                    let mut report: Vec<Value> = batch_err
                        .restore
                        .iter()
                        .map(|r| r.details(live_db.node_id))
                        .collect();
                    // A database whose later batch was not restored keeps its earlier batches
                    // too (Kimi W-3a-m re-check, 8).
                    let blocked: std::collections::HashSet<NodeId> = batch_err
                        .restore
                        .iter()
                        .filter(|r| !r.restored())
                        .map(|_| live_db.node_id)
                        .collect();
                    report.extend(
                        self.rollback_live_migrations_after(
                            ctx,
                            publish,
                            std::mem::take(rollbacks),
                            blocked,
                        )
                        .await,
                    );
                    if applied_count > 0 {
                        self.record_migrations_meter(
                            ctx,
                            app,
                            Some(deployment),
                            applied_count as i64,
                        )
                        .await;
                    }
                    let m = list[batch_err.index];
                    let err = if batch_err.over_budget {
                        stage_to_api(over_budget(m, budget, "this publish"), None)
                    } else if batch_err.changed {
                        stage_to_api(changed(m), None)
                    } else {
                        let retry_after = match &batch_err.error {
                            Error::Api(a) => a.retry_after,
                            _ => None,
                        };
                        stage_to_api(run_failed(m, &batch_err.error), retry_after)
                    };
                    return Err(with_rollback(err, report));
                }
            }
        }
        if applied_count > 0 {
            self.record_migrations_meter(ctx, app, Some(deployment), applied_count as i64)
                .await;
        }
        Ok(LiveMigrationsRun {
            runs,
            applied_count,
        })
    }

    /// Restores the live databases that a publish changed before it failed, newest first (two
    /// bindings of one database undo in reverse order). Returns one `details.rollback` entry per
    /// database ([`crate::databases::migrations::PublishRestore::details`], with the publish's `migration_ids`).
    pub(super) async fn rollback_live_migrations(
        &self,
        ctx: &Context,
        publish: PublishOf,
        rollbacks: Vec<PublishRollback>,
    ) -> Vec<Value> {
        self.rollback_live_migrations_after(ctx, publish, rollbacks, Default::default())
            .await
    }

    /// [`Self::rollback_live_migrations`] when the databases in `blocked` had a later batch of
    /// this publish that was not restored: an earlier restore point of such a database would
    /// also remove the later batch's schema while its rows stay `applied` (and race its open
    /// restore job), so its earlier batches are kept (`kept`, reason
    /// `later_restore_not_done`). A restore that does not end `restored` blocks the earlier
    /// batches of its database the same way (Kimi W-3a-m re-check, 8).
    async fn rollback_live_migrations_after(
        &self,
        ctx: &Context,
        publish: PublishOf,
        rollbacks: Vec<PublishRollback>,
        mut blocked: std::collections::HashSet<NodeId>,
    ) -> Vec<Value> {
        let Some(db_bindings) = self.db() else {
            return Vec::new();
        };
        let mut report = Vec::with_capacity(rollbacks.len());
        for rb in rollbacks.into_iter().rev() {
            let r = if blocked.contains(&rb.node_id) {
                tracing::error!(tenant = %ctx.tenant, node = %rb.node_id,
                    "a later batch of the failed publish was not restored; the database keeps the earlier one");
                crate::databases::migrations::PublishRestore::Kept {
                    reason: "later_restore_not_done",
                }
            } else {
                db_bindings
                    .databases
                    .rollback_publish_batch(ctx, &rb, publish)
                    .await
            };
            if !r.restored() {
                blocked.insert(rb.node_id);
            }
            let mut entry = r.details(rb.node_id);
            entry["migration_ids"] = json!(rb.migration_ids);
            report.push(entry);
        }
        report
    }

    /// Resolves each migration binding in `migrations` to its target live database row (non-branch,
    /// not in trash).
    async fn live_migration_targets<'a>(
        &self,
        ctx: &Context,
        migrations: &'a [PlannedMigration],
        resolved: &[Resolved],
    ) -> std::result::Result<Vec<(DatabaseRow, Vec<&'a PlannedMigration>)>, StageError> {
        let Some(db_bindings) = self.db() else {
            return Err(target_failed(&migrations[0].binding));
        };
        let mut by_binding: BTreeMap<&str, Vec<&'a PlannedMigration>> = BTreeMap::new();
        for m in migrations {
            by_binding.entry(m.binding.as_str()).or_default().push(m);
        }
        let mut out = Vec::with_capacity(by_binding.len());
        for (binding, list) in by_binding {
            let Some(target) = resolved.iter().find(|r| {
                r.name == binding && r.kind == ResolvedKind::Database && allows_migrations(r.role)
            }) else {
                return Err(target_failed(binding));
            };
            let live_db = match db_bindings.row(ctx.tenant, target.target).await {
                Ok(Some(b)) if b.branch_of.is_none() => b,
                Ok(_) => return Err(target_failed(binding)),
                Err(e) => {
                    tracing::warn!(tenant = %ctx.tenant, error = %e,
                        "the live database of a migration could not be read");
                    return Err(target_failed(binding));
                }
            };
            match self.deps.nodes.get(ctx, live_db.node_id).await {
                Ok(n) if n.trashed_at.is_none() => {}
                _ => return Err(target_failed(binding)),
            }
            out.push((live_db, list));
        }
        Ok(out)
    }

    async fn run_preview_migrations(
        &self,
        ctx: &Context,
        planned: &[PlannedMigration],
        granted: &[BindingRow],
        budget: std::time::Duration,
        ran: &mut i64,
    ) -> std::result::Result<(), StageError> {
        let started = tokio::time::Instant::now();
        let mut by_binding: BTreeMap<&str, Vec<&PlannedMigration>> = BTreeMap::new();
        for m in planned {
            by_binding.entry(m.binding.as_str()).or_default().push(m);
        }
        self.check_preview_plan(ctx, &by_binding, granted).await?;
        for (binding, list) in by_binding {
            let databases = match self.db() {
                Some(db) => db.databases.clone(),
                None => return Err(target_failed(binding)),
            };
            let store = databases.deps().store.clone();
            for m in list {
                if started.elapsed() >= budget {
                    return Err(over_budget(m, budget, "this preview"));
                }
                // The branch and the deployer's rights again before each migration: a branch
                // trashed or a right revoked during the stage stops it (review of W-2d, Kimi 2).
                let (branch, manage_person) = self.migration_branch(ctx, binding, granted).await?;
                // Applied on this branch already (copied from the source, or by the preview
                // this one supersedes): the same text is skipped, another text fails.
                let applied = store
                    .applied_migration(ctx.tenant, branch.node_id, &m.name)
                    .await
                    .map_err(|e| run_failed(m, &e))?;
                if let Some(done) = applied {
                    if done.checksum == checksum(&m.up) {
                        continue;
                    }
                    return Err(changed(m));
                }
                // The statement rules of `applyDatabaseMigration` (step 4 of D-2).
                check_statement_rules(m, branch.engine, manage_person, "preview migration").await?;
                let run = MigrationRun {
                    ctx,
                    db: branch.clone(),
                    name: m.name.clone(),
                    up: m.up.to_string(),
                    data_classes: (*m.classes).clone(),
                    author_confirms: manage_person,
                    engine_text: false,
                    dry_run: false,
                    approval: None,
                    decided: None,
                };
                match databases.run_migration(run).await {
                    // Only a run of the engine counts: D-2 answers a name that another run
                    // applied with the same text in between (it waited for the migration
                    // lock) from the stored row, with no journal entry (review of W-2d, 4).
                    Ok(written) => {
                        if ran_the_engine(&written) {
                            *ran += 1;
                        }
                    }
                    Err(e) => {
                        if let Error::Api(a) = &e
                            && matches!(
                                a.code,
                                ErrorCode::MigrationFailed | ErrorCode::StatementTimeout
                            )
                        {
                            *ran += 1;
                        }
                        // A name that another run applied with another text in between.
                        if let Error::Api(a) = &e
                            && a.code == ErrorCode::Conflict
                            && let Ok(Some(done)) = store
                                .applied_migration(ctx.tenant, branch.node_id, &m.name)
                                .await
                            && done.checksum != checksum(&m.up)
                        {
                            return Err(changed(m));
                        }
                        return Err(run_failed(m, &e));
                    }
                }
            }
        }
        Ok(())
    }

    /// Before any migration runs: the migrations that the branches have not applied (the ones
    /// that would reach the engine) are at most [`MAX_NEW_RUNS`]; else the stage fails with
    /// `quota_exceeded`, hint `too_many_migrations`, and nothing runs (review of W-2d, Kimi
    /// fresh pass 2: every run makes a restore point, a full copy of the branch on Postgres).
    async fn check_preview_plan(
        &self,
        ctx: &Context,
        by_binding: &BTreeMap<&str, Vec<&PlannedMigration>>,
        granted: &[BindingRow],
    ) -> std::result::Result<(), StageError> {
        let Some(db) = self.db() else {
            return Ok(());
        };
        let store = db.databases.deps().store.clone();
        let mut new = 0usize;
        for (binding, list) in by_binding {
            let (branch, _) = self.migration_branch(ctx, binding, granted).await?;
            // Check the source even when a reused preview branch already applied the file.
            let live = if ctx.actor.is_agent() {
                let source = branch.branch_of.ok_or_else(|| target_failed(binding))?;
                let row = db
                    .row(ctx.tenant, source)
                    .await
                    .map_err(|_| target_failed(binding))?;
                Some(row.ok_or_else(|| target_failed(binding))?)
            } else {
                None
            };
            for m in list {
                if let Some(live) = &live
                    && store
                        .applied_migration(ctx.tenant, live.node_id, &m.name)
                        .await
                        .map_err(|e| run_failed(m, &e))?
                        .is_none()
                {
                    db.databases
                        .check_agent_secrets(live, &m.up)
                        .await
                        .map_err(|e| run_failed(m, &e))?;
                }
                let applied = store
                    .applied_migration(ctx.tenant, branch.node_id, &m.name)
                    .await
                    .map_err(|e| run_failed(m, &e))?;
                if applied.is_none() {
                    new += 1;
                    if new > MAX_NEW_RUNS {
                        return Err(too_many(m));
                    }
                }
            }
        }
        Ok(())
    }

    /// The branch of `binding` that the stage `bindings` granted to this preview, checked: a
    /// branch with `masked` or `schema_only` data (never the live database, never `full`), on
    /// which the deployer holds `edit`. Also whether the deployer is a person with `manage`
    /// on it.
    async fn migration_branch(
        &self,
        ctx: &Context,
        binding: &str,
        granted: &[BindingRow],
    ) -> std::result::Result<(DatabaseRow, bool), StageError> {
        let Some(db) = self.db() else {
            return Err(target_failed(binding));
        };
        let Some(row) = granted.iter().find(|b| {
            b.name == binding && b.kind == BindingKind::DatabaseBranch && allows_migrations(b.role)
        }) else {
            return Err(target_failed(binding));
        };
        let branch = match db.row(ctx.tenant, row.target_node_id).await {
            Ok(Some(b))
                if b.branch_of.is_some()
                    && matches!(b.branch_data, Some(DataCopy::Masked | DataCopy::SchemaOnly)) =>
            {
                b
            }
            Ok(_) => return Err(target_failed(binding)),
            Err(e) => {
                tracing::warn!(tenant = %ctx.tenant, error = %e,
                    "the branch of a preview migration could not be read");
                return Err(target_failed(binding));
            }
        };
        let d = &self.deps;
        // A branch in the trash (or gone) runs nothing.
        match d.nodes.get(ctx, branch.node_id).await {
            Ok(n) if n.trashed_at.is_none() => {}
            _ => return Err(target_failed(binding)),
        }
        if authz::require(&*d.authz, &*d.nodes, ctx, branch.node_id, Role::Edit)
            .await
            .is_err()
        {
            return Err(stage_error(
                "binding_not_allowed",
                ErrorCode::PermissionDenied,
                Some("binding_not_allowed".into()),
                format!("the deployer cannot change the database branch of the binding {binding}"),
                binding,
                None,
            ));
        }
        let manage_person = ctx.actor.is_user()
            && authz::require(&*d.authz, &*d.nodes, ctx, branch.node_id, Role::Manage)
                .await
                .is_ok();
        Ok((branch, manage_person))
    }
}
