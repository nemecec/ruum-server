//! Column classes (card K-1; design 8.5; `docs/STEP2.md` area 5): the `database_columns`
//! store, the catalog sync, `listDatabaseColumns`, `suggestColumnClasses`,
//! `confirmColumnClasses` and the rule-based suggester.
//!
//! # The rules
//!
//! - **Unconfirmed is `personal`.** The effective class of a column is its confirmed class, or
//!   `personal` while no person confirmed it ([`effective_class`]). A suggestion (from an agent,
//!   a person or the rules) never changes the effective class. Two exceptions, both on the strict
//!   side:
//!   - a `secret` that a person decided with a migration holds from the sync of that migration
//!     on, before its confirmation is written ([`DecidedSecrets`]);
//!   - **a renamed secret stays `secret`** ([`ColumnRow::retained_secret`]). A column that was
//!     `secret` (by its confirmation, the manifest or a parent table) and has another name now,
//!     also because its table was renamed, waits for a person like every renamed column, but
//!     counts as `secret` until that person confirms a class. A column that only follows its
//!     parent through the rename keeps no class of its own: the class of the parent holds for it,
//!     and one confirmation of the parent ends both. Without column identity (SQLite) the
//!     platform follows the names through the text of the change ([`NameMoves`]), so an old name
//!     that is used again and a swap of two names count as renames too. The columns of a view
//!     count as made again by such a change. When a `secret` column
//!     went away there (dropped, or with its table), every column that the same change made, or
//!     made again, counts as `secret` until a person confirms it. This can hide a column that has
//!     nothing to do with the old one. A sync without the text of the change (a server that
//!     stopped between the change and its sync) has the names only.
//! - **Only a person confirms.** `confirmColumnClasses` is users only (an agent gets `403
//!   user_required` with the web URL of the database's Columns tab in `hint`, IDs only:
//!   decision 0004-20, C-16) and needs `manage`. A confirmation writes a new manifest version
//!   with the confirmed `data_classes`, then sets `confirmed_class`, `confirmed_by`,
//!   `confirmed_version` and writes the journal entry `database.columns_confirmed` in one
//!   transaction (the journal is the audit log of node changes: `AuditLog::list` merges it in),
//!   then calls [`MaskingRules::classes_changed`](crate::privacy::MaskingRules).
//! - **Classes follow column identity** (decision 0004-5 b). Postgres: `rel_oid`, `attnum`,
//!   `type_oid` ([`ColumnIdentity`]), and for a column of a view or a generated column the hash
//!   of what it computes (`definition`). A rename (also of the table), a retype, a table swap or
//!   rebuild, a drop followed by an add of the same name, and a changed definition (a view
//!   replaced in place, a generated expression or a function it calls changed, review-Q-2-1
//!   F-1) clear the confirmation ([`UnconfirmedReason`]: `renamed`, `retyped`, `table_changed`,
//!   `recreated`, `redefined`). A `secret` column of a view or a generated one stays `secret` when
//!   only its definition changed. SQLite has no
//!   column identity in the engine (`identity: None`): the sync matches by schema, table and
//!   column name, after the renames that it reads in the text of a change ([`NameMoves`]), and a
//!   changed declared type counts as `retyped`. The other SQLite resets that come from parsing the
//!   DDL the platform runs (a column or a table that was made again, decision 0004-5 b) come with
//!   the SQLite DDL paths (card E-3).
//! - **A parent shows its children's rows** (deep review 1, SQL-3). On Postgres a read of a table
//!   returns the rows of its inheritance children and partitions too, so the class that a reader
//!   gets for a column of a parent is the strictest of its own and of the same column in every
//!   descendant, also while a descendant's column is unconfirmed ([`resolved_classes`]). A column
//!   that was born with its relation as a child (`PARTITION OF`, `INHERITS`) or came with a new
//!   column of the parent follows the class of the parent while no person confirmed it
//!   ([`ColumnRow::follows_parent`]), so a new partition of a published table hides nothing. A
//!   table that existed before and is attached later keeps its own classes. So does a column that
//!   was dropped and made again in the child alone, and a column that lost a confirmation as
//!   `personal` or `secret` in a reset: both wait for a person. A copy keeps the marks of its
//!   source and a restore into a new database starts without any ([`first_rows`]), because their
//!   first sync cannot see which table was attached later.
//! - **`data_classes` stays equal to the confirmed classes** (wave 4 decision 2). A reset
//!   removes the key from the head manifest's `data_classes` with a new manifest version by the
//!   system ([`system_actor`]); so does a key that names no live column. Each sync computes the
//!   keys to remove from the store's rows, not only from what changed in this run, so a manifest
//!   write that failed (for example while the database was in the trash) is repaired by the
//!   next sync.
//! - **Only the schema `public` (SQLite `main`).** The Ruum schemas (`ruum_*`) and
//!   `extensions` never reach the engine catalog; the sync also leaves out every other schema.
//! - **The primary key never collides.** `database_columns` is keyed by schema, table and
//!   column name. The sync plans the whole new set of rows of a database ([`plan`]) and writes
//!   it in one transaction; a dropped column's row is overwritten when a column of the same name
//!   comes back (drop and add, rename onto the name; decision 0004-35).
//! - **A name the store cannot hold gets no row** (review K-1, C-2; backlog 2026-11-08 P-2).
//!   `database_columns` holds names of 1 to 63 characters (the Postgres identifier limit), and
//!   Postgres text holds no NUL. SQLite names have no such limit: an unaliased expression
//!   column of a view is named after the expression text. [`plan`] leaves such a column out
//!   ([`fits_store`]), so it has no row and no confirmation, and its effective class is
//!   `personal` (the lens takes a column that it does not name as `personal`). The sync logs a
//!   line with the count. A `secret` column never gets such a name: the engine rolls back a schema
//!   change that leaves a table with one, and names it (card A2W-2).
//!
//! # When the sync runs
//!
//! - **On demand**: `listDatabaseColumns`, `suggestColumnClasses` and `confirmColumnClasses`
//!   read the engine catalog and sync first ([`DatabaseService::sync_columns`]).
//! - **Inside the engine** ([`DatabaseService::column_sync`]): D-2 (`applyDatabaseMigration`)
//!   and the schema changes of Q-1 (wave 4 decision 3) pass a [`ColumnSync`] to
//!   `DatabaseEngine::apply_migration` or `sync_lens`. The engine rebuilds the lens views from
//!   the answer; the caller then calls [`ColumnSync::finish`], which calls `classes_changed`
//!   when the classes changed.
//! - **After a confirmation**: through `MaskingRules::classes_changed` (cards Q-2 and Q-3
//!   implement it with `sync_lens` and a [`ColumnSync`]).
//! - **On a schedule**: a task of the server ([`run_scheduled_sync`], every [`SYNC_EVERY`])
//!   syncs every database. Chosen over a step of the reconciler, because the reconciler only
//!   looks at typed nodes behind their manifest.
//!
//! Every change of classes calls `MaskingRules::classes_changed`: a confirmation, and a sync
//! that added, reset or dropped a column.

pub mod kept;
mod moves;
pub mod postgres;
#[cfg(test)]
mod tests;

pub use moves::NameMoves;

use super::{DatabaseService, refuse_share_link};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::audit::{AuditLog, NewAuditEntry};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, PrincipalId, TenantId, UserId, VersionId};
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use crate::paging::{Cursor, Page, PageRequest};
use crate::providers::ApplyManifestRequest;
use async_trait::async_trait;
use ruum_dbengine::{
    Catalog, CatalogSync, ColumnIdentity, ColumnRef, DataClass, EngineError, EngineKind, LensSpec,
    RelationKind, raise_classes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;

tokio::task_local! {
    /// Set while this module applies a manifest version that it wrote (a confirmation, a reset):
    /// the provider then leaves `classes_changed` to this module, which calls it after the store
    /// changed (review-Q-2-1 F-2).
    pub static OWN_CLASSES_WRITE: ();
}

/// How often the server syncs the catalog of every database ([`run_scheduled_sync`]).
pub const SYNC_EVERY: Duration = Duration::from_secs(600);

/// The ID of the system principal (kind `app`) that writes the manifest versions of a reset
/// and the rule-based suggestions. No row of `users` or `agents` has it.
pub const SYSTEM_APP_ID: uuid::Uuid =
    uuid::Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_c1a5);

/// The system principal of the catalog sync: kind `app`, [`SYSTEM_APP_ID`], for nobody.
pub fn system_actor() -> Actor {
    Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::App,
            id: PrincipalId(SYSTEM_APP_ID),
        },
        on_behalf_of: None,
    }
}

fn system_ctx(tenant: TenantId) -> Context {
    Context {
        tenant,
        actor: system_actor(),
        scope: None,
        idempotency_key: None,
    }
}

// ----------------------------------------------------------------------------- the model

/// Why a column waits for a person (`database_columns.unconfirmed_reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnconfirmedReason {
    New,
    Renamed,
    Retyped,
    TableChanged,
    Recreated,
    /// Same identity, but the column computes something else: a view replaced in place, a
    /// generated expression or a function it calls changed (review-Q-2-1 F-1).
    Redefined,
}

impl UnconfirmedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            UnconfirmedReason::New => "new",
            UnconfirmedReason::Renamed => "renamed",
            UnconfirmedReason::Retyped => "retyped",
            UnconfirmedReason::TableChanged => "table_changed",
            UnconfirmedReason::Recreated => "recreated",
            UnconfirmedReason::Redefined => "redefined",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            UnconfirmedReason::New,
            UnconfirmedReason::Renamed,
            UnconfirmedReason::Retyped,
            UnconfirmedReason::TableChanged,
            UnconfirmedReason::Recreated,
            UnconfirmedReason::Redefined,
        ]
        .into_iter()
        .find(|r| r.as_str() == s)
    }

    /// A reset: the column had (or could have had) a confirmed class that no longer holds.
    pub fn is_reset(self) -> bool {
        self != UnconfirmedReason::New
    }
}

