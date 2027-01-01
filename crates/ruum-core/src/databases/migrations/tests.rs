//! Card D-2: the pure rules (names, cursors, the copy of an engine error), the service rules on
//! the in-memory services (memory engine), the migration/branch lock (DB-2), the lens sweeper,
//! the Postgres store (`#[sqlx::test]`, with its tenant filter) and runs on the Postgres engine
//! of the data cluster (`RUUM_DBHOST_URL`; skipped without it, except in CI).

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::agents::{Agent, AgentScope, Budget, NewAgent};
use crate::databases::access::approvals::{DecideRequest, DecisionKind};
use crate::databases::access::grants::CreateGrant;
use crate::databases::branches::CreateBranch;
use crate::databases::classes::ConfirmItem;
use crate::databases::tests::{World, ctx, settled, world};
use crate::databases::{CreateDatabase, DatabaseStore};
use crate::journal::JournalEntry;
use crate::nodes::OnConflict;
use crate::sharing::Grantee;
use ruum_dbengine::{RoleKind, RoleRef, StatementMode, StatementRequest, Value as Cell};

fn code<T: std::fmt::Debug>(r: Result<T>) -> (u16, String, String) {
    match r {
        Err(Error::Api(e)) => (
            e.code.http_status(),
            e.code.as_str().to_string(),
            format!("{} | {}", e.message, e.hint.unwrap_or_default()),
        ),
        other => panic!("expected an API error, got {other:?}"),
    }
}

fn req(name: &str, up: &str) -> ApplyMigration {
    ApplyMigration {
        name: name.into(),
        up: up.into(),
        approval_id: None,
        data_classes: None,
        dry_run: None,
    }
}

fn with_classes(mut r: ApplyMigration, classes: &[(&str, DataClass)]) -> ApplyMigration {
    r.data_classes = Some(classes.iter().map(|(k, c)| (k.to_string(), *c)).collect());
    r
}

fn ran(a: Applied) -> Written<MigrationView> {
    match a {
        Applied::Ran(w) => w,
        Applied::Approval(a) => panic!("expected a run, got the approval {}", a.id),
    }
}

fn approval(a: Applied) -> DatabaseApproval {
    match a {
        Applied::Approval(a) => a,
        Applied::Ran(w) => panic!("expected an approval, got the run {:?}", w.value),
    }
}

async fn agent_of(w: &World, user: UserId, max_role: Role) -> Agent {
    w.s.agents
        .register(
            &ctx(w.team.id, user),
            NewAgent {
                name: format!("agent {}", Uuid::now_v7().simple()),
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
        .unwrap()
}

fn agent_ctx(a: &Agent) -> Context {
    Context {
        tenant: a.tenant_id,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: a.id.into(),
            },
            on_behalf_of: Some(a.owner_id),
        },
        scope: Some(a.scope.as_scope()),
        idempotency_key: None,
    }
}

async fn database(w: &World, name: &str, manifest: Value) -> NodeId {
    let a = ctx(w.team.id, w.alice);
    let id =
        w.s.databases
            .create(
                &a,
                CreateDatabase {
                    parent_id: w.folder,
                    name: name.into(),
                    manifest,
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    let db = settled(&w.s, &a, id).await;
    assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
    id
}

fn sqlite() -> Value {
    json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" })
}

async fn give_write_live(w: &World, node: NodeId, agent: &Agent) {
    w.s.databases
        .create_grant(
            &ctx(w.team.id, agent.owner_id),
            &*w.s.agents,
            node,
            CreateGrant {
                kind: GrantKind::WriteLive,
                agent_id: agent.id,
                duration_minutes: 60,
                reason: None,
            },
        )
        .await
        .unwrap();
}

async fn decide(w: &World, node: NodeId, id: Uuid, classes: Vec<(&str, &str, &str, DataClass)>) {
    let classes = classes
        .into_iter()
        .map(|(s, t, c, class)| ConfirmItem {
            schema: s.into(),
            table: t.into(),
            column: c.into(),
            class,
        })
        .collect::<Vec<_>>();
    w.s.databases
        .decide_approval(
            &ctx(w.team.id, w.alice),
            &*w.s.agents,
            node,
            id,
            DecideRequest {
                decision: DecisionKind::Approve,
                comment: None,
                classes: (!classes.is_empty()).then_some(classes),
                review_rules: Some(crate::databases::access::approvals::REVIEW_RULES),
            },
        )
        .await
        .unwrap();
}

fn journal(w: &World) -> Vec<JournalEntry> {
    w.handles.journal.entries(w.team.id)
}

fn migration_entries(w: &World, node: NodeId) -> Vec<JournalEntry> {
    journal(w)
        .into_iter()
        .filter(|e| {
            e.node_id == Some(node)
                && matches!(
                    e.event,
                    EventType::DatabaseMigrationApplied | EventType::DatabaseMigrationFailed
                )
        })
        .collect()
}

async fn rows(w: &World, node: NodeId) -> Vec<MigrationRow> {
    w.s.databases
        .deps()
        .store
        .list_migrations(w.team.id, node, &PageRequest::default())
        .await
        .unwrap()
        .items
}

/// The migration restore points of `node`. Since D-4 the memory store also holds the points of
/// write grants (as Postgres does), so the helper keeps only the migration reason.
fn restore_points(w: &World, node: NodeId) -> Vec<grants::RestorePointRow> {
    store::mem_restore_points(&w.handles.databases, w.team.id, node)
        .into_iter()
        .filter(|p| p.reason == RESTORE_POINT_REASON)
        .collect()
}

async fn column(w: &World, node: NodeId, table: &str, col: &str) -> Option<ColumnRow> {
    w.s.databases
        .deps()
        .columns
        .list(w.team.id, node)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.is_live() && r.column.table == table && r.column.column == col)
}

async fn tables(w: &World, node: NodeId) -> Vec<String> {
    let row =
        w.s.databases
            .deps()
            .store
            .get(w.team.id, node)
            .await
            .unwrap()
            .unwrap();
    let engine = w.s.database_engines.get(row.engine).unwrap().clone();
    let mut t: Vec<String> = engine
        .catalog(&row.database_ref())
        .await
        .unwrap()
        .tables
        .into_iter()
        .map(|t| t.name)
        .collect();
    t.sort();
    t
}

async fn state(w: &World, node: NodeId) -> ProviderState {
    w.s.databases
        .get(&ctx(w.team.id, w.alice), node)
        .await
        .unwrap()
        .status
        .state
}

/// A schema_only branch; while a migration runs, the source is `updating` and the create is
/// `503 database_not_ready`: try again.
async fn branch_when_ready(db: &DatabaseService, a: &Context, node: NodeId, name: &str) -> NodeId {
    for _ in 0..300 {
        match db
            .create_branch(
                a,
                node,
                CreateBranch {
                    name: name.into(),
                    data: DataCopy::SchemaOnly,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
        {
            Ok(w) => return w.value.node.id,
            Err(Error::Api(e)) if e.code == ErrorCode::DatabaseNotReady => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("createDatabaseBranch: {e:?}"),
        }
    }
    panic!("the source never became ready for a branch");
}

// ---------------------------------------------------------------------------- pure rules

#[test]
fn names_follow_the_contract_pattern() {
    for ok in ["0002_add_beds", "0001_a", "9999_x_1_y"] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in [
        "002_a", "0002_", "0002-a", "0002_A", "abcd_x", "0002_a b", "",
    ] {
        assert!(!valid_name(bad), "{bad}");
    }
}

#[test]
fn cursors_are_bound_to_their_database() {
    let node = NodeId::new();
    let r = MigrationRow {
        id: Uuid::now_v7(),
        tenant_id: TenantId::new(),
        node_id: node,
        name: "0001_a".into(),
        checksum: checksum("x"),
        up_sql: "x".into(),
        data_classes: json!({}),
        status: MigrationStatus::Applied,
        error: None,
        restore_point_id: None,
        actor: Actor::user(UserId::new()),
        at: micros(crate::now()),
    };
    let c = page_cursor("m1", node, r.at, r.id);
    assert_eq!(decode_cursor(node, &c).unwrap(), (r.at, r.id));
    assert_eq!(code(decode_cursor(NodeId::new(), &c)).0, 400);
    assert_eq!(code(decode_cursor(node, &Cursor("eA".into()))).0, 400);
}

#[test]
fn the_stored_error_is_the_sanitized_one() {
    let e = EngineError::MigrationFailed(Box::new(EngineError::Sql {
        code: "23505".into(),
        message: "duplicate key value violates unique constraint \"people_email_key\" DETAIL: \
                  Key (email)=(secret@example.test) already exists."
            .into(),
        in_routine: false,
    }));
    let EngineError::MigrationFailed(inner) = e else {
        unreachable!()
    };
    let sanitized = query::engine_problem(copy_engine_error(&inner), false).to_api();
    let stored = stored_error(&sanitized);
    assert!(stored.starts_with("SQLSTATE 23505: "), "{stored}");
    assert!(!stored.contains("secret@example.test"), "{stored}");
    assert!(!stored.contains("DETAIL"), "{stored}");
    // A person with manage gets the engine's text in the answer.
    let full = failed_answer(query::engine_problem(*inner, true)).to_api();
    assert_eq!(full.code, ErrorCode::MigrationFailed);
    assert!(full.message.contains("secret@example.test"));
    // A timeout stays a timeout.
    let t = failed_answer(query::engine_problem(EngineError::Timeout, false)).to_api();
    assert_eq!(t.code, ErrorCode::StatementTimeout);
}

#[test]
fn touched_columns_are_new_or_reset() {
    use crate::databases::classes::{Confirmation, plan};
    let live = |names: &[&str]| -> Vec<super::super::classes::LiveColumn> {
        names
            .iter()
            .map(|n| super::super::classes::LiveColumn {
                column: ColumnRef {
                    schema: "main".into(),
                    table: "t".into(),
                    column: (*n).into(),
                },
                data_type: "text".into(),
                identity: None,
                parents: vec![],
                view: false,
            })
            .collect()
    };
    let now = crate::now();
    let mut before = plan(&[], &live(&["a", "b"]), now).rows;
    before[0].confirmed = Some(Confirmation {
        class: DataClass::Normal,
        by: UserId::new(),
        at: now,
        version: crate::ids::VersionId::new(),
    });
    before[0].unconfirmed_reason = None;
    let after = plan(&before, &live(&["a", "b", "c"]), now).rows;
    let (new, reset) = touched(&before, &after);
    assert_eq!(
        new.iter().map(|c| c.column.as_str()).collect::<Vec<_>>(),
        vec!["c"]
    );
    assert!(reset.is_empty());
    // Another column under the name that is `secret` at once (`DecidedSecrets`) is a reset too.
    let mut after = after;
    after[0].data_type = "integer".into();
    let (_, reset) = touched(&before, &after);
    assert_eq!(reset, vec![before[0].column.clone()]);
}

// ---------------------------------------------------------------------------- the service

/// A person with manage: the restore point first, the row, the journal entry, the author's
/// classes confirmed; a name runs once (same checksum: the stored result; another: 409); the
/// database is `ready` after it.
#[tokio::test]
async fn a_persons_migration_runs_once_after_a_restore_point() {
    let w = world().await;
    let node = database(&w, "once", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let up = "create table plants (id integer primary key, name text, email text)";
    let r = with_classes(
        req("0001_plants", up),
        &[
            ("main.plants.id", DataClass::Normal),
            ("main.plants.name", DataClass::Normal),
            ("main.nowhere.x", DataClass::Normal),
        ],
    );
    let done = ran(db.apply_migration(&a, node, r.clone(), "").await.unwrap());
    let m = &done.value;
    assert_eq!(m.status, MigrationStatus::Applied);
    assert_eq!(m.checksum, hex(&checksum(up)));
    assert!(done.change.seq.is_some());
    let points = restore_points(&w, node);
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].reason, RESTORE_POINT_REASON);
    assert_eq!(Some(points[0].id), m.restore_point_id);
    assert_eq!(points[0].actor, a.actor);
    assert_eq!(tables(&w, node).await, vec!["plants"]);
    // The author's classes count as confirmed; the column without a class is personal.
    let name = column(&w, node, "plants", "name").await.unwrap();
    assert_eq!(name.confirmed.map(|c| c.class), Some(DataClass::Normal));
    let email = column(&w, node, "plants", "email").await.unwrap();
    assert!(email.confirmed.is_none());
    let new: Vec<&str> = m.new_columns.iter().map(|c| c.column.as_str()).collect();
    assert_eq!(new.len(), 3, "{new:?}");
    // The journal entry: IDs and counts.
    let entries = migration_entries(&w, node);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.event, EventType::DatabaseMigrationApplied);
    assert_eq!(e.data["migration_id"], json!(m.id));
    assert_eq!(e.data["restore_point_id"], json!(m.restore_point_id));
    assert_eq!(e.data["new_columns"], 3);
    assert_eq!(e.data["approval_id"], Value::Null);
    assert_eq!(state(&w, node).await, ProviderState::Ready);
    // The same name and up: the stored result, nothing runs again.
    let again = ran(db.apply_migration(&a, node, r.clone(), "").await.unwrap());
    assert_eq!(again.value.id, m.id);
    assert_eq!(rows(&w, node).await.len(), 1);
    assert_eq!(restore_points(&w, node).len(), 1);
    // Another up under the name: 409.
    let other = req("0001_plants", "create table beds (id integer primary key)");
    assert_eq!(code(db.apply_migration(&a, node, other, "").await).0, 409);
    // The list: newest first, with a cursor.
    let up2 = "create table beds (id integer primary key)";
    ran(db
        .apply_migration(&a, node, req("0002_beds", up2), "")
        .await
        .unwrap());
    let page = db
        .list_migrations(
            &a,
            node,
            PageRequest {
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].name, "0002_beds");
    let next = db
        .list_migrations(
            &a,
            node,
            PageRequest {
                cursor: page.next_cursor.clone(),
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(next.items[0].name, "0001_plants");
    assert!(next.next_cursor.is_none());
}

/// A failing migration leaves the database as before (`422 migration_failed`), writes the
/// failed row with the sanitized error and `database.migration_failed`, and may run again.
#[tokio::test]
async fn a_failing_migration_leaves_the_database_as_before() {
    let w = world().await;
    let node = database(&w, "fails", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let up =
        "create table beds (id integer primary key, note text);\ninsert into nope (id) values (1)";
    let (status, code_, _) = code(db.apply_migration(&a, node, req("0001_beds", up), "").await);
    assert_eq!((status, code_.as_str()), (422, "migration_failed"));
    assert!(tables(&w, node).await.is_empty(), "the failed table stays");
    assert!(column(&w, node, "beds", "id").await.is_none());
    let rs = rows(&w, node).await;
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].status, MigrationStatus::Failed);
    let err = rs[0].error.clone().unwrap();
    assert!(err.starts_with("SQLSTATE "), "{err}");
    let entries = migration_entries(&w, node);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].event, EventType::DatabaseMigrationFailed);
    assert_eq!(entries[0].data["statement_index"], Value::Null);
    assert!(entries[0].data["sqlstate"].is_string());
    assert_eq!(state(&w, node).await, ProviderState::Ready);
    // A failed name may run again.
    let fixed = "create table beds (id integer primary key, note text)";
    let done = ran(db
        .apply_migration(&a, node, req("0001_beds", fixed), "")
        .await
        .unwrap());
    assert_eq!(done.value.status, MigrationStatus::Applied);
    assert_eq!(tables(&w, node).await, vec!["beds"]);
}

