//! The statements of an agent that wait for a person (card A2W; contract `queryDatabase`, "Agent
//! writes"): a `TRUNCATE`, a `DELETE` or `UPDATE` without `WHERE`, a `DROP` and every other schema
//! change. [`super::query_at`] calls these parts; the approvals themselves are in
//! [`crate::databases::access::approvals`].
//!
//! # What an approval binds
//!
//! The keyed hash of the approval binds the agent, the database, the statement as sent, its
//! parameters and the *form* of the tables that the statement can mean ([`schema_fingerprint`]).
//! The person decides about that form. When a table was replaced by a view, a column was renamed
//! or got another type, or a table was dropped and made again, the same text gives another hash
//! and the call gets `409`; the agent asks again and the person sees a new request.
//!
//! A write to a view changes the table below it, so the views count with the tables they read
//! ([`named_views`]).
//!
//! The bound of this check: the server reads the catalog right before it takes the approval, so a
//! schema change that commits in the moment between that read and the locks of the statement is
//! not seen. It also does not see what the catalog of the engine does not hold: a changed
//! function, trigger, sequence, index or constraint; on SQLite (no OIDs) a table that was dropped
//! and made again with the same form. Tenant code never runs in an agent's row
//! write on a live database (decision 0004-38, checked by the engine in the transaction). The
//! search path is fixed per role by the engine, so a statement cannot change it. `TRUNCATE` is
//! checked by the engine under the locks of the tables
//! ([`DatabaseEngine::truncate_tables`]).

use super::postgres_mask::{ClassMap, VIEW_LIMITS};
use super::rules::{self, Refusal, RefusalCode, RowCode, SecretReach};
use super::{AgentAccess, own_schema, refusal_error};
use crate::actor::Context;
use crate::authz::{self, Role};
use crate::databases::access::approvals::ApprovalReason;
use crate::databases::{DatabaseRow, DatabaseService};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use ruum_dbengine::{
    Catalog, CatalogTable, CodeSites, DatabaseEngine, DatabaseRef, EngineKind, ForeignKey,
    PseudonymKey, RelationKind, RoleKind, RoleRef, StatementMode, StatementRequest, Value,
    ViewDefinition,
};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::time::Instant;

/// The most time that the row count of a request takes, for all of its tables together.
const ESTIMATE_TIMEOUT: Duration = Duration::from_secs(2);

/// What the agent does after an approval was used up by a run that failed.
pub const HINT_ASK_AGAIN: &str =
    "send the request again without approval_id to ask for a new approval";

/// The hint of a refused `TRUNCATE` of an agent.
pub const HINT_DELETE_FROM: &str =
    "use DELETE FROM <table>, or TRUNCATE <table>, <table> with plain table names and no option";

/// `422` for a `TRUNCATE` that an agent never runs: the engine empties the tables as their owner,
/// so it takes only tables where nothing else can happen
/// ([`DatabaseEngine::truncate_tables`]).
pub fn truncate_refusal() -> Refusal {
    Refusal {
        code: RefusalCode::StatementNotAllowed,
        message: "an agent empties only plain tables with TRUNCATE: no CASCADE or other option, \
                  no table with triggers, partitions or child tables, and no table that another \
                  table refers to; nothing ran"
            .into(),
        hint: Some(HINT_DELETE_FROM.into()),
    }
}

/// The hint of [`check_secret_reach`].
pub const HINT_SECRET_REACH: &str = "a person with manage makes this change; to copy rows, create \
     the table with its columns and use INSERT ... SELECT without the secret column";

/// The hint of [`check_code_reach`].
pub const HINT_CODE_REACH: &str = "a person with manage makes this change; leave the function and the \
     tables with such a trigger, default or check out of it";

/// The classes of the database's columns as they are now.
pub async fn classes_now(
    svc: &DatabaseService,
    tenant: TenantId,
    id: NodeId,
    engine: EngineKind,
) -> Result<ClassMap> {
    let typed = svc.typed_row(tenant, id).await?;
    let manifest = svc
        .deps()
        .store
        .manifest(tenant, typed.desired_version)
        .await?
        .ok_or_else(|| Error::Internal(format!("database {id} has no manifest")))?;
    super::class_map_of(svc, tenant, id, engine, &manifest).await
}