/// The wire name of a class (`data_class` of Postgres, `DataClass` of the contract).
pub fn class_name(c: DataClass) -> &'static str {
    match c {
        DataClass::Normal => "normal",
        DataClass::Personal => "personal",
        DataClass::Secret => "secret",
    }
}

/// The class of a wire name.
pub fn parse_class(s: &str) -> Option<DataClass> {
    match s {
        "normal" => Some(DataClass::Normal),
        "personal" => Some(DataClass::Personal),
        "secret" => Some(DataClass::Secret),
        _ => None,
    }
}

/// The newest suggestion of a column (`suggested_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub class: DataClass,
    pub reason: String,
    pub by: Actor,
    pub at: OffsetDateTime,
}

/// The confirmation of a column (`confirmed_*`). Always by a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmation {
    pub class: DataClass,
    pub by: UserId,
    pub at: OffsetDateTime,
    /// The manifest version that holds the confirmation.
    pub version: VersionId,
}

/// A `database_columns` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnRow {
    pub column: ColumnRef,
    pub data_type: String,
    /// Postgres only.
    pub identity: Option<ColumnIdentity>,
    /// `None` exactly when `confirmed` is set.
    pub unconfirmed_reason: Option<UnconfirmedReason>,
    pub suggestion: Option<Suggestion>,
    pub confirmed: Option<Confirmation>,
    /// The column was `secret` under another name, or can hold the values of a `secret` column
    /// that went away (module docs): it is `secret` until a person confirms a class. Never set
    /// together with `confirmed`.
    pub retained_secret: bool,
    /// The `rel_oid`s of the direct parents of the column's table (Postgres inheritance and
    /// partitions), in OID order.
    pub parents: Vec<u32>,
    /// The column was born as a column of a child table: while it is unconfirmed it has the
    /// class of the same column of its parents ([`resolved_classes`]).
    pub follows_parent: bool,
    /// The column is gone from the engine.
    pub dropped_at: Option<OffsetDateTime>,
    pub first_seen_at: OffsetDateTime,
}

impl ColumnRow {
    pub fn is_live(&self) -> bool {
        self.dropped_at.is_none()
    }
}

/// The effective class of a column on its own: its confirmed class, else `secret` for a renamed
/// secret ([`ColumnRow::retained_secret`]), else `personal` (unconfirmed counts as `personal`,
/// design 8.5). What a reader of the table gets can be stricter (a parent of other tables) or the
/// class of the parent (a new partition): [`resolved_classes`].
pub fn effective_class(row: &ColumnRow) -> DataClass {
    if row.retained_secret {
        return DataClass::Secret;
    }
    row.confirmed
        .as_ref()
        .map(|c| c.class)
        .unwrap_or(DataClass::Personal)
}

/// The class of every live column as the lens and the query API take it (deep review 1, SQL-3).
///
/// 1. The column's own class: confirmed, else `personal`. With the head `manifest`, the stricter
///    of the two; a confirmed column whose key the manifest lacks is `personal` (review-K-1 C-1).
/// 2. An unconfirmed column that follows its parents ([`ColumnRow::follows_parent`]) has the
///    strictest class of the same column of its parents instead of `personal`.
/// 3. A column of a parent is at least as strict as the same column of every descendant, because
///    a read of the parent returns the descendants' rows.
pub fn resolved_classes(
    rows: &[ColumnRow],
    manifest: Option<&HashMap<String, DataClass>>,
) -> Vec<(ColumnRef, DataClass)> {
    let live: Vec<&ColumnRow> = rows.iter().filter(|r| r.is_live()).collect();
    let places: HashMap<(u32, &str), usize> = live
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            r.identity
                .map(|id| ((id.rel_oid, r.column.column.as_str()), i))
        })
        .collect();
    // The same column of the direct parents of each column.
    let above: Vec<Vec<usize>> = live
        .iter()
        .map(|r| {
            r.parents
                .iter()
                .filter_map(|p| places.get(&(*p, r.column.column.as_str())).copied())
                .collect()
        })
        .collect();
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); live.len()];
    let mut classes = Vec::with_capacity(live.len());
    for (i, r) in live.iter().enumerate() {
        let key = manifest.and_then(|m| m.get(&data_class_key(&r.column)).copied());
        let follows =
            !r.retained_secret && r.confirmed.is_none() && r.follows_parent && !above[i].is_empty();
        classes.push(if follows {
            for parent in &above[i] {
                down[*parent].push(i);
            }
            key.unwrap_or(DataClass::Normal)
        } else {
            let missing = match (&r.confirmed, manifest) {
                (Some(_), None) => DataClass::Normal,
                _ => DataClass::Personal,
            };
            effective_class(r).stricter(key.unwrap_or(missing))
        });
    }
    raise_classes(&mut classes, &down);
    raise_classes(&mut classes, &above);
    live.iter()
        .zip(classes)
        .map(|(r, class)| (r.column.clone(), class))
        .collect()
}

/// `manifest` (the `data_classes` of a database) with the class of every live column whose key it
/// lacks ([`resolved_classes`]). The steps that take a missing key as `personal` then keep the
/// class of a column that follows its parent; every other missing key is `personal` here too.
pub fn manifest_with_followers(
    rows: &[ColumnRow],
    manifest: &HashMap<String, DataClass>,
) -> HashMap<String, DataClass> {
    let mut out = manifest.clone();
    for (column, class) in resolved_classes(rows, Some(manifest)) {
        out.entry(data_class_key(&column)).or_insert(class);
    }
    out
}

/// The classes that the lens of a branch or a copy starts with: those of the source's live columns
/// ([`resolved_classes`] of the store and the manifest, the stricter of the two). The manifest
/// alone is not enough: after a drift it can hold a weaker class than the store (Kimi review of
/// SQL-SAFE, round 1). A column without a row in the store gets no class here, so it counts as
/// `personal`.
pub fn starting_classes(
    rows: &[ColumnRow],
    manifest: &HashMap<String, DataClass>,
) -> HashMap<String, DataClass> {
    resolved_classes(rows, Some(manifest))
        .into_iter()
        .map(|(column, class)| (data_class_key(&column), class))
        .collect()
}

/// The `data_classes` key of a column: `<schema>.<table>.<column>`, each part quoted as in SQL
/// when it holds a dot or a double quote (`contracts/manifests/database.schema.json`).
pub fn data_class_key(c: &ColumnRef) -> String {
    fn part(s: &str) -> String {
        if s.contains('.') || s.contains('"') {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_owned()
        }
    }
    format!("{}.{}.{}", part(&c.schema), part(&c.table), part(&c.column))
}

/// The longest schema, table or column name that `database_columns` holds, in characters.
pub use ruum_dbengine::MAX_NAME_CHARS;

/// Whether `database_columns` can hold the names of `c`: each name has 1 to
/// [`MAX_NAME_CHARS`] characters and no NUL. A column that does not fit gets no row and counts
/// as `personal` (see the module docs).
pub fn fits_store(c: &ColumnRef) -> bool {
    [&c.schema, &c.table, &c.column].iter().all(|n| {
        let chars = n.chars().count();
        (1..=MAX_NAME_CHARS).contains(&chars) && !n.contains('\0')
    })
}

/// A column of the engine catalog, as the sync takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveColumn {
    pub column: ColumnRef,
    pub data_type: String,
    pub identity: Option<ColumnIdentity>,
    /// The direct parents of its table ([`ruum_dbengine::CatalogTable::parents`]).
    pub parents: Vec<u32>,
    /// A column of a view (or a materialized one), not of a table.
    pub view: bool,
}

/// The columns of `catalog` in `schema` (every relation: tables, views, materialized views,
/// as the lens views cover them).
pub fn live_columns(catalog: &Catalog, schema: &str) -> Vec<LiveColumn> {
    catalog
        .tables
        .iter()
        .filter(|t| t.schema == schema)
        .flat_map(|t| {
            t.columns.iter().map(move |c| LiveColumn {
                column: ColumnRef {
                    schema: t.schema.clone(),
                    table: t.name.clone(),
                    column: c.name.clone(),
                },
                data_type: c.data_type.clone(),
                identity: c.identity,
                parents: t.parents.clone(),
                view: t.kind != RelationKind::Table,
            })
        })
        .collect()
}

/// The schema of a database's own tables: `public` on Postgres, `main` on SQLite.
pub fn user_schema(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Postgres => "public",
        EngineKind::Sqlite => "main",
    }
}

/// A column whose confirmation the sync cleared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reset {
    pub column: ColumnRef,
    /// The row it came from (another name after a rename).
    pub previous: ColumnRef,
    pub reason: UnconfirmedReason,
    pub old_class: Option<DataClass>,
}

/// What one sync changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    pub new: Vec<ColumnRef>,
    pub reset: Vec<Reset>,
    pub dropped: Vec<ColumnRef>,
    /// The rows of the store changed (also a type text or an identity that moved without a
    /// change of class).
    pub rows_changed: bool,
    /// A table got or lost a parent (`INHERIT`, `ATTACH PARTITION`, ...), so the classes of the
    /// parent can change although no column did (SQL-3).
    pub parents_changed: bool,
}

impl SyncOutcome {
    /// The classes changed: a column came, was reset or went, or a table got or lost a parent.
    pub fn classes_changed(&self) -> bool {
        !self.new.is_empty()
            || !self.reset.is_empty()
            || !self.dropped.is_empty()
            || self.parents_changed
    }
}

/// The new rows of a database and what changed ([`plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Every row of the database after the sync (live and dropped).
    pub rows: Vec<ColumnRow>,
    pub outcome: SyncOutcome,
}

fn same_place(a: &ColumnIdentity, b: &ColumnIdentity) -> bool {
    a.rel_oid == b.rel_oid && a.attnum == b.attnum
}