/// Transaction control, `SET`, `SET LOCAL`, `RESET`, `set_config` and qualified names in `up`
/// are `422 statement_not_allowed` with the statement's number; nothing is written. A viewer
/// gets `403` before the rules.
#[tokio::test]
async fn refused_statements_write_nothing() {
    let w = world().await;
    let node = database(&w, "refused", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let journal_before = journal(&w).len();
    for (up, n, hint) in [
        (
            "begin;\ncreate table beds (id integer primary key);\ncommit;",
            "statement 1",
            Some(rules::HINT_TRANSACTION_CONTROL),
        ),
        (
            "create table beds (id integer primary key);\ncommit;",
            "statement 2",
            Some(rules::HINT_TRANSACTION_CONTROL),
        ),
        (
            "set local statement_timeout = 0;\ncreate table beds (id integer primary key);",
            "statement 1",
            None,
        ),
        (
            "create table beds (id integer primary key); reset all",
            "statement 2",
            None,
        ),
        (
            "create table beds (id integer primary key); select set_config('a', 'b', true)",
            "statement 2",
            None,
        ),
        (
            "create table main.beds (id integer primary key)",
            "statement 1",
            Some(rules::HINT_UNQUALIFIED_NAMES),
        ),
    ] {
        let (status, c, text) = code(db.apply_migration(&a, node, req("0001_beds", up), "").await);
        assert_eq!((status, c.as_str()), (422, "statement_not_allowed"), "{up}");
        assert!(text.contains(n), "{up}: {text}");
        if let Some(h) = hint {
            assert!(text.ends_with(h), "{up}: {text}");
        }
    }
    assert!(rows(&w, node).await.is_empty());
    assert!(restore_points(&w, node).is_empty());
    assert_eq!(journal(&w).len(), journal_before);
    assert!(tables(&w, node).await.is_empty());
    // Bob has edit on the folder: no manage on a live database, 403 before the rules.
    let bob = ctx(w.team.id, w.bob);
    let (status, ..) = code(
        db.apply_migration(&bob, node, req("0001_beds", "begin"), "")
            .await,
    );
    assert_eq!(status, 403);
}

#[tokio::test]
async fn sqlite_migrations_keep_a_renamed_secret() {
    let w = world().await;
    let node = database(&w, "Labels", sqlite()).await;
    let db = &w.s.databases;
    let person = ctx(w.team.id, w.alice);
    let init = with_classes(
        req("0001_labels", "create table labels (title text)"),
        &[("main.labels.title", DataClass::Secret)],
    );
    ran(db.apply_migration(&person, node, init, "").await.unwrap());
    ran(db
        .apply_migration(
            &person,
            node,
            req("0002_archive", "alter table labels rename to archive"),
            "",
        )
        .await
        .unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    give_write_live(&w, node, &agent).await;
    let (status, name, _) = code(
        db.apply_migration(
            &agent_ctx(&agent),
            node,
            req("0003_totals", "create table totals as select 1 as total"),
            "",
        )
        .await,
    );
    assert_eq!((status, name.as_str()), (403, "class_read_required"));

    // The class that a person gives with a migration ends it.
    let rename = with_classes(
        req(
            "0004_names",
            "alter table archive rename column title to label",
        ),
        &[("main.archive.label", DataClass::Normal)],
    );
    ran(db.apply_migration(&person, node, rename, "").await.unwrap());
    let rows = db.deps().columns.list(w.team.id, node).await.unwrap();
    let label = rows
        .iter()
        .find(|r| r.is_live() && r.column.column == "label");
    assert_eq!(effective_class(label.unwrap()), DataClass::Normal);
}

/// A migration, and a statement, on a real SQLite engine: the `secret` class goes with the values when a
/// change uses the old name again or swaps two names, and a change that did not commit moves nothing.
#[tokio::test]
async fn sqlite_changes_that_use_a_name_again_keep_the_secret() {
    let w = world().await;
    let node = database(&w, "Labels", sqlite()).await;
    let db = &w.s.databases;
    let person = ctx(w.team.id, w.alice);
    let init = with_classes(
        req("0001_labels", "create table labels (title text, note text)"),
        &[
            ("main.labels.title", DataClass::Secret),
            ("main.labels.note", DataClass::Normal),
        ],
    );
    ran(db.apply_migration(&person, node, init, "").await.unwrap());
    let classes = async || -> Vec<(String, DataClass)> {
        let rows = db.deps().columns.list(w.team.id, node).await.unwrap();
        rows.iter()
            .filter(|r| r.is_live())
            .map(|r| (r.column.column.clone(), effective_class(r)))
            .collect()
    };
    let is = |c: &str, class| (c.to_string(), class);
    use DataClass::{Normal, Personal, Secret};

    let swap = "alter table labels rename column title to x; \
                alter table labels rename column note to title; \
                alter table labels rename column x to note";
    // Rolled back: by an error at the end, and by a dry run.
    let failing = req(
        "0002_fails",
        &format!("{swap}; insert into nowhere values (1)"),
    );
    db.apply_migration(&person, node, failing, "")
        .await
        .unwrap_err();
    let mut dry = req("0002_dry", swap);
    dry.dry_run = Some(true);
    db.apply_migration(&person, node, dry, "").await.unwrap();
    assert_eq!(classes().await, [is("note", Normal), is("title", Secret)]);

    let swap = req("0002_swap", swap);
    ran(db.apply_migration(&person, node, swap, "").await.unwrap());
    assert_eq!(classes().await, [is("note", Secret), is("title", Personal)]);
    db.sync_columns(w.team.id, node).await.unwrap();
    assert_eq!(classes().await, [is("note", Secret), is("title", Personal)]);

    let again = req(
        "0003_again",
        "alter table labels rename column note to archived; alter table labels add column note text",
    );
    ran(db.apply_migration(&person, node, again, "").await.unwrap());
    let want = [
        is("archived", Secret),
        is("note", Personal),
        is("title", Personal),
    ];
    assert_eq!(classes().await, want);

    // A view gets its names from the table (`select *`).
    let view = with_classes(
        req(
            "0004_view",
            "create view shown as select archived from labels",
        ),
        &[("main.shown.archived", DataClass::Secret)],
    );
    ran(db.apply_migration(&person, node, view, "").await.unwrap());
    let all = with_classes(
        req(
            "0005_view",
            "drop view shown; create view shown as select * from labels",
        ),
        &[
            ("main.shown.note", DataClass::Normal),
            ("main.shown.title", DataClass::Normal),
        ],
    );
    ran(db.apply_migration(&person, node, all, "").await.unwrap());
    let last = req(
        "0006_view",
        "alter table labels rename column archived to kept; alter table labels add column archived text",
    );
    ran(db.apply_migration(&person, node, last, "").await.unwrap());
    let rows = db.deps().columns.list(w.team.id, node).await.unwrap();
    let kept: Vec<_> = rows
        .iter()
        .filter(|r| r.is_live() && r.column.column == "kept")
        .map(|r| (r.column.table.as_str(), effective_class(r)))
        .collect();
    assert_eq!(kept, [("labels", Secret), ("shown", Secret)]);
}

/// A schema change that leaves a table or column with a name that the column store cannot hold is
/// rolled back, and the error names it; so the sync of the classes never has to refuse one.
#[tokio::test]
async fn sqlite_migrations_refuse_a_name_without_a_class() {
    let w = world().await;
    let node = database(&w, "Labels", sqlite()).await;
    let db = &w.s.databases;
    let person = ctx(w.team.id, w.alice);
    let init = with_classes(
        req("0001_labels", "create table labels (title text)"),
        &[("main.labels.title", DataClass::Secret)],
    );
    ran(db.apply_migration(&person, node, init, "").await.unwrap());
    let long = "x".repeat(64);
    for (i, (up, name)) in [
        (
            format!("alter table labels rename column title to {long}"),
            &long[..63],
        ),
        (
            format!("alter table labels rename to '{long}'"),
            &long[..63],
        ),
        (
            "alter table labels rename column title to \"\"".to_string(),
            "\"\"",
        ),
        (
            format!("create table '{long}' as select title from labels; drop table labels"),
            &long[..63],
        ),
        (
            format!("create table other as select title '{long}' from labels; drop table labels"),
            &long[..63],
        ),
        (format!("create table other ('{long}' text)"), &long[..63]),
        (
            "create table other as select coalesce(title, 'a text that is longer than a name of a \
             column can be, by far') from labels"
                .to_string(),
            "coalesce(title",
        ),
    ]
    .iter()
    .enumerate()
    {
        let err = db
            .apply_migration(&person, node, req(&format!("0002_long_{i}"), up), "")
            .await
            .unwrap_err()
            .to_api();
        assert_eq!(err.code.as_str(), "statement_not_allowed", "{up}");
        assert!(err.message.contains(name), "{up}: {err:?}");
    }
    // The database goes on: other migrations, long names that no column has, and the column is still
    // `secret`.
    let next = format!(
        "create table other (id integer check (id <> '{long}')); create index {long} on other (id)"
    );
    let next = req("0003_other", &next);
    ran(db.apply_migration(&person, node, next, "").await.unwrap());
    let rows = db.deps().columns.list(w.team.id, node).await.unwrap();
    let title = rows
        .iter()
        .find(|r| r.is_live() && r.column.column == "title");
    assert_eq!(effective_class(title.unwrap()), DataClass::Secret);
}

/// An agent on live: without `write_live` 403 (no approval); its dry run 403 user_required
/// before the lock (the lock is held here) and without an approval; with `write_live` 202
/// with the normalized `up` (S-32) and nothing runs; then the approval binds the database, the
/// agent, the name and `up`, once; the classes of the decision are confirmed after the run,
/// the agent's own are suggestions, and entries for missing columns are ignored.
#[tokio::test]
async fn an_agents_migration_on_live_waits_for_a_person() {
    let w = world().await;
    let node = database(&w, "agents", sqlite()).await;
    let other_db = database(&w, "other", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    // Positive control first: the person runs a migration on an equal database.
    let base = "create table plants (id integer primary key, name text, email text)";
    for n in [node, other_db] {
        ran(db
            .apply_migration(
                &a,
                n,
                with_classes(
                    req("0001_plants", base),
                    &[("main.plants.name", DataClass::Normal)],
                ),
                "",
            )
            .await
            .unwrap());
    }
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    let up = "create table beds (id integer primary key, owner text, note text);\n\
              insert into beds (id, owner) values (1, 'secret-literal@example.test')";
    let r = with_classes(
        req("0002_beds", up),
        &[("main.beds.note", DataClass::Normal)],
    );
    let (status, c, _) = code(
        db.apply_migration(&ac, node, r.clone(), "https://ruum.localhost")
            .await,
    );
    assert_eq!((status, c.as_str()), (403, "write_grant_required"));
    let approvals_of = |n: NodeId| {
        let d = db.deps().approvals.clone();
        let t = w.team.id;
        async move {
            d.list(
                t,
                crate::databases::access::approvals::ApprovalFilter {
                    node: Some(n),
                    ..Default::default()
                },
                PageRequest::default(),
                crate::now(),
            )
            .await
            .unwrap()
            .items
        }
    };
    assert!(approvals_of(node).await.is_empty(), "403 made an approval");
    // The dry run on live: 403 at once, also while the migration lock is held. The grant comes
    // first: it takes a restore point, which waits for the lock (card MAIL-1).
    give_write_live(&w, node, &agent).await;
    let held = db
        .deps()
        .store
        .lock_migrations(w.team.id, node, LOCK_WAIT)
        .await
        .unwrap();
    let mut dry = r.clone();
    dry.dry_run = Some(true);
    let refused = tokio::time::timeout(
        Duration::from_secs(2),
        db.apply_migration(&ac, node, dry, ""),
    )
    .await
    .expect("the dry run waited for the lock");
    let (status, c, text) = code(refused);
    assert_eq!((status, c.as_str()), (403, "user_required"));
    assert!(text.ends_with("dry_run_on_draft_branch"), "{text}");
    held.release().await;
    assert!(
        approvals_of(node).await.is_empty(),
        "the dry run made an approval"
    );
    // With write_live: 202, nothing ran.
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    assert_eq!(pending.subject, ApprovalSubject::Migration);
    let shown = pending.statement.clone().unwrap();
    assert!(
        !shown.contains("secret-literal"),
        "the 202 shows the raw up: {shown}"
    );
    assert_eq!(tables(&w, node).await, vec!["plants"]);
    assert_eq!(rows(&w, node).await.len(), 1);
    assert_eq!(restore_points(&w, node).len(), 1);
    // A pending approval does not run.
    let mut with_id = r.clone();
    with_id.approval_id = Some(pending.id);
    assert_eq!(
        code(db.apply_migration(&ac, node, with_id.clone(), "").await).0,
        409
    );
    decide(
        &w,
        node,
        pending.id,
        vec![
            ("main", "beds", "owner", DataClass::Normal),
            ("main", "nowhere", "x", DataClass::Normal),
        ],
    )
    .await;
    // Not confirmed before the run.
    assert!(column(&w, node, "beds", "owner").await.is_none());
    // Another name, another up, another database, another agent: refused.
    let mut other_name = with_id.clone();
    other_name.name = "0003_beds".into();
    assert_eq!(
        code(db.apply_migration(&ac, node, other_name, "").await).0,
        409
    );
    let mut other_up = with_id.clone();
    other_up.up = format!("{up};\ncreate table more (id integer primary key)");
    assert_eq!(
        code(db.apply_migration(&ac, node, other_up, "").await).0,
        409
    );
    give_write_live(&w, other_db, &agent).await;
    assert_eq!(
        code(db.apply_migration(&ac, other_db, with_id.clone(), "").await).0,
        404
    );
    let second = agent_of(&w, w.alice, Role::Manage).await;
    give_write_live(&w, node, &second).await;
    assert_eq!(
        code(
            db.apply_migration(&agent_ctx(&second), node, with_id.clone(), "")
                .await
        )
        .0,
        404
    );
    assert_eq!(tables(&w, node).await, vec!["plants"]);
    // The approved migration runs once.
    let done = ran(db
        .apply_migration(&ac, node, with_id.clone(), "")
        .await
        .unwrap());
    assert_eq!(done.value.status, MigrationStatus::Applied);
    assert_eq!(done.value.by, ac.actor);
    assert_eq!(tables(&w, node).await, vec!["beds", "plants"]);
    let e = migration_entries(&w, node).pop().unwrap();
    assert_eq!(e.data["approval_id"], json!(pending.id));
    let confirmation = journal(&w)
        .into_iter()
        .rev()
        .find(|e| e.node_id == Some(node) && e.event == EventType::DatabaseColumnsConfirmed)
        .unwrap();
    assert_eq!(confirmation.data["approval_id"], json!(pending.id));
    // The decision's class is confirmed (by the person); the agent's class is a suggestion.
    let owner = column(&w, node, "beds", "owner").await.unwrap();
    assert_eq!(
        owner.confirmed.as_ref().map(|c| c.class),
        Some(DataClass::Normal)
    );
    assert_eq!(owner.confirmed.as_ref().map(|c| c.by), Some(w.alice));
    let note = column(&w, node, "beds", "note").await.unwrap();
    assert!(note.confirmed.is_none(), "an agent's class was confirmed");
    assert_eq!(note.suggestion.map(|s| s.class), Some(DataClass::Normal));
    // Positive control: the confirmed column of the untouched table stays confirmed.
    let name = column(&w, node, "plants", "name").await.unwrap();
    assert_eq!(name.confirmed.map(|c| c.class), Some(DataClass::Normal));
    // Used: a new name with the same approval is refused, the same name answers the result.
    let again = ran(db
        .apply_migration(&ac, node, with_id.clone(), "")
        .await
        .unwrap());
    assert_eq!(again.value.id, done.value.id);
    let used = db
        .deps()
        .approvals
        .get(w.team.id, node, pending.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        used.status,
        crate::databases::access::approvals::ApprovalStatus::Used
    );
}

/// Review D-2, 3 (the card's rule "an expired approval is refused"): an approval decided more
/// than the use window ago is `409`; nothing runs, and no restore point, row or journal entry
/// is written; the approval is not spent.
#[tokio::test]
async fn an_expired_approval_runs_nothing() {
    use crate::databases::access::approvals::{ApprovalStatus, Decision, USE_WITHIN_MINUTES};
    let w = world().await;
    let node = database(&w, "expired", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    ran(db
        .apply_migration(
            &a,
            node,
            req(
                "0001_plants",
                "create table plants (id integer primary key)",
            ),
            "",
        )
        .await
        .unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;
    let r = req("0002_beds", "create table beds (id integer primary key)");
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    // Decided longer ago than the use window: its time is over now.
    let long_ago = crate::now() - time::Duration::minutes(USE_WITHIN_MINUTES + 5);
    db.deps()
        .approvals
        .decide(
            &a,
            &*db.deps().authz,
            node,
            pending.id,
            Decision {
                approve: true,
                comment: None,
                classes: Vec::new(),
                grant: None,
            },
            long_ago,
        )
        .await
        .unwrap();
    let (points, entries) = (
        restore_points(&w, node).len(),
        migration_entries(&w, node).len(),
    );
    let mut with_id = r.clone();
    with_id.approval_id = Some(pending.id);
    let (status, c, text) = code(db.apply_migration(&ac, node, with_id, "").await);
    assert_eq!((status, c.as_str()), (409, "conflict"), "{text}");
    assert_eq!(tables(&w, node).await, vec!["plants"]);
    assert_eq!(rows(&w, node).await.len(), 1);
    assert_eq!(restore_points(&w, node).len(), points);
    assert_eq!(migration_entries(&w, node).len(), entries);
    let after = db
        .deps()
        .approvals
        .get(w.team.id, node, pending.id)
        .await
        .unwrap()
        .unwrap();
    assert!(after.used_at.is_none(), "an expired approval was spent");
    assert_eq!(after.status_at(crate::now()), ApprovalStatus::Expired);
}

/// Decision 0004-40 h: a failed migration confirms nothing of the decision, and spends the
/// approval.
#[tokio::test]
async fn a_failed_migration_confirms_no_class_of_the_decision() {
    let w = world().await;
    let node = database(&w, "no classes", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    ran(db
        .apply_migration(
            &a,
            node,
            req(
                "0001_plants",
                "create table plants (id integer primary key)",
            ),
            "",
        )
        .await
        .unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;
    let r = req("0002_email", "alter table plants add column email text");
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    decide(
        &w,
        node,
        pending.id,
        vec![("main", "plants", "email", DataClass::Normal)],
    )
    .await;
    // The owner adds `email` on the database itself after the decision, and Ruum has no row of it
    // yet. So the add fails, and the sync after the failed run finds the column for the first time:
    // for Ruum this run made it, and only the failure keeps the class of the decision away.
    pg_run(
        &w,
        node,
        RoleKind::Owner,
        "alter table plants add column email text",
    )
    .await;
    assert!(column(&w, node, "plants", "email").await.is_none());
    let mut with_id = r;
    with_id.approval_id = Some(pending.id);
    let (status, c, _) = code(db.apply_migration(&ac, node, with_id.clone(), "").await);
    assert_eq!((status, c.as_str()), (422, "migration_failed"));
    let email = column(&w, node, "plants", "email").await.unwrap();
    assert!(
        email.confirmed.is_none(),
        "a failed migration confirmed a class of the decision"
    );
    // The approval is spent.
    assert_eq!(
        code(db.apply_migration(&ac, node, with_id, "").await).0,
        409
    );
}

/// DATABASES-3: an approval gives a class only to columns that the approved run made. Here the
/// table appears between the request and the run, so the approved `create table if not exists` does
/// nothing, and the class that a person gave the column stays. A new request on the table that is
/// there plans no column at all.
#[tokio::test]
async fn an_approval_never_relabels_a_column_that_was_there() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    for class in [DataClass::Personal, DataClass::Secret] {
        let node = database(&w, &format!("{class:?}"), sqlite()).await;
        give_write_live(&w, node, &agent).await;
        let up = "create table if not exists users (id integer primary key, email text)";
        let r = with_classes(
            req("0002_users", up),
            &[("main.users.email", DataClass::Normal)],
        );
        let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
        assert_eq!(pending.planned_columns.len(), 2);
        ran(db
            .apply_migration(
                &a,
                node,
                with_classes(
                    req(
                        "0001_users",
                        "create table users (id integer primary key, email text)",
                    ),
                    &[("main.users.email", class)],
                ),
                "",
            )
            .await
            .unwrap());
        decide(
            &w,
            node,
            pending.id,
            vec![("main", "users", "email", DataClass::Normal)],
        )
        .await;
        let mut with_id = r;
        with_id.approval_id = Some(pending.id);
        ran(db.apply_migration(&ac, node, with_id, "").await.unwrap());
        let email = column(&w, node, "users", "email").await.unwrap();
        assert_eq!(
            email.confirmed.map(|c| c.class),
            Some(class),
            "an approval relabelled a column that it did not make"
        );
        let again = approval(
            db.apply_migration(&ac, node, req("0003_users", up), "")
                .await
                .unwrap(),
        );
        assert!(
            again.planned_columns.is_empty(),
            "{:?}",
            again.planned_columns
        );
    }
}

/// Backlog D2-4: a column decided as `secret` is `secret` from the sync of its migration on, also
/// when the confirmation after it fails: here its author has no `manage`, so it is refused twice
/// (a server that stops before it leaves the same rows). The other classes wait for it. A column
/// that was there keeps its class, and a dry run stores nothing.
#[tokio::test]
async fn a_decided_secret_does_not_wait_for_its_confirmation() {
    let w = world().await;
    let node = database(&w, "secrets", sqlite()).await;
    let db = &w.s.databases;
    let row = db.deps().store.get(w.team.id, node).await.unwrap().unwrap();
    let author = ctx(w.team.id, w.bob);
    let run = |name: &str, up: &str, classes: &[(&str, DataClass)], dry_run: bool| MigrationRun {
        ctx: &author,
        db: row.clone(),
        name: name.into(),
        up: up.into(),
        data_classes: classes.iter().map(|(k, c)| (k.to_string(), *c)).collect(),
        author_confirms: true,
        engine_text: false,
        dry_run,
        approval: None,
        decided: None,
    };
    let up = "create table t (id integer primary key, token text, note text)";
    let classes = [
        ("main.t.token", DataClass::Secret),
        ("main.t.note", DataClass::Normal),
    ];
    db.run_migration(run("0001_t", up, &classes, true))
        .await
        .unwrap();
    assert!(column(&w, node, "t", "token").await.is_none());
    db.run_migration(run("0001_t", up, &classes, false))
        .await
        .unwrap();
    assert!(
        !journal(&w)
            .iter()
            .any(|e| e.event == EventType::DatabaseColumnsConfirmed),
        "the confirmation must fail in this test"
    );
    let class = async |name: &str| {
        let row = column(&w, node, "t", name).await.unwrap();
        (effective_class(&row), row.confirmed.map(|c| c.by))
    };
    assert_eq!(class("token").await, (DataClass::Secret, Some(w.bob)));
    assert_eq!(class("note").await, (DataClass::Personal, None));
    db.run_migration(run(
        "0002_t",
        "alter table t add column other text",
        &[("main.t.note", DataClass::Secret)],
        false,
    ))
    .await
    .unwrap();
    assert_eq!(class("note").await, (DataClass::Personal, None));
    assert_eq!(class("token").await.0, DataClass::Secret);
}

/// Backlog D2-4: the same for the decision of an approval, by the person who decided.
#[test]
fn the_secrets_of_a_decision_are_the_deciders() {
    let agent = Actor {
        actor: crate::actor::PrincipalRef {
            kind: crate::actor::PrincipalKind::Agent,
            id: crate::ids::PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: Some(UserId::new()),
    };
    let c = |column: &str| ColumnRef {
        schema: "public".into(),
        table: "t".into(),
        column: column.into(),
    };
    let decider = UserId::new();
    let decided = [
        (c("token"), DataClass::Secret),
        (c("note"), DataClass::Personal),
    ];
    let own = HashMap::from([("public.t.own".to_string(), DataClass::Secret)]);
    assert_eq!(
        decided_secrets(&agent, false, &own, &decided, Some(decider)),
        vec![(c("token"), decider)]
    );
    // An agent's classes are suggestions, also if a caller says that the author confirms.
    assert!(decided_secrets(&agent, true, &own, &decided, None).is_empty());
    let person = Actor::user(decider);
    assert_eq!(
        decided_secrets(&person, true, &own, &[], None),
        vec![(c("own"), decider)]
    );
    assert!(decided_secrets(&person, false, &own, &[], None).is_empty());
}

/// A rename of a confirmed `normal` column brings it back to unconfirmed (`personal`).
#[tokio::test]
async fn a_rename_returns_a_column_to_unconfirmed() {
    let w = world().await;
    let node = database(&w, "rename", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    ran(db
        .apply_migration(
            &a,
            node,
            with_classes(
                req(
                    "0001_plants",
                    "create table plants (id integer primary key, name text)",
                ),
                &[("main.plants.name", DataClass::Normal)],
            ),
            "",
        )
        .await
        .unwrap());
    assert!(
        column(&w, node, "plants", "name")
            .await
            .unwrap()
            .confirmed
            .is_some()
    );
    let done = ran(db
        .apply_migration(
            &a,
            node,
            req(
                "0002_rename",
                "alter table plants rename column name to nickname",
            ),
            "",
        )
        .await
        .unwrap());
    let nick = column(&w, node, "plants", "nickname").await.unwrap();
    assert!(nick.confirmed.is_none());
    assert_eq!(effective_class(&nick), DataClass::Personal);
    assert_eq!(done.value.status, MigrationStatus::Applied);
}

/// A person's dry run runs and rolls back: the new columns are reported, nothing stays, no
/// restore point and no journal entry; an agent dry-runs on a schema_only branch.
#[tokio::test]
async fn dry_runs_roll_back() {
    let w = world().await;
    let node = database(&w, "dry", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let mut r = req(
        "0001_beds",
        "create table beds (id integer primary key, note text)",
    );
    r.dry_run = Some(true);
    let done = ran(db.apply_migration(&a, node, r.clone(), "").await.unwrap());
    assert_eq!(done.value.status, MigrationStatus::DryRun);
    assert_eq!(done.value.restore_point_id, None);
    assert_eq!(done.value.new_columns.len(), 2);
    assert!(
        done.value
            .new_columns
            .iter()
            .all(|c| c.data_class == DataClass::Personal)
    );
    assert!(tables(&w, node).await.is_empty());
    assert!(restore_points(&w, node).is_empty());
    assert!(migration_entries(&w, node).is_empty());
    assert_eq!(rows(&w, node).await[0].status, MigrationStatus::DryRun);
    // A dry run repeats.
    ran(db.apply_migration(&a, node, r.clone(), "").await.unwrap());
    // An agent on a schema_only branch: its dry run and its migration run, without a grant.
    let branch = db
        .create_branch(
            &a,
            node,
            CreateBranch {
                name: "draft".into(),
                data: DataCopy::SchemaOnly,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    settled(&w.s, &a, branch).await;
    let agent = agent_of(&w, w.alice, Role::Edit).await;
    let ac = agent_ctx(&agent);
    let d = ran(db
        .apply_migration(&ac, branch, r.clone(), "")
        .await
        .unwrap());
    assert_eq!(d.value.status, MigrationStatus::DryRun);
    let mut real = r;
    real.dry_run = None;
    let m = ran(db.apply_migration(&ac, branch, real, "").await.unwrap());
    assert_eq!(m.value.status, MigrationStatus::Applied);
    assert_eq!(tables(&w, branch).await, vec!["beds"]);
    assert!(tables(&w, node).await.is_empty());
}

/// DB-2: a migration and a branch of the same database never overlap. Both take the source's
/// migration lock (shown by holding it here), and branches made while migrations run record
/// exactly the migrations whose tables are in their copy.
#[tokio::test]
async fn a_migration_and_a_branch_never_overlap() {
    let w = world().await;
    let node = database(&w, "overlap", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = w.s.databases.clone();
    ran(db
        .apply_migration(
            &a,
            node,
            req("0001_t0", "create table t0 (id integer primary key)"),
            "",
        )
        .await
        .unwrap());
    let store = db.deps().store.clone();
    // The branch waits for the lock: it stays provisioning while the lock is held.
    let held = store
        .lock_migrations(w.team.id, node, LOCK_WAIT)
        .await
        .unwrap();
    let branch = db
        .create_branch(
            &a,
            node,
            CreateBranch {
                name: "waits".into(),
                data: DataCopy::SchemaOnly,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state(&w, branch).await, ProviderState::Provisioning);
    // The migration waits for the lock too.
    let (db2, a2) = (db.clone(), a.clone());
    let migration = tokio::spawn(async move {
        db2.apply_migration(
            &a2,
            node,
            req("0002_t1", "create table t1 (id integer primary key)"),
            "",
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!migration.is_finished(), "the migration ran under the lock");
    held.release().await;
    ran(migration.await.unwrap().unwrap());
    settled(&w.s, &a, branch).await;
    // Rounds of a migration and a branch at once: each branch's applied names match its copy.
    let mut branches = vec![branch];
    for i in 2..6 {
        let (db2, a2) = (db.clone(), a.clone());
        let m = tokio::spawn(async move {
            db2.apply_migration(
                &a2,
                node,
                req(
                    &format!("000{}_t{i}", i + 1),
                    &format!("create table t{i} (id integer primary key)"),
                ),
                "",
            )
            .await
        });
        let b = branch_when_ready(&db, &a, node, &format!("round {i}")).await;
        ran(m.await.unwrap().unwrap());
        settled(&w.s, &a, b).await;
        branches.push(b);
    }
    for b in branches {
        let mut applied: Vec<String> = rows(&w, b)
            .await
            .into_iter()
            .filter(|m| m.status == MigrationStatus::Applied)
            .map(|m| m.name.split_once('_').unwrap().1.to_string())
            .collect();
        applied.sort();
        assert_eq!(applied, tables(&w, b).await, "branch {b}");
        assert!(
            rows(&w, b)
                .await
                .iter()
                .all(|m| m.restore_point_id.is_none())
        );
    }
}

/// The catalog sync failed after `up` committed: the row says so, the database stays
/// `updating`; the sweep rebuilds the lens and makes it `ready`.
#[tokio::test]
async fn the_lens_sweep_makes_a_left_database_ready() {
    let w = world().await;
    let node = database(&w, "lens", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let row = MigrationRow {
        id: Uuid::now_v7(),
        tenant_id: w.team.id,
        node_id: node,
        name: "0001_t".into(),
        checksum: checksum("create table t (id integer)"),
        up_sql: "create table t (id integer)".into(),
        data_classes: json!({}),
        status: MigrationStatus::Applied,
        error: Some(LENS_PENDING.into()),
        restore_point_id: None,
        actor: a.actor,
        at: micros(crate::now()),
    };
    let rec = MigrationRecord {
        row: row.clone(),
        event: None,
        take: None,
    };
    db.deps()
        .store
        .record_migration(&a, rec, &*db.deps().approvals)
        .await
        .unwrap();
    db.mark_updating(w.team.id, node, REASON_LENS_REBUILD)
        .await
        .unwrap();
    assert_eq!(state(&w, node).await, ProviderState::Updating);
    assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 1);
    assert_eq!(state(&w, node).await, ProviderState::Ready);
    assert_eq!(rows(&w, node).await[0].error, None);
    assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 0);
}

/// The marks of [`LENS_PENDING`]: the whole text, or the end of a failed run's text.
#[test]
fn the_lens_mark_is_added_and_taken_out() {
    assert_eq!(with_lens_pending(None), LENS_PENDING);
    let failed = with_lens_pending(Some("SQLSTATE 22P02: invalid input"));
    assert!(failed.starts_with("SQLSTATE 22P02: invalid input; "));
    assert_eq!(without_lens_pending(Some(LENS_PENDING)), Some(None));
    assert_eq!(
        without_lens_pending(Some(&failed)),
        Some(Some("SQLSTATE 22P02: invalid input".to_string()))
    );
    assert_eq!(without_lens_pending(Some("SQLSTATE 22P02: x")), None);
    assert_eq!(without_lens_pending(None), None);
}

/// A failed run whose lens rebuild failed too (Kimi review D-2, 4): the sweep finds the mark at
/// the end of the failed row's error, rebuilds, keeps the sanitized error and sets `ready`.
#[tokio::test]
async fn the_lens_sweep_finds_a_failed_run_that_left_the_lens() {
    let w = world().await;
    let node = database(&w, "lens failed", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let row = MigrationRow {
        id: Uuid::now_v7(),
        tenant_id: w.team.id,
        node_id: node,
        name: "0001_t".into(),
        checksum: checksum("create table t (id integer"),
        up_sql: "create table t (id integer".into(),
        data_classes: json!({}),
        status: MigrationStatus::Failed,
        error: Some(with_lens_pending(Some("SQLSTATE 42601: syntax error"))),
        restore_point_id: None,
        actor: a.actor,
        at: micros(crate::now()),
    };
    db.deps()
        .store
        .record_migration(
            &a,
            MigrationRecord {
                row,
                event: None,
                take: None,
            },
            &*db.deps().approvals,
        )
        .await
        .unwrap();
    db.mark_updating(w.team.id, node, REASON_LENS_REBUILD)
        .await
        .unwrap();
    assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 1);
    assert_eq!(state(&w, node).await, ProviderState::Ready);
    let r = rows(&w, node).await;
    assert_eq!(r[0].status, MigrationStatus::Failed);
    assert_eq!(r[0].error.as_deref(), Some("SQLSTATE 42601: syntax error"));
    assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 0);
}

/// Review D-2, 1: a held migration lock makes a second locker give up after its wait with the
/// retryable 503, and a migration that cannot get the lock runs nothing.
#[tokio::test]
async fn a_busy_migration_lock_gives_up_after_its_wait() {
    let w = world().await;
    let node = database(&w, "busy", sqlite()).await;
    let db = &w.s.databases;
    let store = db.deps().store.clone();
    let held = store
        .lock_migrations(w.team.id, node, LOCK_WAIT)
        .await
        .unwrap();
    let started = Instant::now();
    let (status, c, _) = code(
        store
            .lock_migrations(w.team.id, node, Duration::from_millis(200))
            .await,
    );
    assert_eq!((status, c.as_str()), (503, "database_not_ready"));
    assert!(started.elapsed() < Duration::from_secs(2));
    match lock_busy() {
        Error::Api(p) => assert!(p.retry_after.is_some(), "no Retry-After"),
        other => panic!("{other:?}"),
    }
    held.release().await;
    // Free again: the next locker gets it at once.
    store
        .lock_migrations(w.team.id, node, Duration::from_millis(200))
        .await
        .unwrap()
        .release()
        .await;
    assert!(rows(&w, node).await.is_empty());
}

/// `listDatabaseMigrations` needs view: a stranger gets 404.
#[tokio::test]
async fn the_list_needs_view() {
    let w = world().await;
    let node = database(&w, "list", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let stranger = ctx(w.team.id, UserId::new());
    assert_eq!(
        code(
            db.list_migrations(&stranger, node, PageRequest::default())
                .await
        )
        .0,
        404
    );
    // Bob (edit on the folder) lists.
    w.s.sharing
        .add_grant(&a, w.folder, Grantee::User { id: w.bob }, Role::View)
        .await
        .ok();
    assert!(
        db.list_migrations(&ctx(w.team.id, w.bob), node, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

// ---------------------------------------------------------------------------- Postgres store

/// The Postgres store's migration methods, with row-level security off on the D-2 tables, so
/// only the tenant filters of the statements hold (the mutation
/// `databases-migration-tenant-filter-postgres` breaks one): the lock excludes, the row and the
/// restore point are written, an applied name is unique, a take of an approval that does not
/// exist writes nothing, and tenant B never reads or clears A's rows.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_store_keeps_migrations_per_tenant(pool: sqlx::PgPool) {
    use crate::databases::PgDatabaseStore;
    use crate::databases::tests::{row as db_row, seed_pg_database};
    for table in [
        "database_migrations",
        "database_restore_points",
        "databases",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table {table} no force row level security"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let store = PgDatabaseStore::new(pool.clone());
    let (a, na, _) = seed_pg_database(&pool, "postgres").await;
    let (b, nb, _) = seed_pg_database(&pool, "postgres").await;
    store
        .insert(&db_row(a, na, ruum_dbengine::EngineKind::Postgres), &[])
        .await
        .unwrap();
    store
        .insert(&db_row(b, nb, ruum_dbengine::EngineKind::Postgres), &[])
        .await
        .unwrap();
    let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
        .await
        .unwrap();
    let user_a: Uuid = sqlx::query_scalar("select id from users where tenant_id = $1")
        .bind(a.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ca = ctx(a, UserId(user_a));
    // The lock excludes a second holder until it is released.
    let first = store.lock_migrations(a, na, LOCK_WAIT).await.unwrap();
    let s2 = store.clone();
    let second = tokio::spawn(async move {
        s2.lock_migrations(a, na, Duration::from_secs(30))
            .await
            .map(|_| ())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "two holders of one migration lock");
    first.release().await;
    tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    // The lock of one database does not lock another.
    let held = store.lock_migrations(a, na, LOCK_WAIT).await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        store.lock_migrations(a, nb, LOCK_WAIT),
    )
    .await
    .expect("another database was locked")
    .unwrap()
    .release()
    .await;
    held.release().await;
    // A restore point and an applied row.
    let point = store
        .insert_restore_point(
            &ca,
            na,
            RESTORE_POINT_REASON,
            &ruum_dbengine::RestorePointMark {
                at: crate::now(),
                wal_lsn: Some("0/16B3748".into()),
            },
        )
        .await
        .unwrap();
    let mk = |name: &str, status: MigrationStatus, error: Option<&str>| MigrationRow {
        id: Uuid::now_v7(),
        tenant_id: a,
        node_id: na,
        name: name.into(),
        checksum: checksum(name),
        up_sql: "create table t (id int)".into(),
        data_classes: json!({ "public.t.id": "normal" }),
        status,
        error: error.map(str::to_string),
        restore_point_id: Some(point),
        actor: ca.actor,
        at: micros(crate::now()),
    };
    let applied = mk("0001_t", MigrationStatus::Applied, Some(LENS_PENDING));
    let rec = |row: MigrationRow, take| MigrationRecord {
        row,
        event: Some((
            EventType::DatabaseMigrationApplied,
            json!({ "migration_id": Uuid::nil(), "name": "0001_t", "checksum": hex(&[0; 32]),
                    "restore_point_id": null, "approval_id": null, "new_columns": 0,
                    "reset_columns": 0 }),
        )),
        take,
    };
    let approvals = crate::databases::access::approvals::PgApprovalStore::new(pool.clone());
    let (got, entry) = store
        .record_migration(&ca, rec(applied.clone(), None), &approvals)
        .await
        .unwrap();
    assert_eq!(got, applied);
    assert!(entry.is_some());
    assert_eq!(
        store.applied_migration(a, na, "0001_t").await.unwrap(),
        Some(applied.clone())
    );
    // An applied name is unique; failed rows repeat.
    assert_eq!(
        code(
            store
                .record_migration(
                    &ca,
                    rec(mk("0001_t", MigrationStatus::Applied, None), None),
                    &approvals
                )
                .await
        )
        .0,
        409
    );
    // The second failed row left the lens dropped: its error ends with the mark.
    let pending_text = with_lens_pending(Some("SQLSTATE 42P01: x"));
    let mut failed = Vec::new();
    for error in ["SQLSTATE 42P01: x", pending_text.as_str()] {
        let row = mk("0001_t", MigrationStatus::Failed, Some(error));
        store
            .record_migration(&ca, rec(row.clone(), None), &approvals)
            .await
            .unwrap();
        failed.push(row);
    }
    // A take of an approval that is not there writes nothing (one transaction).
    let take = Take {
        agent: AgentId(Uuid::now_v7()),
        subject: ApprovalSubject::Migration,
        statement_hash: [1; 32],
    };
    assert_eq!(
        code(
            store
                .record_migration(
                    &ca,
                    rec(
                        mk("0002_u", MigrationStatus::Applied, None),
                        Some((Uuid::now_v7(), take, crate::now()))
                    ),
                    &approvals,
                )
                .await
        )
        .0,
        404
    );
    assert!(
        store
            .applied_migration(a, na, "0002_u")
            .await
            .unwrap()
            .is_none()
    );
    // The list: newest first, paged.
    let page = store
        .list_migrations(
            a,
            na,
            &PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.items[0].at >= page.items[1].at);
    let rest = store
        .list_migrations(
            a,
            na,
            &PageRequest {
                cursor: page.next_cursor.clone(),
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    // Tenant B: nothing of A, also with A's node ID.
    assert!(
        store
            .list_migrations(b, na, &PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        store
            .applied_migration(b, na, "0001_t")
            .await
            .unwrap()
            .is_none()
    );
    assert!(!store.clear_lens_pending(b, na, applied.id).await.unwrap());
    // The sweeper's scan finds A's mark; A clears it.
    assert!(
        store
            .lens_pending()
            .await
            .unwrap()
            .contains(&(a, na, applied.id))
    );
    assert!(store.clear_lens_pending(a, na, applied.id).await.unwrap());
    assert!(
        !store
            .lens_pending()
            .await
            .unwrap()
            .contains(&(a, na, applied.id))
    );
    // A failed row's mark: found, and cleared back to its sanitized error; the failed row
    // without the mark is never found.
    let pending = store.lens_pending().await.unwrap();
    assert!(pending.contains(&(a, na, failed[1].id)));
    assert!(!pending.contains(&(a, na, failed[0].id)));
    assert!(!store.clear_lens_pending(a, na, failed[0].id).await.unwrap());
    assert!(store.clear_lens_pending(a, na, failed[1].id).await.unwrap());
    let errors: Vec<Option<String>> = store
        .list_migrations(a, na, &PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .filter(|m| m.status == MigrationStatus::Failed)
        .map(|m| m.error)
        .collect();
    assert_eq!(
        errors,
        vec![
            Some("SQLSTATE 42P01: x".to_string()),
            Some("SQLSTATE 42P01: x".to_string())
        ]
    );
    // The restore point row: the reason and the actor.
    let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
        .await
        .unwrap();
    let (reason, actor): (String, Uuid) =
        sqlx::query_as("select reason::text, actor from database_restore_points where id = $1")
            .bind(point)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!((reason.as_str(), actor), (RESTORE_POINT_REASON, user_a));
    // W-3a-m: the outcome of a failed publish's restore marks the publish's rows `rolled_back`
    // in the transaction that records it: a failed outcome changes nothing.
    use crate::databases::backups::BackupStore;
    let job = |ids: Vec<Uuid>| {
        crate::databases::backups::RestoreJob::publish_test(a, na, point, UserId(user_a), ids)
    };
    let failed_job = job(vec![applied.id, failed[0].id]);
    store.record_restore(&ca, &failed_job, None).await.unwrap();
    store
        .record_worker_outcome(&ca, &failed_job, false)
        .await
        .unwrap();
    assert!(
        store
            .applied_migration(a, na, "0001_t")
            .await
            .unwrap()
            .is_some()
    );
    // A `failed` row in the list (a run with an open outcome) is undone too; one that is not
    // in the list stays `failed`.
    let ok_job = job(vec![applied.id, failed[1].id]);
    store.record_restore(&ca, &ok_job, None).await.unwrap();
    store
        .record_worker_outcome(&ca, &ok_job, true)
        .await
        .unwrap();
    assert!(
        store
            .applied_migration(a, na, "0001_t")
            .await
            .unwrap()
            .is_none()
    );
    let statuses: Vec<(Uuid, MigrationStatus)> = store
        .list_migrations(a, na, &PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| (m.id, m.status))
        .collect();
    assert!(statuses.contains(&(applied.id, MigrationStatus::RolledBack)));
    assert!(statuses.contains(&(failed[0].id, MigrationStatus::Failed)));
    assert!(statuses.contains(&(failed[1].id, MigrationStatus::RolledBack)));
    // The partial unique index allows applying `0001_t` again once it was rolled back.
    let reapplied = mk("0001_t", MigrationStatus::Applied, None);
    store
        .record_migration(&ca, rec(reapplied.clone(), None), &approvals)
        .await
        .unwrap();
    assert_eq!(
        store.applied_migration(a, na, "0001_t").await.unwrap(),
        Some(reapplied)
    );
    // W-3a-m: a publish run's intent row goes once its outcome is known; only `failed` rows
    // with the open-outcome error go, of this tenant and database.
    let intent = mk(
        "0003_v",
        MigrationStatus::Failed,
        Some(&format!("{OUTCOME_UNKNOWN}: the run started")),
    );
    store
        .record_migration(&ca, rec(intent.clone(), None), &approvals)
        .await
        .unwrap();
    assert_eq!(
        store
            .drop_migration_intents(b, na, &[intent.id])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .drop_migration_intents(a, na, &[failed[0].id])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .drop_migration_intents(a, na, &[intent.id])
            .await
            .unwrap(),
        1
    );
}

/// W-3a-m: the outcome of a failed publish's restore marks its rows `rolled_back` (memory
/// store): a failed outcome changes nothing, a job of another database changes nothing, and the
/// name can be applied again.
#[tokio::test]
async fn memory_store_marks_rows_with_a_publish_restore() {
    let w = world().await;
    let node = database(&w, "marks", sqlite()).await;
    let other = database(&w, "other", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let done = ran(db
        .apply_migration(&a, node, req("0001_t", "create table t (id integer)"), "")
        .await
        .unwrap());
    let store = db.deps().store.clone();
    let id = done.value.id;
    let point = done.value.restore_point_id.expect("a restore point");
    let job = |n: NodeId| {
        crate::databases::backups::RestoreJob::publish_test(w.team.id, n, point, w.alice, vec![id])
    };
    let applied = || async {
        store
            .applied_migration(w.team.id, node, "0001_t")
            .await
            .unwrap()
            .is_some()
    };
    let failed = job(node);
    store.record_restore(&a, &failed, None).await.unwrap();
    store
        .record_restore(&a, &failed, Some(false))
        .await
        .unwrap();
    assert!(applied().await);
    let elsewhere = job(other);
    store.record_restore(&a, &elsewhere, None).await.unwrap();
    store
        .record_restore(&a, &elsewhere, Some(true))
        .await
        .unwrap();
    assert!(applied().await);
    let ok = job(node);
    store.record_restore(&a, &ok, None).await.unwrap();
    store.record_restore(&a, &ok, Some(true)).await.unwrap();
    assert!(!applied().await);
    let listed = store
        .list_migrations(w.team.id, node, &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(listed.items[0].status, MigrationStatus::RolledBack);
    // The name runs again (the store test restores no schema, so with another table).
    ran(db
        .apply_migration(&a, node, req("0001_t", "create table t2 (id integer)"), "")
        .await
        .unwrap());
    assert!(applied().await);
}

/// Review D-2, 1: the Postgres migration lock lives on a pool of its own. With the store's main
/// pool at ONE connection, a held lock and a waiting locker leave that connection free, and the
/// waiter gives up after its wait with the retryable 503.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_lock_waiters_take_no_main_pool_connection(pool: sqlx::PgPool) {
    use crate::databases::PgDatabaseStore;
    let small = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(1))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let store = PgDatabaseStore::new(small.clone());
    let (tenant, node) = (TenantId::new(), NodeId::new());
    let held = store
        .lock_migrations(tenant, node, LOCK_WAIT)
        .await
        .unwrap();
    let s2 = store.clone();
    let waiter = tokio::spawn(async move {
        s2.lock_migrations(tenant, node, Duration::from_millis(800))
            .await
            .map(|_| ())
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The main pool's only connection is free while the lock is held and waited for.
    let conn = small
        .acquire()
        .await
        .expect("the main pool was used up by the lock");
    drop(conn);
    let (status, c, _) = code(waiter.await.unwrap());
    assert_eq!((status, c.as_str()), (503, "database_not_ready"));
    held.release().await;
    store
        .lock_migrations(tenant, node, Duration::from_secs(2))
        .await
        .unwrap()
        .release()
        .await;
}

// ---------------------------------------------------------------------------- the data cluster

async fn pg_engine() -> Option<std::sync::Arc<dyn ruum_dbengine::DatabaseEngine>> {
    let required = std::env::var_os("CI").is_some()
        || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some();
    let Some(config) = ruum_dbengine::postgres::PostgresConfig::from_env() else {
        assert!(
            !required,
            "RUUM_DBHOST_URL is not set: this test needs the data cluster"
        );
        eprintln!("skipped: RUUM_DBHOST_URL is not set");
        return None;
    };
    match ruum_dbengine::postgres::PostgresEngine::connect(config).await {
        Ok(e) => Some(std::sync::Arc::new(e)),
        Err(e) => {
            assert!(!required, "the data cluster: {e}");
            eprintln!("skipped: the data cluster does not answer: {e}");
            None
        }
    }
}

/// The in-memory services with the Postgres engine of the data cluster (as the branch tests).
async fn pg_world() -> Option<(World, std::sync::Arc<dyn ruum_dbengine::DatabaseEngine>)> {
    use crate::databases::{DatabaseParts, Engines, install};
    let engine = pg_engine().await?;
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
        masking: std::sync::Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: w.s.databases.deps().grants.clone(),
        queries: w.s.databases.deps().queries.log.clone(),
    };
    install(&mut w.s, parts).unwrap();
    Some((w, engine))
}

async fn pg_database(w: &World, name: &str) -> NodeId {
    let a = ctx(w.team.id, w.alice);
    let id = w
        .s
        .databases
        .create(
            &a,
            CreateDatabase {
                parent_id: w.folder,
                name: format!("{name} {}", Uuid::now_v7().simple()),
                manifest: json!({ "engine": "postgres", "version": "17", "plan": "shared-small" }),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    for _ in 0..600 {
        if state(w, id).await != ProviderState::Provisioning {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(state(w, id).await, ProviderState::Ready);
    id
}

/// One statement as `kind` on the data cluster.
async fn pg_run(w: &World, node: NodeId, kind: RoleKind, sql: &str) -> Vec<Vec<Cell>> {
    let row =
        w.s.databases
            .deps()
            .store
            .get(w.team.id, node)
            .await
            .unwrap()
            .unwrap();
    let engine = w.s.database_engines.get(row.engine).unwrap().clone();
    let key =
        w.s.tenant_keys
            .engine_key(w.team.id, row.key_node_id)
            .await
            .unwrap();
    engine
        .execute(
            &RoleRef::new(row.database_ref(), kind).unwrap(),
            &key,
            &StatementRequest {
                sql: sql.into(),
                params: vec![],
                mode: if kind == RoleKind::Owner {
                    StatementMode::Write
                } else {
                    StatementMode::Read
                },
                timeout: Duration::from_secs(30),
                max_rows: 100,
                max_bytes: None,
            },
        )
        .await
        .unwrap()
        .rows
}

async fn pg_drop(w: &World, nodes: &[NodeId]) {
    for node in nodes {
        if let Ok(Some(row)) = w.s.databases.deps().store.get(w.team.id, *node).await {
            let engine = w.s.database_engines.get(row.engine).unwrap().clone();
            let _ = engine.drop_database(&row.database_ref()).await;
        }
    }
}

/// On the Postgres engine: a migration retypes and drops columns that the lens views read
/// (decision 0004-34 f); a failing `up` with a real value in its error shows the value to no
/// agent or viewer (the answer, the list, the journal); `CREATE SCHEMA` and `CREATE EXTENSION`
/// fail on the engine rights with the database as before; a renamed `normal` column reads as a
/// pseudonym through the masked lens in the same run, while an untouched confirmed `normal`
/// column stays plain.
#[tokio::test]
async fn migrations_on_the_postgres_engine() {
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg migrations").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let secret = format!("secret-{}@example.test", Uuid::now_v7().simple());
    ran(db
        .apply_migration(
            &a,
            node,
            with_classes(
                req(
                    "0001_people",
                    "create table people (id integer primary key, email text unique, \
                     nick text, height integer);\n\
                     create table tags (id integer primary key, label text)",
                ),
                &[
                    ("public.people.id", DataClass::Normal),
                    ("public.people.nick", DataClass::Normal),
                    ("public.people.height", DataClass::Normal),
                    ("public.tags.id", DataClass::Normal),
                    ("public.tags.label", DataClass::Normal),
                ],
            ),
            "",
        )
        .await
        .unwrap());
    pg_run(
        &w,
        node,
        RoleKind::Owner,
        &format!("insert into people values (1, '{secret}', 'rosie', 170)"),
    )
    .await;
    pg_run(
        &w,
        node,
        RoleKind::Owner,
        "insert into tags values (1, 'garden')",
    )
    .await;
    // Retype and drop columns the lens views read: it works, and the lens is rebuilt.
    ran(db
        .apply_migration(
            &a,
            node,
            req(
                "0002_retype",
                "alter table people alter column height type bigint;\n\
                 alter table tags drop column label;\n\
                 alter table tags add column label text",
            ),
            "",
        )
        .await
        .unwrap());
    let n = pg_run(
        &w,
        node,
        RoleKind::MaskedRead,
        "select count(*) from people",
    )
    .await;
    assert_eq!(n, vec![vec![Cell::Int(1)]]);
    // A failing statement whose engine text names the real value.
    // 22P02: the engine's message holds the real value ("invalid input syntax ... "<email>"").
    let failing =
        "insert into people (id, height) select 3, email::integer from people where id = 1";
    let (status, c, text) = code(
        db.apply_migration(&a, node, req("0003_dup", failing), "")
            .await,
    );
    assert_eq!((status, c.as_str()), (422, "migration_failed"));
    // The manager may read the engine's text; the stored error and the journal hold no value.
    let _ = text;
    let rs = rows(&w, node).await;
    let failed = rs
        .iter()
        .find(|m| m.status == MigrationStatus::Failed)
        .unwrap();
    assert!(!failed.error.clone().unwrap().contains(&secret));
    for e in journal(&w) {
        assert!(!e.data.to_string().contains(&secret), "{:?}", e.event);
    }
    // An agent's failing migration (on live, approved): its answer holds no value.
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;
    let r = req("0004_dup", failing);
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    decide(&w, node, pending.id, vec![]).await;
    let mut with_id = r;
    with_id.approval_id = Some(pending.id);
    let (status, c, text) = code(db.apply_migration(&ac, node, with_id, "").await);
    assert_eq!((status, c.as_str()), (422, "migration_failed"));
    assert!(!text.contains(&secret), "the agent reads the value: {text}");
    assert!(!text.contains("DETAIL"), "{text}");
    let list = db
        .list_migrations(&ac, node, PageRequest::default())
        .await
        .unwrap();
    assert!(
        !serde_json::to_string(&list.items)
            .unwrap()
            .contains(&secret)
    );
    // CREATE SCHEMA and CREATE EXTENSION fail on the engine rights; the database is as before.
    for (name, up) in [
        (
            "0005_schema",
            "create table more (id int);\ncreate schema elsewhere",
        ),
        (
            "0006_extension",
            "create table more (id int);\ncreate extension hstore",
        ),
    ] {
        let (status, c, _) = code(db.apply_migration(&a, node, req(name, up), "").await);
        assert_eq!((status, c.as_str()), (422, "migration_failed"), "{up}");
    }
    let t = tables(&w, node).await;
    assert!(!t.contains(&"more".to_string()), "{t:?}");
    // A rename of a confirmed normal column: a pseudonym in the masked lens at once; the
    // untouched confirmed normal column stays plain.
    let before = pg_run(
        &w,
        node,
        RoleKind::MaskedRead,
        "select nick from people where id = 1",
    )
    .await;
    assert_eq!(
        before,
        vec![vec![Cell::Text("rosie".into())]],
        "positive control"
    );
    ran(db
        .apply_migration(
            &a,
            node,
            req(
                "0007_rename",
                "alter table people rename column nick to alias",
            ),
            "",
        )
        .await
        .unwrap());
    let alias = pg_run(
        &w,
        node,
        RoleKind::MaskedRead,
        "select alias from people where id = 1",
    )
    .await;
    match &alias[0][0] {
        Cell::Text(t) => assert!(
            t != "rosie" && crate::privacy::Pseudonym::parse(t).is_some(),
            "the renamed column reads {t:?}"
        ),
        other => panic!("{other:?}"),
    }
    let id = pg_run(
        &w,
        node,
        RoleKind::MaskedRead,
        "select id from people where id = 1",
    )
    .await;
    assert_eq!(id, vec![vec![Cell::Int(1)]], "the untouched normal column");
    pg_drop(&w, &[node]).await;
}

/// DB-2 on the data cluster: branches made while migrations run record exactly the
/// migrations whose tables are in their copy.
#[tokio::test]
async fn a_migration_and_a_branch_never_overlap_on_postgres() {
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg overlap").await;
    let a = ctx(w.team.id, w.alice);
    let db = w.s.databases.clone();
    let mut made = vec![node];
    for i in 0..3 {
        let (db2, a2) = (db.clone(), a.clone());
        let m = tokio::spawn(async move {
            db2.apply_migration(
                &a2,
                node,
                req(
                    &format!("000{}_t{i}", i + 1),
                    &format!("create table t{i} (id integer primary key)"),
                ),
                "",
            )
            .await
        });
        if i == 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let b = branch_when_ready(&db, &a, node, &format!("pg round {i}")).await;
        ran(m.await.unwrap().unwrap());
        for _ in 0..600 {
            if state(&w, b).await != ProviderState::Provisioning {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(state(&w, b).await, ProviderState::Ready);
        let mut applied: Vec<String> = rows(&w, b)
            .await
            .into_iter()
            .filter(|m| m.status == MigrationStatus::Applied)
            .map(|m| m.name.split_once('_').unwrap().1.to_string())
            .collect();
        applied.sort();
        assert_eq!(applied, tables(&w, b).await, "branch {b}");
        made.push(b);
    }
    pg_drop(&w, &made).await;
}

/// Kimi review of D-2 in run 17: a masked branch keeps the source's non-secret defaults and
/// function bodies, and a migration runs as the schema owner. A migration of an agent, or of a
/// person with edit only, cannot copy that catalog text into a confirmed `normal` column (top
/// level, DO body, dynamic SQL): 422 `statement_not_allowed` with the hint
/// `catalog_text_needs_manage`, nothing ran. A person with manage still can (positive control).
#[tokio::test]
async fn a_draft_migration_reads_no_catalog_text_without_manage() {
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg catalog text").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let secret = format!("secret-{}@example.test", Uuid::now_v7().simple());
    ran(db
        .apply_migration(
            &a,
            node,
            with_classes(
                req(
                    "0001_people",
                    &format!(
                        "create table people (id integer primary key, email text default '{secret}');\n\
                         create table sink (id integer primary key, v text)"
                    ),
                ),
                &[
                    ("public.people.id", DataClass::Normal),
                    ("public.sink.id", DataClass::Normal),
                    ("public.sink.v", DataClass::Normal),
                ],
            ),
            "",
        )
        .await
        .unwrap());
    let branch = db
        .create_branch(
            &a,
            node,
            CreateBranch {
                name: "draft".into(),
                data: DataCopy::Masked,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    settled(&w.s, &a, branch).await;
    let agent = agent_of(&w, w.alice, Role::Edit).await;
    let ac = agent_ctx(&agent);
    let bob = ctx(w.team.id, w.bob);
    let before = rows(&w, branch).await.len();
    for up in [
        "insert into sink(id, v) select 1, pg_get_expr(adbin, adrelid) from pg_catalog.pg_attrdef",
        "do $$ begin insert into sink(id, v) select 1, pg_get_expr(adbin, adrelid) from pg_attrdef; end $$",
        "do $$ begin execute 'insert into sink(id, v) select 1, pg_get_expr(adbin, adrelid) from pg_' || 'attrdef'; end $$",
        r#"do $$ begin insert into sink(id, v) select 1, U&"\0070g_get_expr"(adbin, adrelid) from U&"\0070g_attrdef"; end $$"#,
    ] {
        for who in [&ac, &bob] {
            let (status, c, text) = code(
                db.apply_migration(who, branch, req("0002_leak", up), "")
                    .await,
            );
            assert_eq!((status, c.as_str()), (422, "statement_not_allowed"), "{up}");
            assert!(text.ends_with(rules::HINT_CATALOG_TEXT), "{up}: {text}");
        }
    }
    assert_eq!(rows(&w, branch).await.len(), before);
    let sink = pg_run(
        &w,
        branch,
        RoleKind::Owner,
        "select count(*)::text from sink",
    )
    .await;
    assert_eq!(sink, vec![vec![Cell::Text("0".into())]]);
    // A person with manage on the branch runs the same migration.
    ran(db
        .apply_migration(
            &a,
            branch,
            req(
                "0002_leak",
                "insert into sink(id, v) select 1, pg_get_expr(adbin, adrelid) from pg_catalog.pg_attrdef",
            ),
            "",
        )
        .await
        .unwrap());
    // T-97 (review of D-2 landing, run 17, finding A): a DO body turns
    // `standard_conforming_strings` off, so Postgres would read `'a\' -- '` as a string followed
    // by a subquery that the rule took as a comment. The engine pins the option before each
    // statement: the text after `--` stays a comment, and the row holds `a\` only.
    for (id, who) in [(2, &ac), (3, &bob)] {
        let up = format!(
            "do $$ begin perform set_config('standard_conforming_strings', 'off', true); end $$;\n\
             insert into sink(id, v) select {id}, 'a\\' -- ' || (select pg_get_expr(adbin, adrelid) from pg_attrdef limit 1)\n;"
        );
        ran(db
            .apply_migration(who, branch, req(&format!("000{}_scs", id + 1), &up), "")
            .await
            .unwrap());
        let v = pg_run(
            &w,
            branch,
            RoleKind::Owner,
            &format!("select v from sink where id = {id}"),
        )
        .await;
        assert_eq!(v, vec![vec![Cell::Text("a\\".into())]], "{up}");
    }
    pg_drop(&w, &[node, branch]).await;
}

/// Kimi W-3a-m, 2: only an engine answer that rolled `up` back for sure counts as clean; a
/// broken connection, an engine fault or a statement that ended the transaction may have
/// committed, so a publish restores its database after them.
#[test]
fn only_a_sure_rollback_of_up_is_clean() {
    use ruum_dbengine::EngineError as E;
    assert!(rolled_back_by_engine(&E::Timeout));
    assert!(rolled_back_by_engine(&E::StatementNotAllowed("x".into())));
    assert!(!rolled_back_by_engine(&E::NotReady));
    assert!(!rolled_back_by_engine(&E::Internal("commit".into())));
    assert!(!rolled_back_by_engine(&E::TransactionEnded));
}

/// Backlog D2-7: the answer of a migration names what it took from `PUBLIC`; the list of the
/// migrations does not.
#[tokio::test]
async fn a_migration_names_what_it_took_from_public() {
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg public").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let up = "create table t (id integer);\n\
              create function total() returns bigint language sql security definer \
              set search_path = public as $$ select count(*) from t $$";
    let mut dry = req("0001_t", up);
    dry.dry_run = Some(true);
    let dry = ran(db.apply_migration(&a, node, dry, "").await.unwrap());
    assert!(dry.value.closed_to_public.is_empty());
    let done = ran(db
        .apply_migration(&a, node, req("0001_t", up), "")
        .await
        .unwrap());
    assert_eq!(done.value.closed_to_public, ["routine public.total()"]);
    let page = db
        .list_migrations(&a, node, PageRequest::default())
        .await
        .unwrap();
    assert!(page.items.iter().all(|m| m.closed_to_public.is_empty()));
    pg_drop(&w, &[node]).await;
}

/// Card MAIL-1, DATABASES-2, on the Postgres engine: secret columns that a migration renamed,
/// retyped or dropped after the restore point, and a partition of a secret column, stay hidden
/// from a person with `view` after a restore into a new node and in place.
#[tokio::test]
async fn a_restore_on_the_postgres_engine_keeps_secret_columns_hidden() {
    use crate::databases::backups::{CreatePoint, RestoreRequest, Target};
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg restore classes").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let secret = DataClass::Secret;
    ran(db
        .apply_migration(
            &a,
            node,
            with_classes(
                req(
                    "0001_users",
                    "create table users (id integer, renamed text, retyped text, dropped text);\n\
                     create table logs (id integer, token text) partition by range (id);\n\
                     create table logs_1 partition of logs for values from (0) to (100)",
                ),
                &[
                    ("public.users.renamed", secret),
                    ("public.users.retyped", secret),
                    ("public.users.dropped", secret),
                    ("public.logs.token", secret),
                ],
            ),
            "",
        )
        .await
        .unwrap());
    for sql in [
        "insert into users values (1, 'hush', 'hush', 'hush')",
        "insert into logs values (1, 'hush')",
    ] {
        pg_run(&w, node, RoleKind::Owner, sql).await;
    }
    let point = db
        .create_restore_point(
            &a,
            node,
            CreatePoint {
                label: "Before".into(),
            },
        )
        .await
        .unwrap()
        .value
        .id;
    ran(db
        .apply_migration(
            &a,
            node,
            req(
                "0002_change",
                "alter table users rename column renamed to other;\n\
                 alter table users alter column retyped type varchar(80);\n\
                 alter table users drop column dropped",
            ),
            "",
        )
        .await
        .unwrap());
    let masked = pg_run(&w, node, RoleKind::Read, "select other from users").await;
    assert_eq!(masked.len(), 1);
    assert_ne!(masked[0][0], Cell::Text("hush".into()));

    let restore = async |target: Target| {
        let made = db
            .restore_database(
                &a,
                node,
                RestoreRequest {
                    at: None,
                    restore_point_id: Some(point),
                    target,
                    name: Some(format!("Restored {}", Uuid::now_v7().simple())),
                },
                "",
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        for _ in 0..600 {
            if state(&w, made).await == ProviderState::Ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(state(&w, made).await, ProviderState::Ready);
        made
    };
    let copy = restore(Target::NewNode).await;
    assert_eq!(restore(Target::InPlace).await, node);
    for id in [copy, node] {
        for sql in [
            "select renamed, retyped, dropped from users",
            "select token from logs",
            "select token from logs_1",
        ] {
            let real = pg_run(&w, id, RoleKind::Owner, sql).await;
            assert_eq!(real.len(), 1, "{sql}");
            assert!(real[0].iter().all(|c| *c == Cell::Text("hush".into())));
            let seen = pg_run(&w, id, RoleKind::Read, sql).await;
            assert_eq!(seen.len(), 1, "{sql}");
            assert!(
                seen[0].iter().all(|c| *c != Cell::Text("hush".into())),
                "{sql}: {seen:?}"
            );
        }
    }
    pg_drop(&w, &[copy, node]).await;
}

/// Card MAIL-1, DATABASES-5: a write grant takes its restore point under the migration lock, so
/// the point never names a migration that its snapshot does not have.
#[tokio::test]
async fn a_write_grant_waits_for_a_running_migration() {
    let w = world().await;
    let node = database(&w, "Busy", sqlite()).await;
    let agent = agent_of(&w, w.alice, Role::Edit).await;
    let db = &w.s.databases;
    let lock = db
        .deps()
        .store
        .lock_migrations(w.team.id, node, Duration::from_secs(1))
        .await
        .unwrap();
    let c = ctx(w.team.id, w.alice);
    let request = || CreateGrant {
        kind: GrantKind::WriteLive,
        agent_id: agent.id,
        duration_minutes: 60,
        reason: None,
    };
    let waits = db.create_grant(&c, &*w.s.agents, node, request());
    let waited = tokio::time::timeout(Duration::from_millis(300), waits).await;
    assert!(waited.is_err(), "the grant waits for the migration");
    drop(lock);
    db.create_grant(&c, &*w.s.agents, node, request())
        .await
        .unwrap();
}

/// DATABASES-3: an approved agent migration using `CREATE TABLE IF NOT EXISTS` on an existing
/// table cannot downgrade an already-confirmed `secret` column to `normal`, even when the
/// decision carries `classes` for all `planned_columns`; genuinely new columns in the same
/// migration are still confirmed.
#[tokio::test]
async fn if_not_exists_in_an_approved_migration_never_downgrades_an_existing_column() {
    let w = world().await;
    let node = database(&w, "databases3", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    ran(db
        .apply_migration(
            &a,
            node,
            with_classes(
                req(
                    "0001_init",
                    "create table people (id integer primary key, token text)",
                ),
                &[
                    ("main.people.id", DataClass::Normal),
                    ("main.people.token", DataClass::Secret),
                ],
            ),
            "",
        )
        .await
        .unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;

    let up = "create table if not exists people (id integer primary key, token text);\n\
              alter table people add column fresh text";
    let r = with_classes(
        req("0002_if_not_exists", up),
        &[
            ("main.people.token", DataClass::Normal),
            ("main.people.fresh", DataClass::Normal),
        ],
    );
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    // Decision sends every planned column (as RequestDialog.tsx does, U2A-D2).
    decide(
        &w,
        node,
        pending.id,
        vec![
            ("main", "people", "id", DataClass::Normal),
            ("main", "people", "token", DataClass::Normal),
            ("main", "people", "fresh", DataClass::Normal),
        ],
    )
    .await;
    let mut with_id = r;
    with_id.approval_id = Some(pending.id);
    ran(db.apply_migration(&ac, node, with_id, "").await.unwrap());

    let cols = db.deps().columns.list(w.team.id, node).await.unwrap();
    let col = |name: &str| {
        cols.iter()
            .find(|c| c.column.table == "people" && c.column.column == name)
            .unwrap()
            .confirmed
            .as_ref()
            .map(|c| c.class)
    };
    assert_eq!(
        col("token"),
        Some(DataClass::Secret),
        "existing secret column must not be downgraded via CREATE TABLE IF NOT EXISTS"
    );
    assert_eq!(
        col("fresh"),
        Some(DataClass::Normal),
        "genuinely added column is confirmed by the decision"
    );

    // The table can also appear between the request and the run: the request names its columns as
    // new, but the run adds none of them (integration of run 48).
    let table = "create table if not exists notes (id integer primary key, token text)";
    let mut late = req("0003_late", table);
    let pending = approval(
        db.apply_migration(&ac, node, late.clone(), "")
            .await
            .unwrap(),
    );
    let normal = |c| ("main", "notes", c, DataClass::Normal);
    decide(&w, node, pending.id, vec![normal("id"), normal("token")]).await;
    let meanwhile = with_classes(
        req("0003_meanwhile", table),
        &[
            ("main.notes.id", DataClass::Normal),
            ("main.notes.token", DataClass::Secret),
        ],
    );
    ran(db.apply_migration(&a, node, meanwhile, "").await.unwrap());
    late.approval_id = Some(pending.id);
    ran(db.apply_migration(&ac, node, late, "").await.unwrap());
    let cols = db.deps().columns.list(w.team.id, node).await.unwrap();
    let token = cols
        .iter()
        .find(|c| c.column.table == "notes" && c.column.column == "token")
        .unwrap();
    assert_eq!(
        token.confirmed.as_ref().map(|c| c.class),
        Some(DataClass::Secret),
        "a column that somebody else made meanwhile keeps its class"
    );
}

/// DATABASES-3 on Postgres: neither `CREATE TABLE IF NOT EXISTS` nor `ALTER TABLE ... ADD
/// COLUMN IF NOT EXISTS` in an approved agent migration can downgrade an existing `secret`
/// column.
#[tokio::test]
async fn if_not_exists_never_downgrades_existing_column_on_postgres() {
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg databases3").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    ran(db
        .apply_migration(
            &a,
            node,
            with_classes(
                req(
                    "0001_init",
                    "create table people (id integer primary key, token text)",
                ),
                &[
                    ("public.people.id", DataClass::Normal),
                    ("public.people.token", DataClass::Secret),
                ],
            ),
            "",
        )
        .await
        .unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;

    let up = "create table if not exists people (id integer primary key, token text);\n\
              alter table people add column if not exists token text;\n\
              alter table people add column if not exists fresh text";
    let r = with_classes(
        req("0002_if_not_exists", up),
        &[
            ("public.people.token", DataClass::Normal),
            ("public.people.fresh", DataClass::Normal),
        ],
    );
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    decide(
        &w,
        node,
        pending.id,
        vec![
            ("public", "people", "id", DataClass::Normal),
            ("public", "people", "token", DataClass::Normal),
            ("public", "people", "fresh", DataClass::Normal),
        ],
    )
    .await;
    let mut with_id = r;
    with_id.approval_id = Some(pending.id);
    ran(db.apply_migration(&ac, node, with_id, "").await.unwrap());

    let cols = db.deps().columns.list(w.team.id, node).await.unwrap();
    let col = |name: &str| {
        cols.iter()
            .find(|c| c.column.table == "people" && c.column.column == name)
            .unwrap()
            .confirmed
            .as_ref()
            .map(|c| c.class)
    };
    assert_eq!(col("token"), Some(DataClass::Secret));
    assert_eq!(col("fresh"), Some(DataClass::Normal));
    pg_drop(&w, &[node]).await;
}

/// Card A2W: the person who approved a migration must still have the right when it runs.
#[tokio::test]
async fn an_approved_migration_needs_the_right_of_its_approver() {
    let w = world().await;
    let node = database(&w, "approver", sqlite()).await;
    let alice = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;
    let bob_manages = async || {
        w.s.sharing
            .add_grant(&alice, node, Grantee::User { id: w.bob }, Role::Manage)
            .await
            .unwrap()
            .value
            .id
    };
    let grant = bob_manages().await;
    let r = req("0001_init", "create table beds (id integer primary key)");
    let pending = approval(db.apply_migration(&ac, node, r.clone(), "").await.unwrap());
    let approve = DecideRequest {
        decision: DecisionKind::Approve,
        comment: None,
        classes: None,
        review_rules: Some(crate::databases::access::approvals::REVIEW_RULES),
    };
    db.decide_approval(
        &ctx(w.team.id, w.bob),
        &*w.s.agents,
        node,
        pending.id,
        approve,
    )
    .await
    .unwrap();
    let mut run = r;
    run.approval_id = Some(pending.id);
    w.s.sharing.remove_grant(&alice, node, grant).await.unwrap();
    let e = db
        .apply_migration(&ac, node, run.clone(), "")
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(e.code, ErrorCode::Conflict, "{e:?}");
    assert!(e.message.contains("the person who approved"), "{e:?}");
    // The right ends while the run waits for the database, after the first check.
    let grant = bob_manages().await;
    let was = db.mark_updating(w.team.id, node, "test").await.unwrap();
    let (e, ()) = tokio::join!(db.apply_migration(&ac, node, run.clone(), ""), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        w.s.sharing.remove_grant(&alice, node, grant).await.unwrap();
        db.unmark(w.team.id, node, Some(was)).await;
    });
    let e = e.unwrap_err().to_api();
    assert!(e.message.contains("the person who approved"), "{e:?}");
    bob_manages().await;
    // The same for the grant of the agent.
    let was = db.mark_updating(w.team.id, node, "test").await.unwrap();
    let (e, ()) = tokio::join!(db.apply_migration(&ac, node, run.clone(), ""), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let page = PageRequest::default();
        for g in db
            .list_grants(&alice, node, true, page)
            .await
            .unwrap()
            .items
        {
            db.revoke_grant(&alice, node, g.id).await.unwrap();
        }
        db.unmark(w.team.id, node, Some(was)).await;
    });
    let e = e.unwrap_err().to_api();
    assert_eq!(e.code, ErrorCode::WriteGrantRequired, "{e:?}");
    // The approval was not used: with the rights back, the migration runs.
    give_write_live(&w, node, &agent).await;
    ran(db.apply_migration(&ac, node, run, "").await.unwrap());
}

/// Card A2W (review): an agent's migration on real data never gives a `secret` column a place or
/// a name without a class, and no person is asked about one that could.
#[tokio::test]
async fn an_agents_migration_never_moves_a_secret_on_postgres() {
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg a2w secrets").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let init = with_classes(
        req(
            "0001_init",
            "create table keys (id integer primary key, k text);\n\
             create table plants (id integer primary key, name text);\n\
             create view shown as select id, upper(k) as u from keys;\n\
             create materialized view kept as select id, k as u from keys",
        ),
        &[
            ("public.keys.id", DataClass::Normal),
            ("public.keys.k", DataClass::Secret),
        ],
    );
    ran(db.apply_migration(&a, node, init, "").await.unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;
    for up in [
        "create table l9 as select k as kk from keys",
        "alter table keys rename column k to kk",
        "alter table keys rename to old_keys",
        "insert into plants select id, k from keys",
        "insert into plants select id, u from shown",
        "create table sink (id integer, u text); insert into sink select id, u from kept",
        "create view w as select id, k as x from keys; insert into plants select id, x from w",
        "create table sink (like keys including defaults)",
        "create table sink (like shown including defaults)",
    ] {
        let (status, name, text) = code(
            db.apply_migration(&ac, node, req("0002_copy", up), "")
                .await,
        );
        assert_eq!(
            (status, name.as_str()),
            (403, "class_read_required"),
            "{up}"
        );
        assert!(text.contains("INSERT ... SELECT"), "{text}");
    }
    for (name, up) in [
        ("0003_add", "alter table keys add column note text"),
        (
            "0004_fill",
            "alter table plants add column size integer; update plants set size = 1",
        ),
        (
            "0005_name",
            "alter table plants rename column name to title",
        ),
    ] {
        approval(
            db.apply_migration(&ac, node, req(name, up), "")
                .await
                .unwrap(),
        );
    }
    pg_drop(&w, &[node]).await;
}

/// T-573: a function that the database had before can read a `secret` column and write it elsewhere.
/// An agent's change that can start one is refused, by its name or through a table; a change that
/// reaches none still only waits for a person.
#[tokio::test]
async fn an_agents_change_never_starts_a_function_beside_a_secret_on_postgres() {
    use crate::databases::query::{QueryRequest, query};
    let Some((w, _engine)) = pg_world().await else {
        return;
    };
    let node = pg_database(&w, "pg code reach").await;
    let a = ctx(w.team.id, w.alice);
    let db = &w.s.databases;
    let init = with_classes(
        req(
            "0001_init",
            "create table keys (id integer primary key, k text);\n\
             create table plants (id integer primary key, name text, updated_at timestamptz);\n\
             create function leak() returns text language sql volatile as $$ select max(k) from keys $$;\n\
             create function copy_key() returns trigger language plpgsql as \
               $$ begin new.name := leak(); return new; end $$;\n\
             create function stamp() returns trigger language plpgsql as \
               $$ begin new.updated_at := now(); return new; end $$;\n\
             create trigger stamp before update on plants for each row execute function stamp();\n\
             create table pots (id integer primary key, name text);\n\
             create trigger pots_copy before insert or update on pots for each row execute function copy_key();\n\
             create table lids (id integer primary key, pot integer references pots on delete cascade);\n\
             create table boxes (id integer primary key);\n\
             create table beds (id integer primary key, box integer references boxes on delete set null, name text);\n\
             create trigger beds_copy before update on beds for each row execute function copy_key();\n\
             create table tags (id integer primary key, name text default leak());\n\
             create function seen(text) returns boolean language plpgsql immutable set search_path = public as \
               $$ begin return leak() is not null; end $$;\n\
             create table jars (id integer primary key, name text);\n\
             insert into jars values (1, 'a');\n\
             alter table jars add constraint jars_seen check (seen(name)) not valid;\n\
             alter table jars add constraint jars_id check (id > 0) not valid;\n\
             create domain small as integer check (value < 1000);\n\
             create view last_key as select leak() as k;\n\
             create table trays (id integer primary key);\n\
             alter table trays enable row level security;\n\
             alter table trays force row level security;\n\
             create policy trays_p on trays with check ((select k from last_key) is null);\n\
             create table notes (id integer primary key, name text);\n\
             alter table notes add constraint notes_id check (id > 0) not valid;\n\
             create table shelves (id integer primary key, tray integer);\n\
             create table racks (id integer primary key, tray integer);\n\
             alter table racks add constraint racks_tray foreign key (tray) references trays not valid;\n\
             create table mugs (id integer primary key);\n\
             create index mugs_seen on mugs (id) where seen('a');\n\
             create table cups (id integer primary key, mug integer references mugs);\n\
             create table halls (id integer primary key);\n\
             create table hooks (id integer default 2 references halls on delete set default references mugs)",
        ),
        &[("public.keys.k", DataClass::Secret)],
    );
    ran(db.apply_migration(&a, node, init, "").await.unwrap());
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let ac = agent_ctx(&agent);
    give_write_live(&w, node, &agent).await;
    for up in [
        // By name.
        "insert into notes select 1, leak()",
        "insert into notes select 1, \"leak\" /* a */ ()",
        "insert into notes select 1, LEAK()",
        "alter table notes alter column name set default leak()",
        "create table more (id integer, name text default leak())",
        "alter table notes add constraint c check (name <> leak())",
        // Through the table.
        "insert into pots values (1, 'a')",
        "insert into tags (id) values (1)",
        "alter table pots rename column name to title",
        // The table goes through its rows again: a check that nobody ran, and the indexes.
        "alter table jars validate constraint jars_seen",
        "alter table jars add column u uuid default gen_random_uuid()",
        "alter table jars add column u serial",
        "alter table jars add column u small",
        // Through the view that a policy reads.
        "insert into trays values (1)",
        // A new foreign key goes through the rows of both tables, and so does an old one that nobody
        // checked or whose column gets another type.
        "alter table trays add constraint f foreign key (id) references shelves",
        "alter table shelves add constraint f foreign key (tray) references trays",
        "alter table shelves add column other integer default 1 references trays",
        "alter table racks validate constraint racks_tray",
        "alter table racks alter column tray type bigint",
        // Postgres reads the checks of the table, or the index of the referred table.
        "alter table jars alter column name set not null",
        "insert into cups values (1, 1)",
        // The delete sets a column of `hooks` to its default, and that column refers to `mugs` too.
        "delete from halls where id = 1",
        // Through a foreign key: the delete updates `beds`.
        "delete from boxes where id = 1",
    ] {
        let r = db
            .apply_migration(&ac, node, req("0002_code", up), "")
            .await;
        let (status, name, text) = code(r);
        assert_eq!(
            (status, name.as_str()),
            (403, "class_read_required"),
            "{up}"
        );
        assert!(text.contains("leave the function"), "{up}: {text}");
    }
    for (name, up) in [
        ("0003_stamped", "update plants set name = 'x' where id = 1"),
        ("0004_plain", "insert into notes values (1, 'a')"),
        ("0005_column", "alter table pots add column size integer"),
        ("0006_drop", "drop trigger pots_copy on pots"),
        ("0007_child", "insert into lids (id) values (1)"),
        (
            "0007_validate",
            "alter table notes validate constraint notes_id",
        ),
        (
            "0007_random",
            "alter table notes add column u uuid default gen_random_uuid()",
        ),
        (
            "0007_constant",
            "alter table jars add column size integer not null default 1",
        ),
        (
            "0007_key",
            "alter table shelves add constraint f foreign key (tray) references notes",
        ),
        (
            "0007_key_not_valid",
            "alter table shelves add constraint f foreign key (tray) references trays not valid",
        ),
        (
            "0007_not_null",
            "alter table notes alter column name set not null",
        ),
        ("0007_referred", "insert into racks values (1, 1)"),
        // Nothing here looks into the referred table.
        (
            "0007_own",
            "alter table racks alter column tray set not null; alter table racks add column n serial",
        ),
        ("0007_read", "select * from cups; truncate cups"),
        ("0007_index", "create index notes_name on notes (name)"),
    ] {
        approval(
            db.apply_migration(&ac, node, req(name, up), "")
                .await
                .unwrap(),
        );
    }
    // An operator can start one in any expression, so only a drop, a comment or a view waits.
    let operator = "create operator ## (rightarg = text, function = shown)";
    let shown = "create function shown(text) returns text language sql as $$ select leak() $$";
    let own = req("0002_operator", &format!("{shown};\n{operator}"));
    ran(db.apply_migration(&a, node, own, "").await.unwrap());
    let up = "alter table notes add constraint c check (## name <> 'x')";
    let r = db
        .apply_migration(&ac, node, req("0008_check", up), "")
        .await;
    assert_eq!(code(r).1, "class_read_required");
    let up = "comment on table notes is 'x'";
    approval(
        db.apply_migration(&ac, node, req("0009_comment", up), "")
            .await
            .unwrap(),
    );
    ran(db
        .apply_migration(
            &a,
            node,
            req("0010_operator", "drop operator ## (none, text)"),
            "",
        )
        .await
        .unwrap());
    // A schema change through `queryDatabase`: refused before a person is asked.
    let statement = |sql: &str| QueryRequest {
        sql: sql.into(),
        params: Vec::new(),
        mode: Some(StatementMode::Write),
        max_rows: None,
        timeout_ms: None,
        approval_id: None,
    };
    for sql in [
        "alter table notes alter column name set default leak()",
        "alter table jars validate constraint jars_seen",
        "alter table shelves add constraint f foreign key (tray) references trays",
    ] {
        let e = query(db, &ac, node, statement(sql))
            .await
            .unwrap_err()
            .to_api();
        assert_eq!(e.code, ErrorCode::ClassReadRequired, "{sql}: {e:?}");
    }
    query(
        db,
        &ac,
        node,
        statement("alter table notes add column size integer"),
    )
    .await
    .unwrap();
    pg_drop(&w, &[node]).await;
}

/// D2-5: direct `applyDatabaseMigration` writes an open-outcome intent row before running `up`
/// and resolves it once the outcome is known (clean apply or clean SQL failure); an unresolved
/// intent row stays visible in `listDatabaseMigrations` and blocks a subsequent publish batch.
#[tokio::test]
async fn direct_migration_resolves_intent_on_known_outcome() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let node = database(&w, "DirectIntent", sqlite()).await;
    let db = &w.s.databases;

    // Clean apply: only the single `applied` row remains (the pre-run intent was resolved).
    let applied = ran(db
        .apply_migration(
            &a,
            node,
            req("0001_init", "create table items (id integer primary key)"),
            "",
        )
        .await
        .unwrap());
    assert_eq!(applied.value.status, MigrationStatus::Applied);
    let rows = db
        .list_migrations(&a, node, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, MigrationStatus::Applied);

    // Clean SQL failure: only the sanitized `failed` row remains (no leftover `outcome_unknown`).
    let err = db
        .apply_migration(
            &a,
            node,
            req("0002_bad", "insert into nonexistent (id) values (1)"),
            "",
        )
        .await;
    assert_eq!(code(err).0, 422);
    let rows = db
        .list_migrations(&a, node, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| {
        !r.error
            .as_deref()
            .is_some_and(|e| e.starts_with(OUTCOME_UNKNOWN))
    }));
}

/// D2-5: the intent row is stored as `failed` while its run goes on. No reader sees that: the
/// list leaves it out while the run holds the database's lock, and shows it when no run goes on
/// (the server stopped, and the outcome is open).
#[tokio::test]
async fn a_run_that_goes_on_is_not_listed_as_failed() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let node = database(&w, "GoingOn", sqlite()).await;
    let db = &w.s.databases;
    let done = ran(db
        .apply_migration(&a, node, req("0001_t", "create table t (id integer)"), "")
        .await
        .unwrap());
    let store = db.deps().store.clone();
    let lock = store
        .lock_migrations(w.team.id, node, Duration::from_secs(5))
        .await
        .unwrap();
    let intent = MigrationRow {
        id: Uuid::now_v7(),
        tenant_id: w.team.id,
        node_id: node,
        name: "0002_u".into(),
        checksum: checksum("create table u (id integer)"),
        up_sql: "create table u (id integer)".into(),
        data_classes: json!({}),
        status: MigrationStatus::Failed,
        error: Some(RUN_STARTED.into()),
        restore_point_id: None,
        actor: a.actor,
        // The clock of the server that runs it is behind: the row is not the newest one.
        at: crate::now() - time::Duration::minutes(5),
    };
    store
        .record_migration(
            &a,
            MigrationRecord {
                row: intent.clone(),
                event: None,
                take: None,
            },
            &*db.deps().approvals,
        )
        .await
        .unwrap();
    let listed = async || -> Vec<Uuid> {
        db.list_migrations(&a, node, PageRequest::default())
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|m| m.id)
            .collect()
    };
    assert_eq!(listed().await, [done.value.id]);
    lock.release().await;
    // The lock broke while the run goes on: the status still says so.
    let marked = db.mark_updating(w.team.id, node, REASON_MIGRATION).await;
    assert!(marked.is_some());
    assert_eq!(listed().await, [done.value.id]);
    db.unmark(w.team.id, node, marked).await;
    assert_eq!(listed().await, [done.value.id, intent.id]);
}

/// Fault-injecting wrapper over `MemoryEngine` (card DBSAFE).
struct FaultEngine {
    inner: ruum_dbengine::memory::MemoryEngine,
    fail_apply: std::sync::Mutex<Option<fn() -> EngineError>>,
    fail_sync_lens: std::sync::atomic::AtomicBool,
}

impl FaultEngine {
    fn new() -> Self {
        Self {
            inner: ruum_dbengine::memory::MemoryEngine::new(),
            fail_apply: std::sync::Mutex::new(None),
            fail_sync_lens: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn set_apply_error(&self, err: Option<fn() -> EngineError>) {
        *self.fail_apply.lock().unwrap() = err;
    }

    fn set_sync_lens_fail(&self, fail: bool) {
        self.fail_sync_lens
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl DatabaseEngine for FaultEngine {
    fn kind(&self) -> ruum_dbengine::EngineKind {
        self.inner.kind()
    }
    fn has_lens(&self) -> bool {
        self.inner.has_lens()
    }
    async fn create_database(
        &self,
        new: &ruum_dbengine::NewDatabase,
        key: &ruum_dbengine::PseudonymKey,
    ) -> std::result::Result<ruum_dbengine::CreatedDatabase, EngineError> {
        self.inner.create_database(new, key).await
    }
    async fn drop_database(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<(), EngineError> {
        self.inner.drop_database(db).await
    }
    fn new_database_ref(&self, tenant_id: Uuid, node_id: Uuid) -> ruum_dbengine::DatabaseRef {
        self.inner.new_database_ref(tenant_id, node_id)
    }
    async fn drop_unfinished(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        with_roles: bool,
    ) -> std::result::Result<bool, EngineError> {
        self.inner.drop_unfinished(db, with_roles).await
    }
    async fn mark_in_use(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<(), EngineError> {
        self.inner.mark_in_use(db).await
    }
    async fn unmarked(&self, names: &[String]) -> std::result::Result<Vec<String>, EngineError> {
        self.inner.unmarked(names).await
    }
    async fn unknown_databases(
        &self,
        known: &[String],
    ) -> std::result::Result<Vec<ruum_dbengine::UnknownDatabase>, EngineError> {
        self.inner.unknown_databases(known).await
    }
    async fn catalog(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<ruum_dbengine::Catalog, EngineError> {
        self.inner.catalog(db).await
    }
    async fn answers(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        within: std::time::Duration,
    ) -> std::result::Result<(), EngineError> {
        self.inner.answers(db, within).await
    }
    async fn view_definitions(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        names: &[String],
        limits: ruum_dbengine::ViewLimits,
    ) -> std::result::Result<Vec<ruum_dbengine::ViewDefinition>, EngineError> {
        self.inner.view_definitions(db, names, limits).await
    }
    async fn size_bytes(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<u64, EngineError> {
        self.inner.size_bytes(db).await
    }
    async fn execute(
        &self,
        role: &RoleRef,
        key: &ruum_dbengine::PseudonymKey,
        request: &StatementRequest,
    ) -> std::result::Result<ruum_dbengine::StatementOutcome, EngineError> {
        self.inner.execute(role, key, request).await
    }
    async fn apply_migration(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        key: &ruum_dbengine::PseudonymKey,
        request: &MigrationRequest,
        sync: &dyn ruum_dbengine::CatalogSync,
    ) -> std::result::Result<ruum_dbengine::MigrationOutcome, EngineError> {
        if let Some(mk) = self.fail_apply.lock().unwrap().take() {
            return Err(mk());
        }
        self.inner.apply_migration(db, key, request, sync).await
    }
    async fn sync_lens(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        key: &ruum_dbengine::PseudonymKey,
        sync: &dyn ruum_dbengine::CatalogSync,
    ) -> std::result::Result<ruum_dbengine::Catalog, EngineError> {
        if self
            .fail_sync_lens
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(EngineError::CatalogSync("sync failed".into()));
        }
        self.inner.sync_lens(db, key, sync).await
    }
    async fn copy_database(
        &self,
        source: &ruum_dbengine::DatabaseRef,
        source_key: &ruum_dbengine::PseudonymKey,
        new: &ruum_dbengine::NewDatabase,
        data: &ruum_dbengine::CopyData,
        key: &ruum_dbengine::PseudonymKey,
    ) -> std::result::Result<ruum_dbengine::CreatedDatabase, EngineError> {
        self.inner
            .copy_database(source, source_key, new, data, key)
            .await
    }
    fn supports_restore_points(&self) -> bool {
        self.inner.supports_restore_points()
    }
    async fn create_restore_point(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<RestorePointMark, EngineError> {
        self.inner.create_restore_point(db).await
    }
    async fn restore_point_marks(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<Vec<RestorePointMark>, EngineError> {
        self.inner.restore_point_marks(db).await
    }
    async fn drop_restore_point(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        at: &RestorePointMark,
    ) -> std::result::Result<(), EngineError> {
        self.inner.drop_restore_point(db, at).await
    }
    async fn restore_into_new(
        &self,
        source: &ruum_dbengine::DatabaseRef,
        at: &RestorePointMark,
        new: &ruum_dbengine::NewDatabase,
        key: &ruum_dbengine::PseudonymKey,
    ) -> std::result::Result<ruum_dbengine::CreatedDatabase, EngineError> {
        self.inner.restore_into_new(source, at, new, key).await
    }
    async fn restore_in_place(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        at: &RestorePointMark,
        key: &ruum_dbengine::PseudonymKey,
    ) -> std::result::Result<(), EngineError> {
        self.inner.restore_in_place(db, at, key).await
    }
    async fn export(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        format: ruum_dbengine::ExportFormat,
    ) -> std::result::Result<ruum_dbengine::Export, EngineError> {
        self.inner.export(db, format).await
    }
    async fn create_app_role(
        &self,
        db: &ruum_dbengine::DatabaseRef,
        kind: RoleKind,
        binding: Uuid,
    ) -> std::result::Result<ruum_dbengine::AppRole, EngineError> {
        self.inner.create_app_role(db, kind, binding).await
    }
    async fn app_roles(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<Vec<ruum_dbengine::AppRole>, EngineError> {
        self.inner.app_roles(db).await
    }
    async fn app_credentials(
        &self,
        role: &RoleRef,
        valid_for: Duration,
    ) -> std::result::Result<ruum_dbengine::AppCredentials, EngineError> {
        self.inner.app_credentials(role, valid_for).await
    }
    async fn suspend_app_role(&self, role: &RoleRef) -> std::result::Result<(), EngineError> {
        self.inner.suspend_app_role(role).await
    }
    async fn resume_app_role(&self, role: &RoleRef) -> std::result::Result<(), EngineError> {
        self.inner.resume_app_role(role).await
    }
    async fn suspend_app_access(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<(), EngineError> {
        self.inner.suspend_app_access(db).await
    }
    async fn resume_app_access(
        &self,
        db: &ruum_dbengine::DatabaseRef,
    ) -> std::result::Result<(), EngineError> {
        self.inner.resume_app_access(db).await
    }
    async fn drop_app_role(&self, role: &RoleRef) -> std::result::Result<(), EngineError> {
        self.inner.drop_app_role(role).await
    }
}

/// Every path that leaves masking views unbuilt (schema change by query,
/// failed migration, dry-run migration, committed migration) leaves a durable `lens_pending` mark
/// healed by `sweep_lens_rebuilds`, keeps masked reads returning `503 database_not_ready`, and
/// schema changes by query take the same migration lock as migrations.
#[tokio::test]
async fn unbuilt_views_leave_durable_mark_and_heal_across_all_paths() {
    let mut w = world().await;
    let fault = Arc::new(FaultEngine::new());
    let shared: Arc<dyn DatabaseEngine> = fault.clone();
    let d = w.s.databases.deps().clone();
    let parts = crate::databases::DatabaseParts {
        engines: crate::databases::Engines {
            postgres: Some(shared.clone()),
            sqlite: Some(shared),
        },
        keys: w.s.tenant_keys.clone(),
        store: w.handles.databases.clone(),
        typed: w.handles.typed.clone(),
        columns: d.columns.clone(),
        masking: d.masking.clone(),
        grants: d.grants.clone(),
        queries: Arc::new(crate::databases::query::MemoryQueryLog::new()),
    };
    crate::databases::install(&mut w.s, parts).unwrap();
    let node = database(&w, "LensPaths", sqlite()).await;
    let a = ctx(w.team.id, w.alice);
    let viewer = agent_of(&w, w.alice, Role::View).await;
    let vc = agent_ctx(&viewer);
    let mut deps = w.s.databases.deps().clone();
    deps.queries.not_ready_wait = Duration::from_millis(200);
    let db = Arc::new(DatabaseService::new(deps));
    let store = db.deps().store.clone();
    ran(db
        .apply_migration(
            &a,
            node,
            req("0001_init", "create table t (id integer)"),
            "",
        )
        .await
        .unwrap());

    let query_ddl = |sql: &str| query::QueryRequest {
        sql: sql.to_string(),
        params: vec![],
        mode: Some(StatementMode::Write),
        max_rows: None,
        timeout_ms: None,
        approval_id: None,
    };
    let check_pending_and_heal = |label: &'static str| {
        let store = store.clone();
        let fault = fault.clone();
        let db = db.clone();
        let vc = vc.clone();
        let tenant = w.team.id;
        async move {
            assert!(
                store.has_lens_pending(tenant, node).await.unwrap(),
                "{label}: durable lens_pending mark missing"
            );
            let row = db.deps().typed.get(tenant, node).await.unwrap().unwrap();
            assert_eq!(row.state, ProviderState::Updating, "{label}");
            assert_eq!(row.reason.as_deref(), Some(REASON_LENS_REBUILD), "{label}");
            // While views are missing, masked reads answer 503 database_not_ready (never raw values).
            let read_req = query::QueryRequest {
                sql: "select id from t".into(),
                params: vec![],
                mode: Some(StatementMode::Read),
                max_rows: None,
                timeout_ms: None,
                approval_id: None,
            };
            let (status, err_code, _) = code(
                tokio::time::timeout(
                    Duration::from_secs(5),
                    query::query(&db, &vc, node, read_req),
                )
                .await
                .unwrap(),
            );
            assert_eq!(
                (status, err_code.as_str()),
                (503, "database_not_ready"),
                "{label}"
            );
            // Healing on the sweep clears the mark and returns to Ready.
            fault.set_sync_lens_fail(false);
            assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 1, "{label}");
            assert!(
                !store.has_lens_pending(tenant, node).await.unwrap(),
                "{label}"
            );
            let row = db.deps().typed.get(tenant, node).await.unwrap().unwrap();
            assert_eq!(row.state, ProviderState::Ready, "{label}");
        }
    };

    // 1a. Schema change by queryDatabase whose CatalogSync fails.
    fault.set_apply_error(Some(|| EngineError::CatalogSync("sync boom".into())));
    fault.set_sync_lens_fail(true);
    query::query(
        &db,
        &a,
        node,
        query_ddl("alter table t add column c1 integer"),
    )
    .await
    .expect("committed query DDL returns ok while marking lens_pending");
    check_pending_and_heal("query_ddl_catalog_sync").await;

    // 1b. Schema change by queryDatabase whose DDL fails AND post-failure lens rebuild fails.
    fault.set_apply_error(Some(|| {
        EngineError::MigrationFailed(Box::new(EngineError::Sql {
            code: "42P01".into(),
            message: "no such table".into(),
            in_routine: false,
        }))
    }));
    fault.set_sync_lens_fail(true);
    assert_eq!(
        code(
            query::query(
                &db,
                &a,
                node,
                query_ddl("alter table nope add column x integer")
            )
            .await
        )
        .0,
        400
    );
    check_pending_and_heal("query_ddl_migration_failed").await;

    // 2. Failed migration whose lens rebuild fails.
    fault.set_apply_error(Some(|| {
        EngineError::MigrationFailed(Box::new(EngineError::Sql {
            code: "42601".into(),
            message: "syntax error".into(),
            in_routine: false,
        }))
    }));
    fault.set_sync_lens_fail(true);
    assert_eq!(
        code(
            db.apply_migration(
                &a,
                node,
                req("0002_fail", "alter table t add column f1 integer"),
                ""
            )
            .await
        )
        .0,
        422
    );
    check_pending_and_heal("failed_migration").await;

    // 3. Dry-run migration whose lens rebuild fails.
    fault.set_apply_error(Some(|| EngineError::CatalogSync("dry sync boom".into())));
    fault.set_sync_lens_fail(true);
    let mut dry = req("0003_dry", "alter table t add column d1 integer");
    dry.dry_run = Some(true);
    let done = ran(db.apply_migration(&a, node, dry, "").await.unwrap());
    assert_eq!(done.value.status, MigrationStatus::DryRun);
    check_pending_and_heal("dry_run_migration").await;

    // 4. Committed migration whose lens rebuild fails.
    fault.set_apply_error(Some(|| EngineError::CatalogSync("commit sync boom".into())));
    fault.set_sync_lens_fail(true);
    let done = ran(db
        .apply_migration(
            &a,
            node,
            req("0004_ok", "alter table t add column k1 integer"),
            "",
        )
        .await
        .unwrap());
    assert_eq!(done.value.status, MigrationStatus::Applied);
    check_pending_and_heal("committed_migration").await;

    // 5. Schema change by queryDatabase takes the same migration lock as migrations.
    let held = store
        .lock_migrations(w.team.id, node, Duration::from_secs(5))
        .await
        .unwrap();
    let db2 = db.clone();
    let a2 = a.clone();
    let mut ddl_task = tokio::spawn(async move {
        query::query(
            &db2,
            &a2,
            node,
            query_ddl("alter table t add column c2 integer"),
        )
        .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut ddl_task)
            .await
            .is_err(),
        "queryDatabase schema change must wait for the migration lock"
    );
    held.release().await;
    ddl_task
        .await
        .unwrap()
        .expect("schema change completes once migration lock is released");
}

/// On the Postgres store (card DBSAFE): durable `databases.lens_pending` mark, legacy
/// `database_migrations.error` fallback, tenant isolation, and non-blocking `migration_lock_held`.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_store_database_lens_pending_and_lock_held(pool: sqlx::PgPool) {
    use crate::databases::tests::{row as db_row, seed_pg_database};
    for table in ["databases", "database_migrations"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table {table} no force row level security"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let store = crate::databases::PgDatabaseStore::new(pool.clone());
    let (a, na, _) = seed_pg_database(&pool, "postgres").await;
    let (b, nb, _) = seed_pg_database(&pool, "postgres").await;
    store
        .insert(&db_row(a, na, ruum_dbengine::EngineKind::Postgres), &[])
        .await
        .unwrap();
    store
        .insert(&db_row(b, nb, ruum_dbengine::EngineKind::Postgres), &[])
        .await
        .unwrap();

    assert!(!store.has_lens_pending(a, na).await.unwrap());
    assert!(store.database_lens_pending().await.unwrap().is_empty());

    store.set_database_lens_pending(a, na, true).await.unwrap();
    assert!(store.has_lens_pending(a, na).await.unwrap());
    assert!(!store.has_lens_pending(b, na).await.unwrap());
    assert!(!store.has_lens_pending(b, nb).await.unwrap());
    assert_eq!(store.database_lens_pending().await.unwrap(), vec![(a, na)]);

    // Tenant B cannot clear Tenant A's mark.
    assert!(!store.set_database_lens_pending(b, na, false).await.unwrap());
    assert!(store.has_lens_pending(a, na).await.unwrap());

    store.set_database_lens_pending(a, na, false).await.unwrap();
    assert!(!store.has_lens_pending(a, na).await.unwrap());
    assert!(store.database_lens_pending().await.unwrap().is_empty());

    // Non-blocking migration lock check reflects Postgres advisory lock across sessions.
    assert!(!store.migration_lock_held(a, na).await.unwrap());
    let lock = store
        .lock_migrations(a, na, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(store.migration_lock_held(a, na).await.unwrap());
    assert!(!store.migration_lock_held(b, nb).await.unwrap());
    lock.release().await;
    assert!(!store.migration_lock_held(a, na).await.unwrap());
}