/// `403 class_read_required` for a schema change (or a migration) of an agent that could give the
/// values of a `secret` column a place without a class: a new column counts as `personal` until a
/// person confirms it, and an agent with `read_personal` reads that. (A renamed `secret` column stays
/// `secret`, card A2W-2; the rename is refused all the same, because it takes the class that a person
/// confirmed.) The
/// change runs as the owner, so the lens does not help. The dialog cannot show it, so no person
/// is asked. Refuses too much rather than too little:
///
/// - a statement that fills a table or a column (`CREATE TABLE AS`, `SELECT INTO`, a materialized
///   view, `USING`, a generated column) or makes code: when any column of the database is `secret`
///   (a view or a function can bring its values);
/// - a rename or a retype: when a table that it can mean has one;
/// - rows in a migration: the same, or when it can mean a view, also a materialized one (`db`; without it, any column).
/// - code that the database had already ([`check_code_reach`]), with `db`.
pub async fn check_secret_reach(
    engine: EngineKind,
    sql: &str,
    classes: &ClassMap,
    db: Option<(&dyn DatabaseEngine, &DatabaseRef)>,
) -> Result<()> {
    if !classes.has_secret(None) {
        return Ok(());
    }
    let text = sql.to_string();
    let (reach, words) = tokio::task::spawn_blocking(move || {
        let words = rules::statement_words(engine, &text);
        (rules::secret_reach(engine, &text), words)
    })
    .await
    .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?;
    let refused = match (reach, db) {
        (SecretReach::Nothing, _) => false,
        (SecretReach::Names, _) => classes.has_secret(Some(&words)),
        (SecretReach::Rows, Some((e, db))) => {
            classes.has_secret(Some(&words)) || {
                let catalog = e
                    .catalog(db)
                    .await
                    .map_err(|e| super::engine_problem(e, false))?;
                catalog.tables.iter().any(|t| {
                    t.kind != RelationKind::Table && words.contains(&t.name.to_lowercase())
                })
            }
        }
        (SecretReach::Rows, None) | (SecretReach::Everything, _) => true,
    };
    if !refused {
        return match db {
            Some((e, db)) => check_code_reach(engine, sql, classes, e, db).await,
            None => Ok(()),
        };
    }
    Err(Error::Api(
        ApiError::new(
            ErrorCode::ClassReadRequired,
            "this change could copy the values of a secret column, or give the column a new name \
             or type, and the result would not be secret; nothing ran",
        )
        .with_hint(HINT_SECRET_REACH),
    ))
}

/// `403 class_read_required` for a schema change or a migration of an agent that can start a function
/// which the database had before, while a column is `secret` (backlog T-573). The function runs as the
/// owner and can write the values of the column anywhere; neither the change nor its approval shows
/// that, so, as in [`check_secret_reach`], no person is asked. Refused:
///
/// - a change that names such a function where it can be a call ([`rules::called_names`]);
/// - rows, a rename or a retype in a table where a write starts one (a trigger, a rule, a default, a
///   check, an index), also in the tables that the change goes on to through foreign keys and in child
///   tables. A schema change that writes a table again or checks its rows counts as well, and a new or
///   checked foreign key also in the table that it refers to. A write of rows counts there when an
///   index or a check calls one ([`rules::row_code`], [`CodeSites::planned`]);
/// - when an operator, a cast, a type or the key of a partitioned table calls one: every change but a
///   drop, a comment and a view;
/// - when the database has an event trigger: every change.
///
/// Not refused: a trigger that only stamps the new row (`updated_at`), and a change that reaches none
/// of them. The functions of the allow-listed extensions are not the tenant's and do not count.
pub async fn check_code_reach(
    engine: EngineKind,
    sql: &str,
    classes: &ClassMap,
    e: &dyn DatabaseEngine,
    db: &DatabaseRef,
) -> Result<()> {
    let secret = classes.has_secret(None);
    if !secret {
        return Ok(());
    }
    let sites = e
        .code_sites(db)
        .await
        .map_err(|e| super::engine_problem(e, false))?;
    if sites.is_empty() {
        return Ok(());
    }
    let text = sql.to_string();
    let (reach, rows, words, called) = tokio::task::spawn_blocking(move || {
        (
            rules::secret_reach(engine, &text),
            rules::row_code(engine, &text),
            rules::statement_words(engine, &text),
            rules::called_names(engine, &text),
        )
    })
    .await
    .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?;
    let starts = match starts_code(&sites, reach, rows, called.as_ref()) {
        Some(starts) => starts,
        None => {
            let catalog = e
                .catalog(db)
                .await
                .map_err(|e| super::engine_problem(e, false))?;
            reaches_code(&sites, &words, &catalog, rows)
        }
    };
    if !starts {
        return Ok(());
    }
    Err(Error::Api(
        ApiError::new(
            ErrorCode::ClassReadRequired,
            "this change can start a function that the database has already (by its name, or through \
             a trigger, a default or a check of a table), and such a function can read a secret \
             column; nothing ran",
        )
        .with_hint(HINT_CODE_REACH),
    ))
}