/// Why a live column that took over `old` is unconfirmed now, or `None` when it is the same
/// column (the class stays). `by_identity`: the two match by column identity, else by name.
fn reset_reason(
    old: &ColumnRow,
    live: &LiveColumn,
    by_identity: bool,
) -> Option<UnconfirmedReason> {
    if by_identity {
        if old.column != live.column {
            return Some(UnconfirmedReason::Renamed);
        }
        let retyped = match (old.identity, live.identity) {
            (Some(a), Some(b)) => a.type_oid != b.type_oid,
            _ => old.data_type != live.data_type,
        };
        if retyped {
            return Some(UnconfirmedReason::Retyped);
        }
        // A computed column whose definition changed, or a row from before the store kept
        // definitions (fail safe: the column is confirmed again once).
        let redefined = match (old.identity, live.identity) {
            (Some(a), Some(b)) => a.definition != b.definition,
            _ => false,
        };
        return redefined.then_some(UnconfirmedReason::Redefined);
    }
    if !old.is_live() {
        return Some(UnconfirmedReason::Recreated);
    }
    match (old.identity, live.identity) {
        (Some(a), Some(b)) if a.rel_oid != b.rel_oid => Some(UnconfirmedReason::TableChanged),
        (Some(_), Some(_)) => Some(UnconfirmedReason::Recreated),
        (None, None) if old.data_type != live.data_type => Some(UnconfirmedReason::Retyped),
        (None, None) => None,
        _ => Some(UnconfirmedReason::Recreated),
    }
}

/// Whether `old` is `secret` on its own: its confirmation, its key in the `manifest` (also without
/// a confirmation: the key counts, [`resolved_classes`], and a reset would delete it), or a class
/// that it kept over a rename. A computed
/// column that only computes something else (`redefined`) then keeps its row: without a class it
/// would be `personal`, which more people read (backlog S-20: a release that changes the
/// definition hash must not open a column).
fn is_secret(old: &ColumnRow, manifest: Option<&HashMap<String, DataClass>>) -> bool {
    let key = manifest.and_then(|m| m.get(&data_class_key(&old.column)));
    let confirmed = old.confirmed.as_ref().map(|c| c.class);
    old.retained_secret || confirmed == Some(DataClass::Secret) || key == Some(&DataClass::Secret)
}

/// Whether a column that takes the place of `old` with a reset can follow its parents: only when
/// `old` did, and the reset takes no stricter class from it. Else a person who confirms the parent
/// again would also confirm the values of a child that somebody had marked (review of SQL-SAFE, 2).
/// The class of `old` is the stricter of its confirmation and its key in `manifest`, as in
/// [`resolved_classes`]: a confirmed column whose key was taken back is `personal`, and a column
/// without either has no class of its own to lose.
fn follows_after_reset(old: &ColumnRow, manifest: Option<&HashMap<String, DataClass>>) -> bool {
    let key = manifest.map(|m| m.get(&data_class_key(&old.column)).copied());
    let in_manifest = match (&old.confirmed, key) {
        (_, Some(Some(class))) => class,
        (Some(_), Some(None)) => DataClass::Personal,
        _ => DataClass::Normal,
    };
    let confirmed = old
        .confirmed
        .as_ref()
        .map_or(DataClass::Normal, |c| c.class);
    !old.retained_secret
        && old.follows_parent
        && confirmed.stricter(in_manifest) == DataClass::Normal
}

/// The parent that a row of [`first_rows`] names until the first sync: no relation has the OID 0.
const NOT_SYNCED: u32 = 0;

/// The first `database_columns` rows of a copy or of a restore into a new database: every column
/// unconfirmed, as a first sync writes them. That sync cannot tell a partition from a table that
/// was attached later, so a column follows its parent only when the live column of the same name in
/// `source` (the rows of the copied database, with the `manifest` that the copy got) does and would
/// after a reset ([`follows_after_reset`]). A restore gives no `source`: the rows of now
/// may not fit the tables of then, so nothing follows (review of SQL-SAFE, 3).
///
/// The columns of a table without a parent here get [`NOT_SYNCED`] as parent, so the first sync still
/// reports a change of classes and the lens, which starts with the classes of the source, is built
/// again from these rows.
pub fn first_rows(
    source: &[ColumnRow],
    manifest: Option<&HashMap<String, DataClass>>,
    live: &[LiveColumn],
    now: OffsetDateTime,
) -> Vec<ColumnRow> {
    let following: HashSet<&ColumnRef> = source
        .iter()
        .filter(|r| r.is_live() && follows_after_reset(r, manifest))
        .map(|r| &r.column)
        .collect();
    let retained: HashSet<_> = source
        .iter()
        .filter(|r| r.is_live() && r.retained_secret)
        .map(|r| &r.column)
        .collect();
    let mut rows = plan(&[], live, now).rows;
    let tables: HashSet<u32> = live
        .iter()
        .filter_map(|l| l.identity.map(|i| i.rel_oid))
        .collect();
    for r in &mut rows {
        r.retained_secret = retained.contains(&r.column);
        r.follows_parent &= following.contains(&r.column);
        if !r.parents.iter().any(|p| tables.contains(p)) {
            r.parents = vec![NOT_SYNCED];
        }
    }
    rows
}

/// Plans a sync: the new rows of a database from its `existing` rows and the `live` columns
/// of the engine. Pure, so both stores run the same rules inside their own transaction.
///
/// A live column matches an existing live row first by identity (`rel_oid`, `attnum`), then
/// by name (also a dropped row). [`reset_reason`] decides whether the class stays. A row that
/// no live column took is marked dropped; a dropped row whose name a live column took is
/// overwritten. New and reset columns get the rule-based suggestion ([`rule_suggestion`]).
/// A live column whose names the store cannot hold ([`fits_store`]) is left out: it gets no
/// row, and a row that it took over by identity counts as dropped.
///
/// Without a manifest: for rows that have no reset (a new branch, the first rows of a copy). A sync
/// runs [`plan_with_manifest`].
pub fn plan(existing: &[ColumnRow], live: &[LiveColumn], now: OffsetDateTime) -> Plan {
    plan_with_manifest(existing, None, live, None, now)
}

/// [`plan`] with the head manifest's `data_classes`: a column of a child that the manifest makes
/// stricter than the store does not follow its parent after a reset. `moves`: the renames and drops
/// of the change that this sync follows, for columns without identity.
pub fn plan_with_manifest(
    existing: &[ColumnRow],
    manifest: Option<&HashMap<String, DataClass>>,
    live: &[LiveColumn],
    moves: Option<&NameMoves>,
    now: OffsetDateTime,
) -> Plan {
    let live: Vec<LiveColumn> = live
        .iter()
        .filter(|l| fits_store(&l.column))
        .cloned()
        .collect();
    let live = live.as_slice();
    let mut consumed = vec![false; existing.len()];
    let mut matched: Vec<Option<(usize, bool)>> = vec![None; live.len()];
    for (i, l) in live.iter().enumerate() {
        let Some(id) = l.identity else { continue };
        if let Some(j) = existing.iter().enumerate().position(|(j, r)| {
            !consumed[j] && r.is_live() && r.identity.is_some_and(|x| same_place(&x, &id))
        }) {
            consumed[j] = true;
            matched[i] = Some((j, true));
        }
    }
    // Columns without identity: the one that the change moved to this name is the same column.
    if let Some(moves) = moves {
        for (i, j) in moves.origins(existing, live).into_iter().enumerate() {
            let Some(j) = j else { continue };
            if live[i].identity.is_none() && existing[j].identity.is_none() && !consumed[j] {
                consumed[j] = true;
                matched[i] = Some((j, true));
            }
        }
    }
    let carried = consumed.clone();
    for (i, l) in live.iter().enumerate() {
        if matched[i].is_some() {
            continue;
        }
        if let Some(j) = existing
            .iter()
            .enumerate()
            .position(|(j, r)| !consumed[j] && r.column == l.column)
        {
            consumed[j] = true;
            matched[i] = Some((j, false));
        }
    }
    let secrets: HashSet<_> = resolved_classes(existing, manifest)
        .into_iter()
        .filter_map(|(column, class)| (class == DataClass::Secret).then_some(column))
        .collect();
    let mut missing_secret = false;
    let mut missing_unidentified_secret = false;
    for (i, old) in existing.iter().enumerate() {
        if !consumed[i] && secrets.contains(&old.column) && old.is_live() {
            missing_secret = true;
            missing_unidentified_secret |= old.identity.is_none();
        }
    }
    // The change dropped a `secret` column (or its table), also when its name is there again: its
    // values can be in any column that the change made.
    let secret_dropped = moves.is_some()
        && existing.iter().enumerate().any(|(j, old)| {
            !carried[j] && old.is_live() && old.identity.is_none() && secrets.contains(&old.column)
        });
    missing_unidentified_secret |= secret_dropped;
    // Which columns follow the class of their parents (module docs, SQL-3): a column that is new
    // in a relation that was a child from the first sync that saw it, or that came with a new
    // column of the same parents. A relation that was here before with other parents was attached
    // (or moved) later, and a new column under a column that the parent had before was made in the
    // child alone (detached, dropped, added, attached again): these do not follow.
    // A table whose columns were all dropped is known by their old rows; live rows come last, so
    // they win.
    let (gone, here): (Vec<&ColumnRow>, Vec<&ColumnRow>) =
        existing.iter().partition(|r| !r.is_live());
    let known: HashMap<u32, &Vec<u32>> = gone
        .into_iter()
        .chain(here)
        .filter_map(|r| r.identity.map(|i| (i.rel_oid, &r.parents)))
        .collect();
    let places: HashMap<(u32, &str), i16> = live
        .iter()
        .filter_map(|l| {
            l.identity
                .map(|i| ((i.rel_oid, l.column.column.as_str()), i.attnum))
        })
        .collect();
    let names_before: HashMap<(u32, i16), &str> = existing
        .iter()
        .filter(|r| r.is_live())
        .filter_map(|r| {
            r.identity
                .map(|i| ((i.rel_oid, i.attnum), r.column.column.as_str()))
        })
        .collect();
    // Whether the column of each parent that `l` stands for now is the one that `old` stood for.
    // A child that was detached, got other column names and was attached again in one migration
    // has the same parents, but its values are under another column of them.
    let same_in_parents = |old: &ColumnRow, l: &LiveColumn| {
        l.parents.iter().all(|p| {
            places
                .get(&(*p, l.column.column.as_str()))
                .is_none_or(|attnum| {
                    names_before.get(&(*p, *attnum)) == Some(&old.column.column.as_str())
                })
        })
    };
    // Whether the column of each parent that `l` stands for came with this sync too.
    let new_in_parents = |l: &LiveColumn| {
        l.parents.iter().all(|p| {
            places
                .get(&(*p, l.column.column.as_str()))
                .is_none_or(|attnum| !names_before.contains_key(&(*p, *attnum)))
        })
    };
    let follows = |l: &LiveColumn, m: &Option<(usize, bool)>| -> bool {
        let Some(id) = l.identity else { return false };
        let in_parent = l
            .parents
            .iter()
            .any(|p| places.contains_key(&(*p, l.column.column.as_str())));
        // The column that had this place or this name before, when `l` is a reset of it or has
        // no confirmation yet: a class that somebody wrote only in the manifest ends it too.
        let reset_of = match m {
            Some((j, by_identity)) => Some(&existing[*j]).filter(|old| {
                old.confirmed.is_none() || reset_reason(old, l, *by_identity).is_some()
            }),
            None => existing
                .iter()
                .find(|r| r.is_live() && r.column == l.column),
        };
        in_parent
            && reset_of.is_none_or(|old| follows_after_reset(old, manifest))
            && match m {
                Some((j, true)) => {
                    existing[*j].follows_parent
                        && existing[*j].parents == l.parents
                        && same_in_parents(&existing[*j], l)
                }
                _ => known
                    .get(&id.rel_oid)
                    .is_none_or(|p| **p == l.parents && new_in_parents(l)),
            }
    };
    // Whether the name of a table column stands for another column than before (two tables that
    // swapped their names, a column dropped and added again). A function with a string body finds
    // its tables by name, and the definition hash of a column that reaches one holds names only
    // (it is the same after a restore): so this does not change the hash, but the column computes
    // from other data. The hash does not say which columns reach such a function: all reset.
    let name_moved = live.iter().any(|l| {
        l.identity.is_some_and(|id| {
            id.definition.is_none()
                && existing.iter().any(|r| {
                    r.is_live()
                        && r.column == l.column
                        && r.identity.is_some_and(|before| !same_place(&before, &id))
                })
        })
    });
    let mut outcome = SyncOutcome::default();
    let mut rows: Vec<ColumnRow> = Vec::with_capacity(existing.len().max(live.len()));
    for (l, m) in live.iter().zip(&matched) {
        let retained_secret = match m {
            Some((j, true)) => {
                let old = &existing[*j];
                old.retained_secret
                    || (old.column != l.column && secrets.contains(&old.column) && !follows(l, m))
            }
            // The same name again, also when the table was made again: only a person ends it.
            Some((j, false)) if existing[*j].is_live() => {
                existing[*j].retained_secret || (secret_dropped && l.identity.is_none())
            }
            _ => missing_unidentified_secret || (l.identity.is_none() && missing_secret),
        };
        let follows_parent = !retained_secret && follows(l, m);
        let fresh = |reason: UnconfirmedReason, first_seen_at: OffsetDateTime| ColumnRow {
            column: l.column.clone(),
            data_type: l.data_type.clone(),
            identity: l.identity,
            unconfirmed_reason: Some(reason),
            suggestion: rule_suggestion(&l.column.column, now),
            confirmed: None,
            retained_secret,
            parents: l.parents.clone(),
            follows_parent,
            dropped_at: None,
            first_seen_at,
        };
        match m {
            None => {
                // The name may have belonged to a column that moved away (a rename or a table
                // swap took its row): then this is another column under that name.
                let moved = existing
                    .iter()
                    .find(|r| r.is_live() && r.column == l.column);
                match moved {
                    Some(old) => {
                        let reason = match (old.identity, l.identity) {
                            (Some(a), Some(b)) if a.rel_oid != b.rel_oid => {
                                UnconfirmedReason::TableChanged
                            }
                            _ => UnconfirmedReason::Recreated,
                        };
                        outcome.reset.push(Reset {
                            column: l.column.clone(),
                            previous: old.column.clone(),
                            reason,
                            old_class: old.confirmed.as_ref().map(|c| c.class),
                        });
                        rows.push(fresh(reason, now));
                    }
                    None => {
                        outcome.new.push(l.column.clone());
                        rows.push(fresh(UnconfirmedReason::New, now));
                    }
                }
            }
            Some((j, by_identity)) => {
                let old = &existing[*j];
                let reason = reset_reason(old, l, *by_identity)
                    .or_else(|| {
                        let computed = l.identity.is_some_and(|i| i.definition.is_some());
                        (name_moved && computed && old.confirmed.is_some())
                            .then_some(UnconfirmedReason::Redefined)
                    })
                    .filter(|r| *r != UnconfirmedReason::Redefined || !is_secret(old, manifest))
                    // Made again while a `secret` column went away, or with values that the text of
                    // the change does not tell: a class that is not `secret` does not hold for them.
                    .or_else(|| {
                        let unsure = retained_secret
                            || (l.identity.is_none()
                                && moves.is_some_and(|m| l.view || !m.known()));
                        (!by_identity && unsure && !is_secret(old, manifest))
                            .then_some(UnconfirmedReason::Recreated)
                    });
                match reason {
                    None => {
                        let mut row = old.clone();
                        if row.data_type != l.data_type || row.identity != l.identity {
                            outcome.rows_changed = true;
                        }
                        if row.parents != l.parents || row.follows_parent != follows_parent {
                            outcome.rows_changed = true;
                            outcome.parents_changed = true;
                        }
                        row.column = l.column.clone();
                        row.data_type = l.data_type.clone();
                        row.identity = l.identity;
                        row.parents = l.parents.clone();
                        row.follows_parent = follows_parent;
                        rows.push(row);
                    }
                    Some(reason) => {
                        outcome.reset.push(Reset {
                            column: l.column.clone(),
                            previous: old.column.clone(),
                            reason,
                            old_class: old.confirmed.as_ref().map(|c| c.class),
                        });
                        let first_seen = if *by_identity { old.first_seen_at } else { now };
                        rows.push(fresh(reason, first_seen));
                    }
                }
            }
        }
    }
    let taken: HashSet<ColumnRef> = rows.iter().map(|r| r.column.clone()).collect();
    for (j, old) in existing.iter().enumerate() {
        if consumed[j] || taken.contains(&old.column) {
            continue;
        }
        let mut row = old.clone();
        if row.is_live() {
            row.dropped_at = Some(now);
            outcome.dropped.push(row.column.clone());
        }
        rows.push(row);
    }
    if outcome.classes_changed() {
        outcome.rows_changed = true;
    }
    rows.sort_by(|a, b| a.column.cmp(&b.column));
    Plan { rows, outcome }
}

/// The columns that a person decided to be `secret` together with the migration that runs (in its
/// approval, or as its author with `manage`), and who decided each (backlog D2-4). The
/// confirmation of such a decision (manifest version, rows, journal entry) comes after the
/// migration, in steps of its own. Between the two an unconfirmed column would be `personal`, which people
/// with `view` can read. So the sync of the migration stores `secret` with the row of the column:
/// the lens is built with it, and a confirmation that fails, or a server that stops, leaves the
/// column hidden. The other classes wait for the confirmation: `personal` hides at least as much.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecidedSecrets {
    pub columns: Vec<(ColumnRef, UserId)>,
    /// The head manifest version before the migration; the confirmation names its own later.
    pub version: VersionId,
}

impl DecidedSecrets {
    /// Makes the columns `secret` that `plan` found new or reset. A column that was there keeps
    /// its class, as in the confirmation (card PUBLISH-2, DATABASES-3).
    fn apply(&self, plan: &mut Plan, now: OffsetDateTime) {
        let touched: HashSet<&ColumnRef> = plan
            .outcome
            .new
            .iter()
            .chain(plan.outcome.reset.iter().map(|r| &r.column))
            .collect();
        for row in plan.rows.iter_mut().filter(|r| r.is_live()) {
            let Some((_, by)) = self.columns.iter().find(|(c, _)| *c == row.column) else {
                continue;
            };
            if touched.contains(&row.column) {
                row.confirmed = Some(Confirmation {
                    class: DataClass::Secret,
                    by: *by,
                    at: now,
                    version: self.version,
                });
                row.unconfirmed_reason = None;
                row.retained_secret = false;
            }
        }
    }
}

/// What the sync after a schema change knows about the change, besides the catalog that it left.
#[derive(Clone, Copy, Debug, Default)]
pub struct RanChange<'a> {
    /// The `secret` columns that a person decided with it.
    pub decided: Option<&'a DecidedSecrets>,
    /// Its renames and drops, on an engine without column identity.
    pub moves: Option<&'a NameMoves>,
}

/// The lens of the rows: the class of every live column ([`resolved_classes`]).
pub fn lens_spec(rows: &[ColumnRow]) -> LensSpec {
    LensSpec {
        columns: resolved_classes(rows, None),
    }
}

/// The keys of `data_classes` that the store's rows do not back: a key that names no live
/// column, or a live column whose confirmation was reset. The sync removes them (a new
/// manifest version by the system). A `personal` or `secret` key of a reset column that follows its
/// parent stays for one more sync: a person wrote it after this sync read the manifest, and the next
/// one sees it and ends the following ([`plan_with_manifest`]). A `secret` key of a `redefined`
/// column stays until a person confirms the column: it did not end with the class ([`is_secret`]),
/// so a person wrote it later, and without it the column would be `personal`.
pub fn stale_keys(data_classes: &Map<String, Value>, rows: &[ColumnRow]) -> Vec<String> {
    let live: HashMap<String, &ColumnRow> = rows
        .iter()
        .filter(|r| r.is_live())
        .map(|r| (data_class_key(&r.column), r))
        .collect();
    data_classes
        .keys()
        .filter(|k| match live.get(k.as_str()) {
            None => true,
            Some(r) => {
                let class = data_classes[k.as_str()].as_str();
                let written_since = r.follows_parent
                    && class != Some(class_name(DataClass::Normal))
                    || r.unconfirmed_reason == Some(UnconfirmedReason::Redefined)
                        && class == Some(class_name(DataClass::Secret));
                r.unconfirmed_reason
                    .is_some_and(UnconfirmedReason::is_reset)
                    && !written_since
            }
        })
        .cloned()
        .collect()
}