/// Whether a change starts a function of the database, as far as its words say; `None` when the tables
/// that it names decide ([`reaches_code`]). `rows`: see [`rules::row_code`].
fn starts_code(
    sites: &CodeSites,
    reach: SecretReach,
    rows: RowCode,
    called: Option<&BTreeSet<String>>,
) -> Option<bool> {
    if sites.events {
        return Some(true);
    }
    let Some(called) = called else {
        return Some(false);
    };
    // `Everything`: the words do not say all. A migration never comes so far (`check_secret_reach`).
    if sites.anywhere
        || reach == SecretReach::Everything
        || sites
            .functions
            .iter()
            .any(|f| called.contains(&f.to_lowercase()))
    {
        return Some(true);
    }
    (reach == SecretReach::Nothing && rows == RowCode::Nothing).then_some(false)
}

/// Whether a change of a table that `words` can mean starts code. In every schema: a change can name a
/// table with its schema. Postgres looks into the tables that such a table refers to with queries of
/// its own; `rows` says what counts there ([`rules::row_code`]).
fn reaches_code(
    sites: &CodeSites,
    words: &BTreeSet<String>,
    catalog: &Catalog,
    rows: RowCode,
) -> bool {
    let has = |code: &BTreeSet<u32>, t: &CatalogTable| t.oid.is_none_or(|oid| code.contains(&oid));
    let named = |t: &CatalogTable| words.contains(&t.name.to_lowercase());
    let reached: Vec<&CatalogTable> = reached_relations(catalog, named).collect();
    if reached.iter().any(|t| has(&sites.relations, t)) {
        return true;
    }
    let there = match rows {
        RowCode::Nothing | RowCode::Own => return false,
        RowCode::Referred => &sites.planned,
        RowCode::Both => &sites.relations,
    };
    referred_tables(catalog, &reached)
        .iter()
        .any(|t| has(there, t))
}

/// The tables that `from` refer to with a foreign key, and their child tables at every depth.
fn referred_tables<'a>(catalog: &'a Catalog, from: &[&CatalogTable]) -> Vec<&'a CatalogTable> {
    let names: BTreeSet<(&str, &str)> = from
        .iter()
        .flat_map(|t| &t.foreign_keys)
        .map(|f| (f.references_schema.as_str(), f.references_table.as_str()))
        .collect();
    let mut found: Vec<&CatalogTable> = catalog
        .tables
        .iter()
        .filter(|t| names.contains(&(t.schema.as_str(), t.name.as_str())))
        .collect();
    let mut oids: BTreeSet<u32> = found.iter().filter_map(|t| t.oid).collect();
    loop {
        let more: Vec<&CatalogTable> = catalog
            .tables
            .iter()
            .filter(|t| t.oid.is_some_and(|oid| !oids.contains(&oid)))
            .filter(|t| t.parents.iter().any(|p| oids.contains(p)))
            .collect();
        if more.is_empty() {
            return found;
        }
        oids.extend(more.iter().filter_map(|t| t.oid));
        found.extend(more);
    }
}

/// The definitions of the views that a statement names and of the views that they read, for
/// [`schema_fingerprint`].
pub async fn named_views(
    engine: &dyn DatabaseEngine,
    kind: EngineKind,
    db: &DatabaseRef,
    sql: &str,
    catalog: &Catalog,
) -> Result<Vec<ViewDefinition>> {
    let words = rules::statement_words(kind, sql);
    let names: Vec<String> = catalog
        .tables
        .iter()
        .filter(|t| t.kind == RelationKind::View && t.schema == own_schema(kind))
        .filter(|t| words.contains(&t.name.to_lowercase()))
        .map(|t| t.name.clone())
        .collect();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let views = engine
        .view_definitions(db, &names, VIEW_LIMITS)
        .await
        .map_err(|e| super::engine_problem(e, false))?;
    check_views_are_read(kind, &views)?;
    Ok(views)
}

/// On SQLite only the text tells that a view was made again (the catalog of Postgres has a hash of
/// each definition), so a statement on a view that is too large to read is refused.
fn check_views_are_read(kind: EngineKind, views: &[ViewDefinition]) -> Result<()> {
    if kind == EngineKind::Sqlite && views.iter().any(|v| v.sql.is_empty()) {
        return Err(refusal_error(Refusal {
            code: RefusalCode::StatementNotAllowed,
            message:
                "the views of this statement are too large to bind to an approval; nothing ran"
                    .into(),
            hint: Some("name the tables below the view, or ask a person with edit".into()),
        })
        .into());
    }
    Ok(())
}

/// The checks of an agent's schema change that the person could not judge from the dialog: the
/// dialog shows the statement without its literals (decision 0004-24), so a statement with a text
/// or a number in it (a default, the length of a type, a view that filters on a value) goes through
/// `applyDatabaseMigration`, where a person with `manage` reads it as sent. The rule for catalog
/// text is the one of an agent's migration.
///
/// A table with `LIKE`, `INHERITS` or `PARTITION OF` is refused: it takes defaults that the dialog does not
/// show and the fingerprint does not bind.
///
/// `CASCADE` is refused: it takes objects along that the statement does not name, so the person
/// would not see what the statement touches.
pub async fn check_schema_change(engine: EngineKind, sql: &str, hides_literal: bool) -> Result<()> {
    if rules::drops_with_cascade(engine, sql) {
        return Err(refusal_error(Refusal {
            code: RefusalCode::StatementNotAllowed,
            message: "an agent's schema change takes no CASCADE: the approval cannot show what \
                      else it would drop; nothing ran"
                .into(),
            hint: Some("drop the dependent objects first, each with its own statement".into()),
        })
        .into());
    }
    if hides_literal {
        return Err(refusal_error(Refusal {
            code: RefusalCode::StatementNotAllowed,
            message: "this schema change holds a text or a number (or, on SQLite, a name in double quotes) \
                      that the approval cannot show to a person; nothing ran"
                .into(),
            hint: Some("send it as a migration (applyDatabaseMigration)".into()),
        })
        .into());
    }
    let sql = sql.to_string();
    let refusal = tokio::task::spawn_blocking(move || {
        if rules::copies_defaults(engine, &sql) {
            return Some((0, takes_defaults_refusal()));
        }
        rules::migration_catalog_text_refusal(engine, &sql)
    })
    .await
    .map_err(|e| Error::Internal(format!("the statement check stopped: {e}")))?;
    match refusal {
        Some((_, r)) => Err(refusal_error(r).into()),
        None => Ok(()),
    }
}

/// The approval binds the columns of a table, but not its defaults, and the dialog shows none.
fn takes_defaults_refusal() -> Refusal {
    Refusal {
        code: RefusalCode::StatementNotAllowed,
        message:
            "an agent's schema change makes no table with LIKE, INHERITS or PARTITION OF: the \
                  approval cannot show the defaults that the new table takes; nothing ran"
                .into(),
        hint: Some(
            "write the columns out, or send it as a migration (applyDatabaseMigration)".into(),
        ),
    }
}

/// The reasons of a statement approval (`DatabaseApproval.reasons`).
pub fn approval_reasons(
    schema_change: bool,
    is_drop: bool,
    destructive: &[ApprovalReason],
) -> Vec<ApprovalReason> {
    match (schema_change, is_drop) {
        (true, true) => vec![ApprovalReason::Drop],
        (true, false) => vec![ApprovalReason::SchemaChange],
        (false, _) => destructive.to_vec(),
    }
}

/// The form of the tables and views that a statement can mean, as a hash (module docs): every
/// relation of the database's own schema whose name is a word of the statement or of the `views`
/// that it names ([`named_views`]: a write to a view changes the table below it), the text of these
/// views, and from there
/// at every depth the child tables and the tables that refer to one with a foreign key. Every
/// relation when a view was too large to read.
pub fn schema_fingerprint(
    engine: EngineKind,
    sql: &str,
    catalog: &Catalog,
    views: &[ViewDefinition],
) -> [u8; 32] {
    let mut words = rules::statement_words(engine, sql);
    for v in views {
        words.extend(rules::statement_words(engine, &v.sql));
    }
    let unread = views.iter().any(|v| v.sql.is_empty());
    let own = own_schema(engine);
    let named =
        |t: &CatalogTable| unread || t.schema == own && words.contains(&t.name.to_lowercase());
    let mut forms: Vec<String> = reached_relations(catalog, named)
        .map(|t| format!("{t:?}"))
        .collect();
    // What a view selects, so that a view made again with another condition is another form.
    forms.extend(views.iter().map(|v| format!("{v:?}")));
    forms.sort();
    let mut h = blake3::Hasher::new();
    for f in &forms {
        h.update(&(f.len() as u64).to_le_bytes());
        h.update(f.as_bytes());
    }
    *h.finalize().as_bytes()
}