// ------------------------------------------------------------------------ the suggester

/// The rule-based suggester (`docs/STEP2.md` area 5): a class and a reason from the column
/// name alone, as the default for existing data. It never confirms anything; agents and people
/// can send better suggestions.
pub fn rule_suggestion(column: &str, at: OffsetDateTime) -> Option<Suggestion> {
    let lower = column.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &[&str]| words.iter().any(|x| w.contains(x));
    let (class, reason) = if has(&[
        "password", "passwd", "pwd", "secret", "token", "apikey", "otp", "pin",
    ]) || lower.contains("password")
        || lower.contains("api_key")
    {
        (
            DataClass::Secret,
            "the name looks like a password, a token or a key",
        )
    } else if has(&["email", "mail"]) || lower.contains("email") {
        (DataClass::Personal, "the name looks like an email address")
    } else if has(&["phone", "mobile", "tel", "telephone", "fax"]) || lower.contains("phone") {
        (DataClass::Personal, "the name looks like a phone number")
    } else if has(&[
        "address", "street", "city", "zip", "postcode", "postal", "addr",
    ]) {
        (DataClass::Personal, "the name looks like a postal address")
    } else if words == ["name"]
        || (words.contains(&"name")
            && has(&[
                "first", "last", "full", "display", "given", "family", "middle", "user", "person",
                "customer", "contact",
            ]))
        || has(&[
            "firstname",
            "lastname",
            "fullname",
            "surname",
            "username",
            "displayname",
        ])
    {
        (DataClass::Personal, "the name looks like a person's name")
    } else if has(&["note", "notes", "comment", "comments", "remark", "remarks"]) {
        (
            DataClass::Personal,
            "free text such as notes can hold anything about people",
        )
    } else {
        return None;
    };
    Some(Suggestion {
        class,
        reason: format!("Suggested by Ruum: {reason}."),
        by: system_actor(),
        at,
    })
}

// ----------------------------------------------------------------------------- the store

/// One confirmed column of [`ColumnStore::confirm`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmed {
    pub column: ColumnRef,
    pub class: DataClass,
    pub old_class: Option<DataClass>,
}

/// The `database_columns` rows. Every method reads and writes the rows of one tenant.
#[async_trait]
pub trait ColumnStore: Send + Sync {
    /// Runs [`plan`] on the rows of the database and the live columns, and writes the new rows,
    /// in one transaction that holds the database's row lock, so two syncs of one database do
    /// not interleave. Returns the rows after the sync and what changed. A database without a
    /// `databases` row is `404`. `manifest` is that of [`plan_with_manifest`].
    async fn sync_with(
        &self,
        tenant: TenantId,
        node: NodeId,
        manifest: Option<&HashMap<String, DataClass>>,
        live: &[LiveColumn],
        now: OffsetDateTime,
    ) -> Result<(Vec<ColumnRow>, SyncOutcome)> {
        self.sync_change(tenant, node, manifest, live, RanChange::default(), now)
            .await
    }

    /// [`ColumnStore::sync_with`] after a schema change. A new or reset column of its `decided` is
    /// `secret` from the first moment ([`DecidedSecrets::apply`]), in the same transaction; its
    /// `moves` go to [`plan_with_manifest`].
    async fn sync_change(
        &self,
        tenant: TenantId,
        node: NodeId,
        manifest: Option<&HashMap<String, DataClass>>,
        live: &[LiveColumn],
        change: RanChange<'_>,
        now: OffsetDateTime,
    ) -> Result<(Vec<ColumnRow>, SyncOutcome)>;

    /// [`ColumnStore::sync_with`] without a manifest, for tests.
    #[cfg(test)]
    async fn sync(
        &self,
        tenant: TenantId,
        node: NodeId,
        live: &[LiveColumn],
        now: OffsetDateTime,
    ) -> Result<(Vec<ColumnRow>, SyncOutcome)> {
        self.sync_with(tenant, node, None, live, now).await
    }

    /// Like [`ColumnStore::sync_with`] for a restored database (card MAIL-1, DATABASES-2): runs
    /// [`plan_with_manifest`] and then gives the columns the `kept` classes ([`kept::apply_kept`]) as
    /// confirmations of the manifest version `version`, in the same transaction (`restorer`: the
    /// person who restores). Returns the columns whose class it raised.
    #[allow(clippy::too_many_arguments)]
    async fn keep_classes(
        &self,
        tenant: TenantId,
        node: NodeId,
        manifest: Option<&HashMap<String, DataClass>>,
        live: &[LiveColumn],
        kept: &[kept::KeptClass],
        restorer: UserId,
        version: VersionId,
        now: OffsetDateTime,
    ) -> Result<Vec<(ColumnRef, DataClass)>>;

    /// Every row of the database (live and dropped), sorted by schema, table and column.
    async fn list(&self, tenant: TenantId, node: NodeId) -> Result<Vec<ColumnRow>>;

    /// Stores `suggestion` as the newest suggestion of each live column of `columns`. A column
    /// that is not live is `422 validation_failed`, and nothing is written.
    async fn suggest(
        &self,
        tenant: TenantId,
        node: NodeId,
        columns: &[(ColumnRef, DataClass, String)],
        by: Actor,
        at: OffsetDateTime,
    ) -> Result<()>;

    /// Confirms the live columns (`ctx` is the person) as manifest version `version`, and
    /// writes the journal entry `database.columns_confirmed` on the node, in one transaction.
    /// A column that is not live is `422 validation_failed`, and nothing is written.
    async fn confirm(
        &self,
        ctx: &Context,
        node: NodeId,
        columns: &[(ColumnRef, DataClass)],
        version: VersionId,
    ) -> Result<(Vec<Confirmed>, ChangeInfo)> {
        self.confirm_with_approval(ctx, node, columns, version, None)
            .await
    }

    /// [`ColumnStore::confirm`] of the classes that a person decided with the approval
    /// `approval_id`, which the journal entry names (backlog D2-4).
    async fn confirm_with_approval(
        &self,
        ctx: &Context,
        node: NodeId,
        columns: &[(ColumnRef, DataClass)],
        version: VersionId,
        approval_id: Option<uuid::Uuid>,
    ) -> Result<(Vec<Confirmed>, ChangeInfo)>;

    /// The live columns that wait for a person (`Database.unconfirmed_columns`).
    async fn unconfirmed_count(&self, tenant: TenantId, node: NodeId) -> Result<i64>;

    /// The databases of every tenant, for the scheduled sync (a system scan).
    async fn databases(&self) -> Result<Vec<(TenantId, NodeId)>>;
}

/// `409 conflict`: the column rows of a new branch for a database that has rows already
/// ([`super::DatabaseStore::insert_branch`]).
pub fn seeded_already() -> Error {
    Error::api(
        ErrorCode::Conflict,
        "the columns of the database are recorded already",
    )
}

/// `422 validation_failed` for a column that the database does not have.
pub fn no_such_column(c: &ColumnRef, pointer: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            format!("the database has no column {}", data_class_key(c)),
        )
        .with_hint(pointer.to_owned()),
    )
}

/// The data of a `database.columns_confirmed` journal entry.
pub fn confirmed_data(
    version: VersionId,
    columns: &[Confirmed],
    approval_id: Option<uuid::Uuid>,
) -> Value {
    json!({
        "version_id": version,
        "approval_id": approval_id,
        "columns": columns.iter().map(|c| json!({
            "schema": c.column.schema,
            "table": c.column.table,
            "column": c.column.column,
            "class": class_name(c.class),
            "old_class": c.old_class.map(class_name),
        })).collect::<Vec<_>>(),
    })
}

/// The in-memory store. Its confirmations write the journal entry through the in-memory
/// journal and read the node's revision from the in-memory node store.
pub struct MemoryColumnStore {
    nodes: Arc<crate::nodes::memory::MemoryNodeStore>,
    journal: Arc<crate::journal::memory::MemoryJournal>,
    rows: Mutex<BTreeMap<(TenantId, NodeId), Vec<ColumnRow>>>,
}

impl MemoryColumnStore {
    pub fn new(
        nodes: Arc<crate::nodes::memory::MemoryNodeStore>,
        journal: Arc<crate::journal::memory::MemoryJournal>,
    ) -> Self {
        Self {
            nodes,
            journal,
            rows: Mutex::new(BTreeMap::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<(TenantId, NodeId), Vec<ColumnRow>>> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes `rows` as the whole set of rows of a database that has none: the rows of a new
    /// branch, copy or restore. Only [`super::MemoryDatabaseStore`] calls it, under its own lock, in
    /// `insert_branch` and `insert_with_columns` (which `insert_copy` uses). `409 conflict` when the
    /// database has rows, and nothing is written.
    pub(crate) fn put_new(&self, tenant: TenantId, node: NodeId, rows: &[ColumnRow]) -> Result<()> {
        let mut all = self.lock();
        if all.get(&(tenant, node)).is_some_and(|r| !r.is_empty()) {
            return Err(seeded_already());
        }
        all.insert((tenant, node), rows.to_vec());
        Ok(())
    }
}

fn find_live<'a>(rows: &'a mut [ColumnRow], c: &ColumnRef) -> Option<&'a mut ColumnRow> {
    rows.iter_mut().find(|r| r.is_live() && &r.column == c)
}

#[async_trait]
impl ColumnStore for MemoryColumnStore {
    async fn sync_change(
        &self,
        tenant: TenantId,
        node: NodeId,
        manifest: Option<&HashMap<String, DataClass>>,
        live: &[LiveColumn],
        change: RanChange<'_>,
        now: OffsetDateTime,
    ) -> Result<(Vec<ColumnRow>, SyncOutcome)> {
        let mut all = self.lock();
        let existing = all.get(&(tenant, node)).cloned().unwrap_or_default();
        let mut p = plan_with_manifest(&existing, manifest, live, change.moves, now);
        if let Some(decided) = change.decided {
            decided.apply(&mut p, now);
        }
        all.insert((tenant, node), p.rows.clone());
        Ok((p.rows, p.outcome))
    }