/// The relations that `named` picks, and from there at every depth the child tables and the tables that
/// refer to one with a foreign key.
fn reached_relations(
    catalog: &Catalog,
    named: impl Fn(&CatalogTable) -> bool,
) -> impl Iterator<Item = &CatalogTable> {
    let mut picked: Vec<bool> = catalog.tables.iter().map(named).collect();
    // Until nothing is added: the children of a picked table, and the tables that refer to one (a
    // delete can go on from table to table through `ON DELETE CASCADE`).
    loop {
        let mut names: BTreeSet<(String, String)> = BTreeSet::new();
        let mut oids: BTreeSet<u32> = BTreeSet::new();
        for (t, _) in catalog.tables.iter().zip(&picked).filter(|(_, p)| **p) {
            names.insert((t.schema.clone(), t.name.clone()));
            oids.extend(t.oid);
        }
        let mut more = false;
        for (t, p) in catalog.tables.iter().zip(&mut picked) {
            let refers = |f: &ForeignKey| {
                names.contains(&(f.references_schema.clone(), f.references_table.clone()))
            };
            if !*p
                && (t.parents.iter().any(|o| oids.contains(o)) || t.foreign_keys.iter().any(refers))
            {
                *p = true;
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    catalog
        .tables
        .iter()
        .zip(picked)
        .filter(|(_, p)| *p)
        .map(|(t, _)| t)
}

/// The access of an agent right before its approval is taken: the checks of the start of the call
/// took place before a wait for the database (and, for a migration, before its restore point).
/// The agent is read again, because `ctx.scope` is the scope at the start: it is still active,
/// acts for the same user and has the same scope; then the role `needed` and the grants. An
/// error leaves the approval unused.
pub async fn access_now(
    svc: &DatabaseService,
    ctx: &Context,
    row: &DatabaseRow,
    needed: Role,
    public_url: &str,
) -> Result<AgentAccess> {
    svc.fresh_rights(ctx.tenant).await?;
    let d = svc.deps();
    let id = crate::ids::AgentId(ctx.actor.actor.id.0);
    let same = d.agents.peek(ctx.tenant, id).await?.is_some_and(|a| {
        Some(a.owner_id) == ctx.actor.on_behalf_of && Some(a.scope.as_scope()) == ctx.scope
    });
    if !same {
        return Err(access_changed());
    }
    authz::require(&*d.authz, &*d.nodes, ctx, row.node_id, needed).await?;
    let write = StatementMode::Write;
    super::agent_access(svc, ctx, row.node_id, Some(row), write, public_url).await
}

/// `409`: the agent's access is not what it was at the start of the call.
pub fn access_changed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the agent's access changed while the request waited; nothing ran",
        )
        .with_hint("send the request again"),
    )
}

/// How many rows the statement would touch, for the dialog: `count(*)` of its tables through the
/// caller's own read lens (`read_kind`, never the owner), never a test run of the statement. One
/// time limit ([`ESTIMATE_TIMEOUT`], or the shorter `timeout`) holds for all tables together.
/// `None` when the count does not finish, or when the tables do not say how many rows are touched:
/// a request never waits for more, and never shows a wrong number.
pub async fn estimate_rows(
    engine: &dyn DatabaseEngine,
    db: &DatabaseRef,
    key: &PseudonymKey,
    read_kind: RoleKind,
    analysis: &Touched<'_>,
    timeout: Duration,
) -> Option<i64> {
    let one_target = analysis.tables.len() == 1 && analysis.reasons.len() == 1;
    if analysis.tables.is_empty() || !(analysis.truncate || one_target) {
        return None;
    }
    let role = RoleRef::new(db.clone(), read_kind).ok()?;
    count_tables(
        analysis.tables,
        timeout.min(ESTIMATE_TIMEOUT),
        |table, left| {
            let request = StatementRequest {
                sql: format!("SELECT count(*) FROM \"{table}\""),
                params: Vec::new(),
                mode: StatementMode::Read,
                timeout: left,
                max_rows: 1,
                max_bytes: Some(1024),
            };
            let role = &role;
            async move {
                let out = engine.execute(role, key, &request).await.ok()?;
                match out.rows.first().and_then(|r| r.first()) {
                    Some(Value::Int(n)) => Some(*n),
                    _ => None,
                }
            }
        },
    )
    .await
}

/// The sum of `count(table, time left)` over `tables`, within `limit` for all of them together.
async fn count_tables<F, C>(tables: &[String], limit: Duration, count: F) -> Option<i64>
where
    F: Fn(String, Duration) -> C,
    C: Future<Output = Option<i64>>,
{
    let deadline = Instant::now() + limit;
    let mut total: i64 = 0;
    for table in tables {
        // A name with a schema or a quote in it (`rules::Analysis::tables`) is not counted.
        if table.contains('.') || table.contains('"') {
            return None;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(1) {
            return None;
        }
        let n = tokio::time::timeout(left, count(table.clone(), left))
            .await
            .ok()??;
        total = total.saturating_add(n.max(0));
    }
    Some(total)
}

/// What [`estimate_rows`] counts.
pub struct Touched<'a> {
    pub tables: &'a [String],
    pub reasons: &'a [ApprovalReason],
    pub truncate: bool,
}

/// The answer of a run that failed after its approval was used (an approval allows one run, also
/// one that fails): the same error, and the agent learns that it has to ask again. A hint to retry
/// the same call would be wrong, so it goes; the hint code of tenant code stays.
pub fn after_spent_approval(e: Error) -> Error {
    if let Error::Internal(text) = &e {
        tracing::error!(error = %text, "an approved statement failed");
    }
    let mut p = e.to_api();
    p.message = format!(
        "{}. The approval is used up: {HINT_ASK_AGAIN}",
        p.message.trim_end_matches('.')
    );
    if p.hint.as_deref() != Some(super::TENANT_CODE_ON_LIVE) {
        p.hint = Some(HINT_ASK_AGAIN.into());
    }
    p.retry_after = None;
    Error::Api(p)
}