    #[allow(clippy::too_many_arguments)]
    async fn keep_classes(
        &self,
        tenant: TenantId,
        node: NodeId,
        manifest: Option<&HashMap<String, DataClass>>,
        live: &[LiveColumn],
        kept: &[kept::KeptClass],
        restorer: UserId,
        version: VersionId,
        now: OffsetDateTime,
    ) -> Result<Vec<(ColumnRef, DataClass)>> {
        let mut all = self.lock();
        let existing = all.get(&(tenant, node)).cloned().unwrap_or_default();
        let (rows, raised, _) =
            kept::plan_kept(&existing, manifest, live, kept, restorer, version, now);
        all.insert((tenant, node), rows);
        Ok(raised)
    }

    async fn list(&self, tenant: TenantId, node: NodeId) -> Result<Vec<ColumnRow>> {
        Ok(self
            .lock()
            .get(&(tenant, node))
            .cloned()
            .unwrap_or_default())
    }

    async fn suggest(
        &self,
        tenant: TenantId,
        node: NodeId,
        columns: &[(ColumnRef, DataClass, String)],
        by: Actor,
        at: OffsetDateTime,
    ) -> Result<()> {
        let mut all = self.lock();
        let mut rows = all.get(&(tenant, node)).cloned().unwrap_or_default();
        for (i, (c, class, reason)) in columns.iter().enumerate() {
            let row = find_live(&mut rows, c)
                .ok_or_else(|| no_such_column(c, &format!("/suggestions/{i}")))?;
            row.suggestion = Some(Suggestion {
                class: *class,
                reason: reason.clone(),
                by,
                at,
            });
        }
        all.insert((tenant, node), rows);
        Ok(())
    }

    async fn confirm_with_approval(
        &self,
        ctx: &Context,
        node: NodeId,
        columns: &[(ColumnRef, DataClass)],
        version: VersionId,
        approval_id: Option<uuid::Uuid>,
    ) -> Result<(Vec<Confirmed>, ChangeInfo)> {
        let by = crate::actor::require_user_actor(ctx)?;
        let revision = self
            .nodes
            .peek(node)
            .filter(|n| n.tenant_id == ctx.tenant)
            .map(|n| n.revision)
            .ok_or_else(|| Error::not_found("database"))?;
        let at = crate::now();
        let mut all = self.lock();
        let mut rows = all.get(&(ctx.tenant, node)).cloned().unwrap_or_default();
        let mut done = Vec::with_capacity(columns.len());
        for (i, (c, class)) in columns.iter().enumerate() {
            let row = find_live(&mut rows, c)
                .ok_or_else(|| no_such_column(c, &format!("/columns/{i}")))?;
            done.push(Confirmed {
                column: c.clone(),
                class: *class,
                old_class: row.confirmed.as_ref().map(|x| x.class),
            });
            row.retained_secret = false;
            row.confirmed = Some(Confirmation {
                class: *class,
                by,
                at,
                version,
            });
            row.unconfirmed_reason = None;
        }
        let e = self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(node),
                revision: Some(revision),
                event: EventType::DatabaseColumnsConfirmed,
                data: confirmed_data(version, &done, approval_id),
            },
        )?;
        all.insert((ctx.tenant, node), rows);
        Ok((
            done,
            ChangeInfo {
                seq: Some(e.seq),
                actor: e.actor,
                at: e.at,
            },
        ))
    }

    async fn unconfirmed_count(&self, tenant: TenantId, node: NodeId) -> Result<i64> {
        Ok(self
            .lock()
            .get(&(tenant, node))
            .map(|rows| {
                rows.iter()
                    .filter(|r| r.is_live() && r.confirmed.is_none())
                    .count() as i64
            })
            .unwrap_or(0))
    }

    async fn databases(&self) -> Result<Vec<(TenantId, NodeId)>> {
        Ok(self.lock().keys().copied().collect())
    }
}

// ----------------------------------------------------------------------------- answers

/// `ClassSuggestion`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ClassSuggestion {
    pub class: DataClass,
    pub reason: String,
    pub by: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// `DatabaseColumn`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DatabaseColumn {
    pub schema: String,
    pub table: String,
    pub column: String,
    #[serde(rename = "type")]
    pub data_type: String,
    /// The class that a reader of the table gets ([`resolved_classes`]; `personal` while
    /// unconfirmed, except for a column that follows its parent table).
    pub data_class: DataClass,
    pub confirmed_class: Option<DataClass>,
    pub confirmed_by: Option<UserId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed_by_display_name: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub confirmed_at: Option<OffsetDateTime>,
    pub suggestion: Option<ClassSuggestion>,
}

impl DatabaseColumn {
    fn of(
        row: &ColumnRow,
        names: &HashMap<uuid::Uuid, String>,
        classes: &HashMap<ColumnRef, DataClass>,
    ) -> Self {
        let confirmed_by = row.confirmed.as_ref().map(|c| c.by);
        Self {
            schema: row.column.schema.clone(),
            table: row.column.table.clone(),
            column: row.column.column.clone(),
            data_type: row.data_type.clone(),
            data_class: classes
                .get(&row.column)
                .copied()
                .unwrap_or_else(|| effective_class(row)),
            confirmed_class: row.confirmed.as_ref().map(|c| c.class),
            confirmed_by,
            confirmed_by_display_name: confirmed_by.and_then(|u| names.get(&u.0).cloned()),
            confirmed_at: row.confirmed.as_ref().map(|c| c.at),
            suggestion: row.suggestion.as_ref().map(|s| ClassSuggestion {
                class: s.class,
                reason: s.reason.clone(),
                by: s.by,
                at: s.at,
            }),
        }
    }
}

// ----------------------------------------------------------------------------- requests

/// One item of `SuggestColumnClassesRequest.suggestions`.
#[derive(Clone, Debug, Deserialize)]
pub struct SuggestItem {
    pub schema: String,
    pub table: String,
    pub column: String,
    pub class: DataClass,
    pub reason: String,
}

/// `SuggestColumnClassesRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct SuggestRequest {
    pub suggestions: Vec<SuggestItem>,
}

/// One item of `ConfirmColumnClassesRequest.columns`.
#[derive(Clone, Debug, Deserialize)]
pub struct ConfirmItem {
    pub schema: String,
    pub table: String,
    pub column: String,
    pub class: DataClass,
}

/// `ConfirmColumnClassesRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct ConfirmRequest {
    pub columns: Vec<ConfirmItem>,
}

fn invalid(message: impl Into<String>, hint: &str) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message).with_hint(hint.to_owned()))
}

/// The web URL of the Columns tab of a database (`docs/ux/ia.md`): IDs only (decision
/// 0004-20, C-16).
pub fn columns_page_url(public_url: &str, tenant: TenantId, node: NodeId) -> String {
    format!(
        "{}/t/{}/databases/{}/columns",
        public_url.trim_end_matches('/'),
        tenant,
        node
    )
}

/// `403 user_required` of `confirmColumnClasses` for an agent: the hint is the web URL of the
/// database's Columns tab, to give to its user.
pub fn confirm_user_required(public_url: &str, tenant: TenantId, node: NodeId) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::UserRequired,
            "only a person confirms the classes of columns; agents suggest them",
        )
        .with_hint(columns_page_url(public_url, tenant, node)),
    )
}

fn encode_cursor(c: &ColumnRef) -> Cursor {
    use base64::Engine as _;
    let text = serde_json::to_string(&[&c.schema, &c.table, &c.column]).unwrap_or_default();
    Cursor(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text))
}

fn decode_cursor(c: &Cursor) -> Result<ColumnRef> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c.0.as_bytes())
        .ok()
        .and_then(|b| serde_json::from_slice::<[String; 3]>(&b).ok())
        .map(|[schema, table, column]| ColumnRef {
            schema,
            table,
            column,
        })
        .ok_or_else(|| {
            Error::Api(
                ApiError::new(ErrorCode::BadRequest, "the cursor is not valid")
                    .with_hint("pass the next_cursor of the last page, or no cursor to start over"),
            )
        })
}

// -------------------------------------------------------------------------- the sync

/// The catalog sync of one database ([`CatalogSync`] of `ruum-dbengine`). Pass it to
/// `DatabaseEngine::apply_migration` or `sync_lens` (cards D-2, Q-1 and the `classes_changed`
/// of Q-2 and Q-3), then call [`ColumnSync::finish`].
pub struct ColumnSync {
    service: DatabaseService,
    tenant: TenantId,
    node: NodeId,
    schema: &'static str,
    changed: AtomicBool,
    decided: Option<DecidedSecrets>,
    /// The moves of the change that runs, until a sync after its commit stored them: a second sync
    /// of this value (a lens that is built again) must not move the names twice.
    moves: Mutex<Option<NameMoves>>,
    /// The change is committed ([`CatalogSync::up_committed`]).
    committed: AtomicBool,
}

#[async_trait]
impl CatalogSync for ColumnSync {
    fn up_committed(&self) {
        self.committed.store(true, Ordering::SeqCst);
    }

    async fn sync(&self, catalog: &Catalog) -> std::result::Result<LensSpec, EngineError> {
        Ok(lens_spec(&self.sync_rows(catalog).await?))
    }
}