/// The approved statement ran, but its entry of the query log could not be written: the agent must
/// not send it again. The approval itself (`used`) stays as the record.
pub fn ran_without_log() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Internal,
            "the statement ran and the approval is used up, but the query log has no entry of it",
        )
        .with_hint("do not send it again; read the tables to see the result"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_dbengine::{CatalogColumn, ColumnIdentity, DataClass, RelationKind};

    fn table(oid: u32, name: &str, columns: &[&str], parents: &[u32]) -> CatalogTable {
        CatalogTable {
            oid: Some(oid),
            schema: "public".into(),
            name: name.into(),
            kind: RelationKind::Table,
            columns: columns
                .iter()
                .enumerate()
                .map(|(i, c)| CatalogColumn {
                    name: (*c).into(),
                    data_type: "text".into(),
                    nullable: true,
                    identity: Some(ColumnIdentity {
                        rel_oid: oid,
                        attnum: i as i16 + 1,
                        type_oid: 25,
                        definition: None,
                    }),
                })
                .collect(),
            primary_key: Vec::new(),
            foreign_keys: Vec::new(),
            parents: parents.to_vec(),
        }
    }

    /// The person decided about the tables as they were: every change of a table that the
    /// statement can mean gives another fingerprint, a change of another table does not.
    #[test]
    fn the_fingerprint_follows_the_tables_of_the_statement() {
        let of = |sql: &str, tables: &[CatalogTable]| {
            schema_fingerprint(
                EngineKind::Postgres,
                sql,
                &Catalog {
                    tables: tables.to_vec(),
                },
                &[],
            )
        };
        let sql = "delete from Plants";
        let plants = table(1, "plants", &["id", "name"], &[]);
        let beds = table(2, "beds", &["id"], &[]);
        let base = of(sql, &[plants.clone(), beds.clone()]);
        assert_eq!(base, of(sql, &[beds.clone(), plants.clone()]), "the order");
        assert_eq!(
            base,
            of(sql, &[plants.clone(), table(2, "beds", &["id", "x"], &[])]),
            "a table that the statement does not name"
        );
        let mut view = plants.clone();
        view.kind = RelationKind::View;
        let mut other_definition = plants.clone();
        other_definition.columns[1]
            .identity
            .as_mut()
            .unwrap()
            .definition = Some(5);
        let mut other_type = plants.clone();
        other_type.columns[1].data_type = "integer".into();
        let mut refers = beds.clone();
        refers.foreign_keys.push(ForeignKey {
            columns: vec!["id".into()],
            references_schema: "public".into(),
            references_table: "plants".into(),
            references_columns: vec!["id".into()],
            actions: "aa".into(),
        });
        let mut leaf = table(5, "leaf", &["bed"], &[]);
        leaf.foreign_keys.push(ForeignKey {
            columns: vec!["bed".into()],
            references_schema: "public".into(),
            references_table: "beds".into(),
            references_columns: vec!["id".into()],
            actions: "aa".into(),
        });
        let mut with_leaf = |actions: &str| {
            leaf.foreign_keys[0].actions = actions.into();
            of(sql, &[plants.clone(), refers.clone(), leaf.clone()])
        };
        assert_ne!(with_leaf("aa"), with_leaf("ca"), "two tables away");
        let mut cascades = refers.clone();
        cascades.foreign_keys[0].actions = "ca".into();
        assert_ne!(
            of(sql, &[plants.clone(), refers.clone()]),
            of(sql, &[plants.clone(), cascades]),
            "a foreign key that now deletes rows too"
        );
        for (what, tables) in [
            ("a view in its place", vec![view, beds.clone()]),
            ("another definition", vec![other_definition, beds.clone()]),
            ("a retype", vec![other_type, beds.clone()]),
            (
                "a rename of a column",
                vec![table(1, "plants", &["id", "title"], &[]), beds.clone()],
            ),
            (
                "dropped and made again",
                vec![table(9, "plants", &["id", "name"], &[]), beds.clone()],
            ),
            ("dropped", vec![beds.clone()]),
            ("a table that refers to it", vec![plants.clone(), refers]),
            (
                "a child of a child",
                vec![
                    plants.clone(),
                    beds.clone(),
                    table(4, "leaf", &["id"], &[3]),
                    table(3, "child", &["id"], &[1]),
                ],
            ),
        ] {
            assert_ne!(base, of(sql, &tables), "{what}");
        }
        // Names as the catalog has them: one quote, and 63 bytes (`õ` has two).
        for (text, name) in [
            (
                r#"truncate "odd""name""#.to_string(),
                r#"odd"name"#.to_string(),
            ),
            (format!("truncate {}", "a".repeat(70)), "a".repeat(63)),
            (format!("truncate {}", "õ".repeat(40)), "õ".repeat(31)),
        ] {
            let at = |oid| [table(oid, &name, &["id"], &[])];
            assert_ne!(of(&text, &at(1)), of(&text, &at(9)), "{text}");
        }
        let no_column = |oid| [table(oid, "plants", &[], &[])];
        assert_ne!(of(sql, &no_column(1)), of(sql, &no_column(9)), "no column");
    }

    /// A write to a view changes the table below it, and what refers to that table (Kimi's review
    /// of A2W, finding 1).
    #[test]
    fn the_fingerprint_follows_a_view_to_its_tables() {
        let mut view = table(3, "v", &["id"], &[]);
        view.kind = RelationKind::View;
        let mut audit = table(2, "audit", &["id"], &[]);
        audit.foreign_keys.push(ForeignKey {
            columns: vec!["id".into()],
            references_schema: "public".into(),
            references_table: "orders".into(),
            references_columns: vec!["id".into()],
            actions: "aa".into(),
        });
        let of_engine = |engine: EngineKind, actions: &str, text: &str| {
            let mut audit = audit.clone();
            audit.foreign_keys[0].actions = actions.into();
            let views = [ViewDefinition {
                name: "v".into(),
                columns: vec!["id".into()],
                sql: text.into(),
            }];
            let mut tables = vec![view.clone(), audit, table(1, "orders", &["id"], &[])];
            for t in &mut tables {
                t.schema = own_schema(engine).into();
                for f in &mut t.foreign_keys {
                    f.references_schema = own_schema(engine).into();
                }
            }
            schema_fingerprint(engine, "delete from v", &Catalog { tables }, &views)
        };
        let of = |actions: &str, text: &str| of_engine(EngineKind::Postgres, actions, text);
        let text = "SELECT orders.id FROM orders";
        assert_eq!(of("aa", text), of("aa", text));
        assert_ne!(of("aa", text), of("ca", text), "a foreign key below it");
        assert_ne!(of("aa", ""), of("ca", ""), "a view that was not read");
        let other = "SELECT orders.id FROM orders WHERE 1";
        assert_ne!(of("aa", text), of("aa", other), "a view made again");
        let unread = [ViewDefinition::unread("v".into())];
        assert!(check_views_are_read(EngineKind::Sqlite, &unread).is_err());
        assert!(check_views_are_read(EngineKind::Postgres, &unread).is_ok());
        // SQLite takes a text as the name of a table.
        let lite = |actions: &str| {
            let text = "CREATE VIEW v AS SELECT id FROM 'Orders'";
            of_engine(EngineKind::Sqlite, actions, text)
        };
        assert_ne!(lite("aa"), lite("ca"), "a name in single quotes");
    }

    /// A migration on SQLite that copies a secret from a table in single quotes.
    #[test]
    fn a_name_in_single_quotes_reaches_the_secret_on_sqlite() {
        let mut classes = ClassMap::default();
        classes.add("keys", "k", DataClass::Secret);
        let words =
            |engine| rules::statement_words(engine, "insert into sink select k from 'Keys'");
        assert!(classes.has_secret(Some(&words(EngineKind::Sqlite))));
        assert!(!classes.has_secret(Some(&words(EngineKind::Postgres))));
    }

    /// T-573: what decides without the catalog. An event trigger counts for every change, also for
    /// one that starts nothing by itself.
    #[test]
    fn the_words_say_whether_a_change_starts_code() {
        use SecretReach::{Everything, Names, Nothing, Rows};
        let set = |names: &[&str]| BTreeSet::from_iter(names.iter().map(|n| n.to_string()));
        let (none, leak) = (set(&[]), set(&["leak"]));
        let code = |events, anywhere| CodeSites {
            functions: leak.clone(),
            events,
            anywhere,
            ..CodeSites::default()
        };
        for (sites, reach, rows, called, want) in [
            (
                code(false, false),
                Nothing,
                RowCode::Nothing,
                None,
                Some(false),
            ),
            (
                code(false, false),
                Nothing,
                RowCode::Nothing,
                Some(&none),
                Some(false),
            ),
            (code(false, false), Nothing, RowCode::Own, Some(&none), None),
            (
                code(false, false),
                Nothing,
                RowCode::Own,
                Some(&leak),
                Some(true),
            ),
            (
                code(false, false),
                Nothing,
                RowCode::Nothing,
                Some(&leak),
                Some(true),
            ),
            (
                code(false, false),
                Names,
                RowCode::Nothing,
                Some(&none),
                None,
            ),
            (
                code(false, false),
                Rows,
                RowCode::Nothing,
                Some(&none),
                None,
            ),
            (
                code(false, false),
                Everything,
                RowCode::Nothing,
                Some(&none),
                Some(true),
            ),
            (
                code(false, true),
                Nothing,
                RowCode::Nothing,
                None,
                Some(false),
            ),
            (
                code(false, true),
                Nothing,
                RowCode::Nothing,
                Some(&none),
                Some(true),
            ),
            (
                code(true, false),
                Nothing,
                RowCode::Nothing,
                None,
                Some(true),
            ),
        ] {
            assert_eq!(
                starts_code(&sites, reach, rows, called),
                want,
                "{sites:?} {reach:?} {rows:?} {called:?}"
            );
        }
    }

    /// T-573: a table of another schema counts too, and only the tables that the change can mean.
    #[test]
    fn code_on_a_table_of_any_schema_is_reached() {
        let other = CatalogTable {
            schema: "h".into(),
            ..table(2, "pots", &["id"], &[])
        };
        let catalog = Catalog {
            tables: vec![table(1, "notes", &["id"], &[]), other],
        };
        let sites = CodeSites {
            relations: [2].into(),
            ..CodeSites::default()
        };
        let reached = |sql: &str| {
            let words = rules::statement_words(EngineKind::Postgres, sql);
            reaches_code(&sites, &words, &catalog, RowCode::Referred)
        };
        assert!(reached("insert into h.pots (id) values (1)"));
        assert!(!reached("insert into notes (id) values (1)"));
    }

    /// T-573: the tables that a changed table refers to, with their child tables: what counts there
    /// depends on the change.
    #[test]
    fn code_on_a_referred_table_is_reached() {
        use RowCode::{Both, Own, Referred};
        let refers = |t: CatalogTable, to: &str| CatalogTable {
            foreign_keys: vec![ForeignKey {
                actions: String::new(),
                columns: vec!["r".into()],
                references_schema: "public".into(),
                references_table: to.into(),
                references_columns: vec!["id".into()],
            }],
            ..t
        };
        let catalog = Catalog {
            tables: vec![
                refers(table(1, "cups", &["id", "r"], &[]), "mugs"),
                table(2, "mugs", &["id"], &[]),
                table(3, "mugs_1", &["id"], &[2]),
                table(4, "mugs_1_1", &["id"], &[3]),
                refers(table(5, "lids", &["id", "r"], &[]), "mugs"),
                table(6, "notes", &["id"], &[]),
            ],
        };
        let words = rules::statement_words(EngineKind::Postgres, "alter table cups");
        for (relation, planned, rows, want) in [
            (2, false, Both, true),
            (2, false, Referred, false),
            (2, true, Referred, true),
            (2, true, Own, false),
            (2, true, RowCode::Nothing, false),
            (4, false, Both, true),
            (4, true, Referred, true),
            // Another table that refers to the same one, and one that nothing leads to.
            (5, true, Both, false),
            (6, true, Both, false),
        ] {
            let relations: BTreeSet<u32> = [relation].into();
            let sites = CodeSites {
                planned: relations.iter().copied().filter(|_| planned).collect(),
                relations,
                ..CodeSites::default()
            };
            assert_eq!(
                reaches_code(&sites, &words, &catalog, rows),
                want,
                "{relation} {planned} {rows:?}"
            );
        }
    }

    /// Defaults of another table, which the approval does not bind.
    #[tokio::test]
    async fn a_table_that_takes_defaults_goes_through_a_migration() {
        let check = |sql: &'static str| check_schema_change(EngineKind::Postgres, sql, false);
        for sql in [
            "create table a (like b including defaults)",
            "create table a () inherits (b)",
            "create table a partition of b default",
        ] {
            let e = check(sql).await.unwrap_err().to_api();
            assert!(e.message.contains("defaults"), "{sql}: {}", e.message);
        }
        check("create table a (id integer)").await.unwrap();
    }

    /// The limit of the count holds for all tables together, not for each.
    #[tokio::test(start_paused = true)]
    async fn the_time_limit_of_the_count_is_shared_by_all_tables() {
        let names: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let slow = |_: String, _: Duration| async {
            tokio::time::sleep(Duration::from_millis(900)).await;
            Some(5)
        };
        let start = Instant::now();
        assert_eq!(count_tables(&names, ESTIMATE_TIMEOUT, slow).await, None);
        assert_eq!(start.elapsed(), ESTIMATE_TIMEOUT);
        assert_eq!(
            count_tables(&names[..2], ESTIMATE_TIMEOUT, slow).await,
            Some(10)
        );
    }

    #[test]
    fn a_failure_after_the_approval_says_to_ask_again() {
        let e = Error::Api(super::super::not_ready_error());
        let Error::Api(p) = after_spent_approval(e) else {
            panic!("an API error");
        };
        assert_eq!(p.hint.as_deref(), Some(HINT_ASK_AGAIN));
        assert_eq!(p.retry_after, None);
        assert!(p.message.contains("used up"));
        let Error::Api(p) = after_spent_approval(super::super::tenant_code_on_live(true).into())
        else {
            panic!("an API error");
        };
        assert_eq!(p.hint.as_deref(), Some(super::super::TENANT_CODE_ON_LIVE));
        assert!(p.message.contains("used up"));
    }
}