impl ColumnSync {
    /// Stores the `secret` columns that a person decided with the migration of this sync.
    pub(crate) fn deciding(&mut self, decided: DecidedSecrets) {
        self.decided = Some(decided);
    }

    /// The renames and drops of the change that runs next, on an engine without column identity.
    pub(crate) fn moving(&mut self, moves: Option<NameMoves>) {
        self.moves = Mutex::new(moves);
    }

    fn moves(&self) -> std::sync::MutexGuard<'_, Option<NameMoves>> {
        self.moves.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`CatalogSync::sync`] with the rows of the database after the sync as the answer.
    pub(crate) async fn sync_rows(
        &self,
        catalog: &Catalog,
    ) -> std::result::Result<Vec<ColumnRow>, EngineError> {
        // A change that was rolled back moved nothing.
        let moves = if self.committed.load(Ordering::SeqCst) {
            self.moves().clone()
        } else {
            None
        };
        match self
            .service
            .sync_catalog(
                self.tenant,
                self.node,
                self.schema,
                catalog,
                RanChange {
                    decided: self.decided.as_ref(),
                    moves: moves.as_ref(),
                },
            )
            .await
        {
            Ok((rows, outcome)) => {
                if moves.is_some() {
                    *self.moves() = None;
                }
                if outcome.classes_changed() {
                    self.changed.store(true, Ordering::SeqCst);
                }
                Ok(rows)
            }
            Err(e) => Err(EngineError::CatalogSync(
                crate::providers::store::error_text(&e),
            )),
        }
    }

    /// Whether a sync of this value changed the classes.
    pub fn changed(&self) -> bool {
        self.changed.load(Ordering::SeqCst)
    }

    /// Calls `MaskingRules::classes_changed` when a sync of this value changed the classes.
    /// Call it after the engine call returned (not from inside `classes_changed`, which rebuilds
    /// the lens with this sync already).
    pub async fn finish(&self) -> Result<()> {
        if self.changed.swap(false, Ordering::SeqCst) {
            // First: an error of the lens must not keep the roles.
            self.service
                .end_outdated_roles(self.tenant, self.node)
                .await;
            self.service
                .deps
                .masking
                .classes_changed(self.tenant, self.node)
                .await?;
        }
        Ok(())
    }
}

/// Syncs the catalog of every database every `every`, as a task of the server. One failed
/// database does not stop the round.
pub async fn run_scheduled_sync(service: Arc<DatabaseService>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let s = service.clone();
        match tokio::spawn(async move { s.sync_all_columns().await }).await {
            Ok(Ok(n)) => tracing::debug!(databases = n, "catalog sync round"),
            Ok(Err(e)) => tracing::warn!(error = %e, "the catalog sync failed a round"),
            Err(e) => tracing::warn!(error = %e, "the catalog sync round panicked"),
        }
    }
}

// -------------------------------------------------------------------------- the service

impl DatabaseService {
    /// A [`ColumnSync`] of a database of the engine `engine` (for D-2 and Q-1).
    pub fn column_sync(&self, tenant: TenantId, node: NodeId, engine: EngineKind) -> ColumnSync {
        ColumnSync {
            service: self.clone(),
            tenant,
            node,
            schema: user_schema(engine),
            changed: AtomicBool::new(false),
            decided: None,
            moves: Mutex::new(None),
            committed: AtomicBool::new(false),
        }
    }

    /// The live columns that wait for a person (`Database.unconfirmed_columns`).
    pub async fn unconfirmed_columns(&self, tenant: TenantId, node: NodeId) -> Result<i64> {
        self.deps.columns.unconfirmed_count(tenant, node).await
    }

    /// Records `catalog` (the schema `schema` only) in the store and removes the stale keys of
    /// `data_classes`. Returns the rows and what changed. Calls no `classes_changed`.
    async fn sync_catalog(
        &self,
        tenant: TenantId,
        node: NodeId,
        schema: &str,
        catalog: &Catalog,
        change: RanChange<'_>,
    ) -> Result<(Vec<ColumnRow>, SyncOutcome)> {
        let live = live_columns(catalog, schema);
        let unfit = live.iter().filter(|l| !fits_store(&l.column)).count();
        if unfit > 0 {
            // The names stay out of the log: they are the tenant's.
            tracing::warn!(
                %tenant,
                %node,
                columns = unfit,
                "columns with a name over 63 characters (or empty) get no class row; they count as personal"
            );
        }
        // The manifest matters for each column that goes away or gets another name (it can be the
        // only place that says `secret`), for a column of a child table, which can follow its parent,
        // and for a computed column, which stays `secret` when only its definition changed.
        let manifest = crate::privacy::postgres::head_classes(self, tenant, node).await?;
        let (rows, outcome) = self
            .deps
            .columns
            .sync_change(tenant, node, Some(&manifest), &live, change, crate::now())
            .await?;
        if let Err(e) = self.remove_stale_keys(tenant, node, &rows).await {
            // The store holds the truth; the next sync removes the keys (see the module docs).
            tracing::warn!(
                %tenant,
                %node,
                error = %crate::providers::store::error_text(&e),
                "could not remove reset classes from the manifest"
            );
        }
        Ok((rows, outcome))
    }

    /// Reads the engine catalog of a database and syncs it ([`ColumnSync`]); calls
    /// `classes_changed` when the classes changed. A database without a `databases` row (still
    /// provisioning) has no columns yet: nothing happens.
    pub async fn sync_columns(&self, tenant: TenantId, node: NodeId) -> Result<SyncOutcome> {
        let Some(row) = self.deps.store.get(tenant, node).await? else {
            return Ok(SyncOutcome::default());
        };
        let engine = self
            .deps
            .engines
            .get(row.engine)
            .cloned()
            .ok_or_else(|| super::engine_not_available(row.engine))?;
        // A restore, a migration or a publish holds this lock. Without it, a catalog that was read
        // before a restore could be written after it, and would clear the classes that the restore
        // kept (card MAIL-1, DATABASES-2). A busy database is synced by what runs on it, or later.
        let lock = self
            .deps
            .store
            .lock_migrations(tenant, node, super::migrations::SWEEP_LOCK_WAIT)
            .await?;
        let catalog = engine.catalog(&row.database_ref()).await.map_err(|e| {
            tracing::warn!(%tenant, %node, error = %e, "could not read the catalog");
            Error::Internal("could not read the catalog of the database".into())
        })?;
        let schema = user_schema(engine.kind());
        let (_, outcome) = self
            .sync_catalog(tenant, node, schema, &catalog, RanChange::default())
            .await?;
        drop(lock);
        if outcome.classes_changed() {
            self.end_outdated_roles(tenant, node).await;
            self.deps.masking.classes_changed(tenant, node).await?;
        }
        Ok(outcome)
    }

    /// Syncs every database ([`run_scheduled_sync`]). Returns how many it synced.
    pub async fn sync_all_columns(&self) -> Result<usize> {
        let mut n = 0;
        for (tenant, node) in self.deps.columns.databases().await? {
            match self.sync_columns(tenant, node).await {
                Ok(_) => n += 1,
                Err(e) => tracing::warn!(
                    %tenant,
                    %node,
                    error = %crate::providers::store::error_text(&e),
                    "the catalog sync of a database failed"
                ),
            }
            // A class that became stricter reaches the masked branches of the database, also
            // when the change came by the manifest or a try right after it failed (card MAIL-1,
            // DATABASES-4).
            if let Err(e) = self.raise_branches(tenant, node).await {
                tracing::warn!(
                    %tenant,
                    %node,
                    error = %crate::providers::store::error_text(&e),
                    "the branches of a database could not be read"
                );
            }
        }
        Ok(n)
    }

    /// Removes the keys of `data_classes` that the rows do not back ([`stale_keys`]), with a
    /// new manifest version by the system.
    async fn remove_stale_keys(
        &self,
        tenant: TenantId,
        node: NodeId,
        rows: &[ColumnRow],
    ) -> Result<()> {
        let ctx = system_ctx(tenant);
        self.write_data_classes(
            &ctx,
            node,
            "classes reset by the catalog sync",
            None,
            false,
            |dc| {
                let stale = stale_keys(dc, rows);
                for k in &stale {
                    dc.remove(k);
                }
                !stale.is_empty()
            },
        )
        .await
        .map(|_| ())
    }

    /// Writes a new manifest version whose `data_classes` `edit` changed (or always, for a
    /// confirmation), then lets the provider apply it, as `updateDatabaseManifest` does.
    /// `None` when `edit` changed nothing and `always` is false. A manifest that another write
    /// changed in between is read again (up to three times) unless `if_revision` is set.
    async fn write_data_classes(
        &self,
        ctx: &Context,
        id: NodeId,
        label: &str,
        if_revision: Option<i64>,
        always: bool,
        edit: impl Fn(&mut Map<String, Value>) -> bool,
    ) -> Result<Option<Written<VersionId>>> {
        let d = &self.deps;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let row = self.typed_row(ctx.tenant, id).await?;
            let current = d
                .store
                .manifest(ctx.tenant, row.desired_version)
                .await?
                .ok_or_else(|| Error::Internal(format!("database {id} has no manifest")))?;
            let mut next = super::manifest::normalize(&current);
            let changed = match next
                .as_object_mut()
                .and_then(|o| o.get_mut("data_classes"))
                .and_then(Value::as_object_mut)
            {
                Some(dc) => edit(dc),
                None => return Err(Error::Internal("a manifest without data_classes".into())),
            };
            if !changed && !always {
                return Ok(None);
            }
            let manifest = super::manifest::check(&next, Some(&current), false)?;
            match d
                .store
                .put_manifest(
                    ctx,
                    id,
                    &manifest,
                    Some(label),
                    row.desired_version,
                    if_revision,
                )
                .await
            {
                Err(Error::Api(e))
                    if e.code == ErrorCode::Conflict
                        && if_revision.is_none()
                        && attempt < 3
                        && e.message == super::manifest_changed().to_api().message =>
                {
                    continue;
                }
                Err(e) => return Err(e),
                Ok(w) => {
                    let apply = ApplyManifestRequest {
                        tenant_id: ctx.tenant,
                        version_id: w.value,
                        manifest,
                        previous_version_id: row.observed_version.unwrap_or(row.desired_version),
                        by: ctx.actor.into(),
                    };
                    let delivery =
                        crate::providers::reconciler::apply_delivery_id(ctx.tenant, id, w.value);
                    use crate::providers::Provider;
                    let applied =
                        OWN_CLASSES_WRITE.scope((), d.provider.apply_manifest(delivery, id, apply));
                    match applied.await {
                        Ok(reply) => self.store_status(ctx.tenant, reply.into_inner()).await,
                        Err(e) => tracing::warn!(
                            tenant = %ctx.tenant,
                            node = %id,
                            error = %crate::providers::store::error_text(&e),
                            "applyManifest failed; the reconciler tries again"
                        ),
                    }
                    return Ok(Some(w));
                }
            }
        }
    }

    /// Syncs on demand before an operation of this area. A catalog that cannot be read does
    /// not fail a read: the stored rows answer.
    async fn sync_for_request(&self, tenant: TenantId, node: NodeId) {
        if let Err(e) = self.sync_columns(tenant, node).await {
            tracing::warn!(
                %tenant,
                %node,
                error = %crate::providers::store::error_text(&e),
                "the catalog sync before a request failed"
            );
        }
    }

    async fn column_names(
        &self,
        tenant: TenantId,
        rows: &[&ColumnRow],
    ) -> Result<HashMap<uuid::Uuid, String>> {
        let ids: Vec<uuid::Uuid> = rows
            .iter()
            .filter_map(|r| r.confirmed.as_ref().map(|c| c.by.0))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(self
            .deps
            .tenants
            .principal_names(tenant, &ids)
            .await?
            .into_iter()
            .map(|(id, n)| (id, n.display_name))
            .collect())
    }

    /// `listDatabaseColumns`: `view`; the live columns, sorted by schema, table and column;
    /// `unconfirmed_only` lists only the columns that wait for a person.
    pub async fn list_columns(
        &self,
        ctx: &Context,
        id: NodeId,
        unconfirmed_only: bool,
        page: PageRequest,
    ) -> Result<Page<DatabaseColumn>> {
        refuse_share_link(ctx)?;
        self.database_node(ctx, id).await?;
        self.sync_for_request(ctx.tenant, id).await;
        let after = page.cursor.as_ref().map(decode_cursor).transpose()?;
        let limit = page.limit() as usize;
        let rows = self.deps.columns.list(ctx.tenant, id).await?;
        let mut items: Vec<&ColumnRow> = rows
            .iter()
            .filter(|r| r.is_live())
            .filter(|r| !unconfirmed_only || r.confirmed.is_none())
            .filter(|r| after.as_ref().is_none_or(|a| &r.column > a))
            .collect();
        items.sort_by(|a, b| a.column.cmp(&b.column));
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|r| encode_cursor(&r.column))
        } else {
            None
        };
        let names = self.column_names(ctx.tenant, &items).await?;
        let classes: HashMap<ColumnRef, DataClass> =
            resolved_classes(&rows, None).into_iter().collect();
        Ok(Page {
            items: items
                .into_iter()
                .map(|r| DatabaseColumn::of(r, &names, &classes))
                .collect(),
            next_cursor,
        })
    }

    /// `suggestColumnClasses`: `edit` (agents too); stores the newest suggestion of each column
    /// with the actor and `on_behalf_of`, and writes an audit entry
    /// (`database.columns_suggested`). Never changes an effective class.
    pub async fn suggest_columns(
        &self,
        ctx: &Context,
        audit: &dyn AuditLog,
        id: NodeId,
        req: SuggestRequest,
    ) -> Result<Vec<DatabaseColumn>> {
        refuse_share_link(ctx)?;
        let d = &self.deps;
        self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::Edit).await?;
        if !(1..=500).contains(&req.suggestions.len()) {
            return Err(invalid("suggestions has 1 to 500 items", "/suggestions"));
        }
        let mut seen = HashSet::new();
        let mut columns = Vec::with_capacity(req.suggestions.len());
        for (i, s) in req.suggestions.into_iter().enumerate() {
            if !(1..=500).contains(&s.reason.chars().count()) {
                return Err(invalid(
                    "a reason has 1 to 500 characters",
                    &format!("/suggestions/{i}/reason"),
                ));
            }
            let c = ColumnRef {
                schema: s.schema,
                table: s.table,
                column: s.column,
            };
            if !seen.insert(c.clone()) {
                return Err(invalid(
                    "a column is named twice",
                    &format!("/suggestions/{i}"),
                ));
            }
            columns.push((c, s.class, s.reason));
        }
        self.sync_for_request(ctx.tenant, id).await;
        let rows = d.columns.list(ctx.tenant, id).await?;
        for (i, (c, _, _)) in columns.iter().enumerate() {
            if !rows.iter().any(|r| r.is_live() && &r.column == c) {
                return Err(no_such_column(c, &format!("/suggestions/{i}")));
            }
        }
        // The audit entry first: a suggestion is never stored without one. Names and classes
        // only; never a value.
        audit
            .record(
                ctx,
                NewAuditEntry::new("database.columns_suggested")
                    .target("node", id)
                    .data(json!({
                        "columns": columns.iter().map(|(c, class, _)| json!({
                            "schema": c.schema,
                            "table": c.table,
                            "column": c.column,
                            "class": class_name(*class),
                        })).collect::<Vec<_>>(),
                    })),
            )
            .await?;
        d.columns
            .suggest(ctx.tenant, id, &columns, ctx.actor, crate::now())
            .await?;
        let rows = d.columns.list(ctx.tenant, id).await?;
        let picked: Vec<&ColumnRow> = columns
            .iter()
            .filter_map(|(c, _, _)| rows.iter().find(|r| r.is_live() && &r.column == c))
            .collect();
        let names = self.column_names(ctx.tenant, &picked).await?;
        let classes: HashMap<ColumnRef, DataClass> =
            resolved_classes(&rows, None).into_iter().collect();
        Ok(picked
            .into_iter()
            .map(|r| DatabaseColumn::of(r, &names, &classes))
            .collect())
    }

    /// `confirmColumnClasses`: users only (an agent gets `403 user_required` with the web URL
    /// of the Columns tab), `manage`. A new manifest version with the confirmed `data_classes`,
    /// then the confirmation and `database.columns_confirmed` in one transaction, then
    /// `MaskingRules::classes_changed`. Answers the database and the change of the journal
    /// entry.
    pub async fn confirm_columns(
        &self,
        ctx: &Context,
        public_url: &str,
        id: NodeId,
        req: ConfirmRequest,
        if_revision: Option<i64>,
    ) -> Result<Written<super::Database>> {
        self.confirm_all(ctx, public_url, id, req, if_revision, None, true)
            .await
    }

    /// [`Self::confirm_columns`] for a migration that holds the migration lock of the database and has
    /// synced its columns: a sync here would wait for that same lock until it gives up. `approval_id`
    /// is the approval whose decision these classes are.
    pub(in crate::databases) async fn confirm_columns_locked(
        &self,
        ctx: &Context,
        id: NodeId,
        req: ConfirmRequest,
        approval_id: Option<uuid::Uuid>,
    ) -> Result<Written<super::Database>> {
        self.confirm_all(ctx, "", id, req, None, approval_id, false)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn confirm_all(
        &self,
        ctx: &Context,
        public_url: &str,
        id: NodeId,
        req: ConfirmRequest,
        if_revision: Option<i64>,
        approval_id: Option<uuid::Uuid>,
        sync: bool,
    ) -> Result<Written<super::Database>> {
        refuse_share_link(ctx)?;
        if !ctx.actor.is_user() || ctx.scope.is_some() {
            return Err(confirm_user_required(public_url, ctx.tenant, id));
        }
        let d = &self.deps;
        let node = self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::Manage).await?;
        if node.trashed_at.is_some() {
            return Err(super::in_trash());
        }
        if !(1..=2000).contains(&req.columns.len()) {
            return Err(invalid("columns has 1 to 2000 items", "/columns"));
        }
        let mut seen = HashSet::new();
        let mut columns = Vec::with_capacity(req.columns.len());
        for (i, c) in req.columns.into_iter().enumerate() {
            let col = ColumnRef {
                schema: c.schema,
                table: c.table,
                column: c.column,
            };
            if !seen.insert(col.clone()) {
                return Err(invalid("a column is named twice", &format!("/columns/{i}")));
            }
            columns.push((col, c.class));
        }
        if sync {
            self.sync_for_request(ctx.tenant, id).await;
        }
        let rows = d.columns.list(ctx.tenant, id).await?;
        for (i, (c, _)) in columns.iter().enumerate() {
            if !rows.iter().any(|r| r.is_live() && &r.column == c) {
                return Err(no_such_column(c, &format!("/columns/{i}")));
            }
        }
        let keys: Vec<(String, DataClass)> = columns
            .iter()
            .map(|(c, class)| (data_class_key(c), *class))
            .collect();
        let written = self
            .write_data_classes(ctx, id, "classes confirmed", if_revision, true, |dc| {
                for (k, class) in &keys {
                    dc.insert(k.clone(), Value::String(class_name(*class).into()));
                }
                true
            })
            .await?
            .ok_or_else(|| Error::Internal("a confirmation wrote no manifest".into()))?;
        let (_, change) = d
            .columns
            .confirm_with_approval(ctx, id, &columns, written.value, approval_id)
            .await?;
        // Before the lens: a lens that cannot be rebuilt answers an error here, and the class is
        // stored already.
        self.end_outdated_roles(ctx.tenant, id).await;
        d.masking.classes_changed(ctx.tenant, id).await?;
        // The confirmation is stored: a branch that cannot follow now follows with the scheduled
        // sync (card MAIL-1, DATABASES-4).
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
        Ok(Written { value: db, change })
    }
}
