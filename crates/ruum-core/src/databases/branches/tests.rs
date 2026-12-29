//! Tests of `schema_only` branches (card D-3a) on the in-memory services (the memory engine).

use super::*;
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::databases::classes::{ConfirmItem, ConfirmRequest};
use crate::databases::tests::{World, ctx, settled, world};
use crate::databases::{CreateDatabase, DatabaseDeps, DatabaseSettings, DatabaseStore};
use crate::providers::Provider;
use crate::tenants::TenantPolicyChange;
use crate::{Services, UserId};
use ruum_dbengine::{RoleKind, RoleRef, StatementMode, StatementRequest, Value as Cell};
use std::time::Duration;

fn code<T>(r: Result<T>) -> (u16, String, String) {
    match r {
        Ok(_) => (200, String::new(), String::new()),
        Err(e) => {
            let a = e.to_api();
            (
                e.http_status(),
                a.code.as_str().to_string(),
                a.hint.unwrap_or_default(),
            )
        }
    }
}

fn schema_only(name: &str) -> CreateBranch {
    CreateBranch {
        name: name.into(),
        data: DataCopy::SchemaOnly,
        on_conflict: OnConflict::Fail,
    }
}

/// A SQLite database `Garden` in `Data` with the table `plants` and two rows.
async fn garden(w: &World) -> NodeId {
    let a = ctx(w.team.id, w.alice);
    let id =
        w.s.databases
            .create(
                &a,
                CreateDatabase {
                    parent_id: w.folder,
                    name: "Garden".into(),
                    manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    assert_eq!(
        settled(&w.s, &a, id).await.status.state,
        ProviderState::Ready
    );
    run_sql(
        &w.s,
        w.team.id,
        id,
        &[
            "create table plants (id integer primary key, latin_name text not null, email text)",
            "insert into plants (id, latin_name, email) values (1, 'Rosa canina', 'a@example.test')",
            "insert into plants (id, latin_name, email) values (2, 'Bellis perennis', null)",
        ],
    )
    .await;
    id
}

/// Runs statements as `owner` and returns the rows of the last one.
pub(in crate::databases) async fn run_sql(
    s: &Services,
    tenant: TenantId,
    id: NodeId,
    sqls: &[&str],
) -> Vec<Vec<Cell>> {
    let row = s
        .databases
        .deps()
        .store
        .get(tenant, id)
        .await
        .unwrap()
        .unwrap();
    let engine = s.database_engines.get(row.engine).unwrap().clone();
    let key = s
        .tenant_keys
        .engine_key(tenant, row.key_node_id)
        .await
        .unwrap();
    let role = RoleRef::new(row.database_ref(), RoleKind::Owner).unwrap();
    let mut last = Vec::new();
    for sql in sqls {
        last = engine
            .execute(
                &role,
                &key,
                &StatementRequest {
                    sql: (*sql).into(),
                    params: vec![],
                    mode: StatementMode::Write,
                    timeout: Duration::from_secs(30),
                    max_rows: 100,
                    max_bytes: None,
                },
            )
            .await
            .unwrap()
            .rows;
    }
    last
}

async fn agent_of(w: &World, user: UserId, max_role: Role) -> Context {
    use crate::agents::{AgentScope, Budget, NewAgent};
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
async fn a_schema_only_branch_has_the_schema_no_rows_and_its_own_key() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    let made = s
        .create_branch(&a, id, schema_only("preview"))
        .await
        .unwrap();
    let b = made.value.node.id;
    assert_eq!(made.value.node.parent_id, Some(id), "a child of its source");
    assert_eq!(made.value.manifest["template"]["node_id"], json!(id));
    let db = settled(&w.s, &a, b).await;
    assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
    assert_eq!(db.branch_of, Some(id));
    assert_eq!(db.branch_data, Some(DataCopy::SchemaOnly));
    let row = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    assert_eq!(
        row.key_node_id,
        Some(b),
        "decision 0004-25: a key of its own"
    );
    assert_eq!(row.branch_of, Some(id));
    // The schema, no rows; the source keeps its rows.
    let n = run_sql(&w.s, w.team.id, b, &["select count(*) from plants"]).await;
    assert_eq!(n, vec![vec![Cell::Int(0)]]);
    let n = run_sql(&w.s, w.team.id, id, &["select count(*) from plants"]).await;
    assert_eq!(n, vec![vec![Cell::Int(2)]]);
    // The branch is a database of its own: a write there leaves the source alone.
    run_sql(
        &w.s,
        w.team.id,
        b,
        &["insert into plants (id, latin_name) values (9, 'Draft')"],
    )
    .await;
    let n = run_sql(&w.s, w.team.id, id, &["select count(*) from plants"]).await;
    assert_eq!(n, vec![vec![Cell::Int(2)]]);
    // The provider holds the branch's key.
    assert!(s.deps().provider.holds_key(w.team.id, b));
}

#[tokio::test]
async fn a_branch_keeps_the_confirmed_classes_and_a_sync_changes_nothing() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    // The source: latin_name confirmed normal, a suggestion on email.
    s.list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    s.confirm_columns(
        &a,
        "https://ruum.localhost",
        id,
        ConfirmRequest {
            columns: vec![ConfirmItem {
                schema: "main".into(),
                table: "plants".into(),
                column: "latin_name".into(),
                class: ruum_dbengine::DataClass::Normal,
            }],
        },
        None,
    )
    .await
    .unwrap();
    let source_unconfirmed = s.get(&a, id).await.unwrap().unconfirmed_columns;
    assert_eq!(source_unconfirmed, 2);

    let b = s
        .create_branch(&a, id, schema_only("preview"))
        .await
        .unwrap()
        .value
        .node
        .id;
    let db = settled(&w.s, &a, b).await;
    assert_eq!(db.status.state, ProviderState::Ready);
    assert_eq!(
        db.manifest["data_classes"]["main.plants.latin_name"], "normal",
        "the branch's manifest has the source's confirmed classes"
    );
    assert_eq!(db.unconfirmed_columns, source_unconfirmed);
    let rows = s.deps().columns.list(w.team.id, b).await.unwrap();
    assert_eq!(rows.len(), 3, "{rows:#?}");
    let latin = rows
        .iter()
        .find(|r| r.column.column == "latin_name")
        .unwrap();
    let c = latin.confirmed.as_ref().expect("still confirmed");
    assert_eq!(c.class, ruum_dbengine::DataClass::Normal);
    assert_eq!(
        c.version, db.manifest_version_id,
        "as of the branch's version"
    );
    let email = rows.iter().find(|r| r.column.column == "email").unwrap();
    assert!(email.confirmed.is_none());
    assert!(email.suggestion.is_some(), "the suggestion is kept");
    // A catalog sync of the branch changes nothing (decision 0004-28).
    let outcome = s.sync_columns(w.team.id, b).await.unwrap();
    assert!(!outcome.rows_changed, "{outcome:?}");
    assert!(!outcome.classes_changed());
    let page = s
        .list_columns(&a, b, false, PageRequest::default())
        .await
        .unwrap();
    let latin = page
        .items
        .iter()
        .find(|c| c.column == "latin_name")
        .unwrap();
    assert_eq!(
        latin.confirmed_class,
        Some(ruum_dbengine::DataClass::Normal)
    );
    assert_eq!(
        s.get(&a, b).await.unwrap().manifest["data_classes"]["main.plants.latin_name"],
        "normal"
    );
}

#[tokio::test]
async fn the_branches_are_listed_under_their_database() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    assert!(
        s.list_branches(&a, id, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let mut made = Vec::new();
    for name in ["b one", "b two", "b three"] {
        let b = s
            .create_branch(&a, id, schema_only(name))
            .await
            .unwrap()
            .value
            .node
            .id;
        settled(&w.s, &a, b).await;
        made.push(b);
    }
    let first = s
        .list_branches(
            &a,
            id,
            PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let second = s
        .list_branches(
            &a,
            id,
            PageRequest {
                cursor: first.next_cursor.clone(),
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    let mut listed: Vec<NodeId> = first
        .items
        .iter()
        .chain(second.items.iter())
        .map(|d| d.node.id)
        .collect();
    listed.sort();
    made.sort();
    assert_eq!(listed, made);
    assert!(
        first
            .items
            .iter()
            .all(|d| d.branch_of == Some(id) && d.my_permissions.is_some())
    );
    // A branch has no branches; a guest without access sees nothing.
    assert!(
        s.list_branches(&a, made[0], PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let stranger =
        w.s.identity
            .upsert_from_login(&crate::identity::VerifiedLogin {
                issuer: "https://test.ruum.localhost".into(),
                subject: format!("eve-{}", uuid::Uuid::now_v7().simple()),
                email: None,
                email_verified: false,
                name: None,
                id_token: None,
            })
            .await
            .unwrap();
    assert_eq!(
        code(
            s.list_branches(&ctx(w.team.id, stranger.id), id, PageRequest::default())
                .await
        )
        .0,
        404
    );
}

fn branch_of(name: &str, data: DataCopy) -> CreateBranch {
    CreateBranch {
        name: name.into(),
        data,
        on_conflict: OnConflict::Fail,
    }
}

/// The `database.branch_created` entries of the tenant's journal (memory services).
fn branch_entries(w: &World) -> Vec<crate::journal::JournalEntry> {
    w.handles
        .journal
        .entries(w.team.id)
        .into_iter()
        .filter(|e| e.event == crate::journal::EventType::DatabaseBranchCreated)
        .collect()
}

/// Card D-3b: a masked branch (the default) holds the pseudonyms of the source's personal
/// values under the source's key and keeps its normal values; it has a key of its own; the
/// journal has `database.branch_created` on the source. The source keeps its values.
#[tokio::test]
async fn a_masked_branch_holds_pseudonyms_and_its_own_key() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    // latin_name is normal; id and email have no class, so they count as personal.
    s.list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    s.confirm_columns(
        &a,
        "https://ruum.localhost",
        id,
        ConfirmRequest {
            columns: vec![ConfirmItem {
                schema: "main".into(),
                table: "plants".into(),
                column: "latin_name".into(),
                class: ruum_dbengine::DataClass::Normal,
            }],
        },
        None,
    )
    .await
    .unwrap();
    // The default of the request is masked.
    let req: CreateBranch = serde_json::from_value(json!({ "name": "masked preview" })).unwrap();
    assert_eq!(req.data, DataCopy::Masked);
    let b = s.create_branch(&a, id, req).await.unwrap().value.node.id;
    let db = settled(&w.s, &a, b).await;
    assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
    assert_eq!(db.status.message, None, "nothing was left out");
    assert_eq!(db.branch_data, Some(DataCopy::Masked));
    let row = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    assert_eq!(
        row.key_node_id,
        Some(b),
        "decision 0004-25: a key of its own"
    );
    let rows = run_sql(
        &w.s,
        w.team.id,
        b,
        &["select latin_name, email from plants order by latin_name"],
    )
    .await;
    let source_key = w.s.tenant_keys.database_key(w.team.id, None).await.unwrap();
    let expected = crate::privacy::HmacPseudonymizer::new(source_key)
        .pseudonym_of_canonical("a@example.test")
        .id()
        .to_string();
    assert_eq!(
        rows,
        vec![
            vec![Cell::Text("Bellis perennis".into()), Cell::Null],
            vec![Cell::Text("Rosa canina".into()), Cell::Text(expected)],
        ],
        "normal values kept, personal values as pseudonyms of the source's key, NULL kept"
    );
    let ids = run_sql(
        &w.s,
        w.team.id,
        b,
        &["select count(*) from plants where id in (1, 2)"],
    )
    .await;
    assert_eq!(
        ids,
        vec![vec![Cell::Int(0)]],
        "the personal id is masked too"
    );
    let source = run_sql(
        &w.s,
        w.team.id,
        id,
        &["select email from plants where id = 1"],
    )
    .await;
    assert_eq!(source, vec![vec![Cell::Text("a@example.test".into())]]);
    // The confirmed class is kept and a sync of the branch changes nothing.
    let outcome = s.sync_columns(w.team.id, b).await.unwrap();
    assert!(!outcome.rows_changed, "{outcome:?}");
    assert_eq!(
        s.get(&a, b).await.unwrap().unconfirmed_columns,
        s.get(&a, id).await.unwrap().unconfirmed_columns
    );
    // The journal entry, on the source, by Alice.
    let entries = branch_entries(&w);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let e = &entries[0];
    assert_eq!(e.node_id, Some(id));
    assert_eq!(e.actor, Actor::user(w.alice));
    assert_eq!(e.data["branch_id"], json!(b));
    assert_eq!(e.data["data"], "masked");
    assert_eq!(e.data["constraints_left_out"], 0);
    assert!(e.data["branch_at"].is_string());
}

/// Card D-3b: a full branch holds the real values and keeps the source's key; it is no draft
/// branch (an agent needs `write_live`). Only a person with `manage` may ask for it.
#[tokio::test]
async fn a_full_branch_holds_the_real_values_and_the_sources_key() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    let b = s
        .create_branch(&a, id, branch_of("full copy", DataCopy::Full))
        .await
        .unwrap()
        .value
        .node
        .id;
    let db = settled(&w.s, &a, b).await;
    assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
    assert_eq!(db.branch_data, Some(DataCopy::Full));
    let row = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    let source = s.deps().store.get(w.team.id, id).await.unwrap().unwrap();
    assert_eq!(
        row.key_node_id, source.key_node_id,
        "the key follows the data"
    );
    let rows = run_sql(
        &w.s,
        w.team.id,
        b,
        &["select id, email from plants order by id"],
    )
    .await;
    assert_eq!(
        rows,
        vec![
            vec![Cell::Int(1), Cell::Text("a@example.test".into())],
            vec![Cell::Int(2), Cell::Null],
        ]
    );
    let editor = agent_of(&w, w.alice, Role::Edit).await;
    let perms = s.get(&editor, b).await.unwrap().my_permissions.unwrap();
    assert!(
        !perms.write_live,
        "a full branch is no draft branch: {perms:?}"
    );
    // An agent never gets full data: 403 user_required, and nothing is made.
    let agent = agent_of(&w, w.alice, Role::Manage).await;
    let (status, code_name, _) = code(
        s.create_branch(&agent, id, branch_of("agent full", DataCopy::Full))
            .await,
    );
    assert_eq!((status, code_name.as_str()), (403, "user_required"));
    // A person with edit but without manage (Bob, a guest with edit, once guests may create
    // resources, so only the manage check stands in his way): 403, and nothing is made
    // (decision 0004-7; review-d3b required change 2).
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
    let bob = ctx(w.team.id, w.bob);
    let (status, code_name, _) = code(
        s.create_branch(&bob, id, branch_of("editor full", DataCopy::Full))
            .await,
    );
    assert_eq!((status, code_name.as_str()), (403, "permission_denied"));
    let names: Vec<String> = s
        .list_branches(&a, id, PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|d| d.node.name)
        .collect();
    assert_eq!(names, vec!["full copy".to_string()]);
    let entries = branch_entries(&w);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["data"], "full");
}

/// An agent with `edit` makes a masked branch and writes there without a grant (a draft
/// branch); the journal entry names the agent and its user.
#[tokio::test]
async fn an_agent_makes_a_masked_branch_and_writes_there() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    let editor = agent_of(&w, w.alice, Role::Edit).await;
    let b = s
        .create_branch(&editor, id, branch_of("agent preview", DataCopy::Masked))
        .await
        .unwrap()
        .value
        .node
        .id;
    assert_eq!(
        settled(&w.s, &a, b).await.status.state,
        ProviderState::Ready
    );
    let perms = s.get(&editor, b).await.unwrap().my_permissions.unwrap();
    assert!(perms.write_live && perms.query_write, "{perms:?}");
    let entries = branch_entries(&w);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor, editor.actor);
    assert_eq!(entries[0].actor.on_behalf_of, Some(w.alice));
}

#[test]
fn the_left_out_names_go_into_the_status_message() {
    assert_eq!(left_out_message(&[]), None);
    let m = left_out_message(&["orders.orders_note_fk".to_string()]).unwrap();
    assert!(
        m.contains("1 key") && m.contains("orders.orders_note_fk"),
        "{m}"
    );
    let many: Vec<String> = (0..25).map(|i| format!("t.k{i}")).collect();
    let m = left_out_message(&many).unwrap();
    assert!(
        m.contains("25 key") && m.contains("t.k19") && !m.contains("t.k20"),
        "{m}"
    );
    assert!(m.contains("and 5 more"), "{m}");
}

#[tokio::test]
async fn the_rules_of_who_and_what_may_be_branched() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    // An agent with view only: 403. An agent with edit makes a schema_only branch, and writes
    // there without a grant (a draft branch).
    let viewer = agent_of(&w, w.alice, Role::View).await;
    assert_eq!(
        code(s.create_branch(&viewer, id, schema_only("v")).await).0,
        403
    );
    let editor = agent_of(&w, w.alice, Role::Edit).await;
    let b = s
        .create_branch(&editor, id, schema_only("agent preview"))
        .await
        .unwrap()
        .value
        .node
        .id;
    settled(&w.s, &a, b).await;
    let perms = s.get(&editor, b).await.unwrap().my_permissions.unwrap();
    assert!(perms.write_live && perms.query_write, "{perms:?}");
    let live = s.get(&editor, id).await.unwrap().my_permissions.unwrap();
    assert!(!live.write_live, "the source still needs a grant");
    // A branch of a branch: 409.
    let (status, code_name, _) = code(s.create_branch(&a, b, schema_only("bb")).await);
    assert_eq!((status, code_name.as_str()), (409, "conflict"));
    // Bob is a guest with edit: refused while guests_create_resources is false.
    let bob = ctx(w.team.id, w.bob);
    let (status, _, hint) = code(s.create_branch(&bob, id, schema_only("guest")).await);
    assert_eq!((status, hint.as_str()), (403, "guests_create_resources"));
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
    let g = s
        .create_branch(&bob, id, schema_only("guest"))
        .await
        .unwrap()
        .value
        .node
        .id;
    assert_eq!(
        settled(&w.s, &a, g).await.status.state,
        ProviderState::Ready
    );
    // A source in the trash: 409.
    w.s.nodes.trash(&a, id, None).await.unwrap();
    let (status, code_name, _) = code(s.create_branch(&a, id, schema_only("late")).await);
    assert_eq!((status, code_name.as_str()), (409, "conflict"));
}

#[tokio::test]
async fn a_source_over_the_branch_limit_is_database_too_large() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let deps = DatabaseDeps {
        settings: DatabaseSettings {
            max_branch_source_bytes: 1,
            ..DatabaseSettings::default()
        },
        ..w.s.databases.deps().clone()
    };
    let small = DatabaseService::new(deps);
    let (status, code_name, _) = code(small.create_branch(&a, id, schema_only("big")).await);
    assert_eq!((status, code_name.as_str()), (422, "database_too_large"));
    assert!(
        small
            .list_branches(&a, id, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

/// A lost create of a branch, sent again by the reconciler without its source, is refused, so
/// the branch ends `failed` and never becomes an empty database.
#[tokio::test]
async fn the_provider_refuses_a_lost_branch_create() {
    let w = world().await;
    let id = garden(&w).await;
    let provider = w.s.databases.deps().provider.clone();
    let mut with_template = json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" });
    with_template["template"] = json!({ "node_id": id });
    let r = provider
        .create_typed_node(
            crate::providers::DeliveryId::new(),
            CreateTypedNodeRequest {
                tenant_id: w.team.id,
                node_id: NodeId::new(),
                parent_id: None,
                type_name: NODE_TYPE.into(),
                version_id: VersionId::new(),
                manifest: with_template,
                source: Source::Empty,
                by: Actor::user(w.alice).into(),
            },
        )
        .await;
    assert_eq!(code(r).0, 422);
}

#[test]
fn the_branch_manifest_names_its_source() {
    let source = NodeId::new();
    let version = VersionId::new();
    let m = branch_manifest(
        &json!({ "engine": "postgres", "version": "17", "plan": "shared-small",
                 "data_classes": { "public.t.a": "normal" } }),
        source,
        version,
    );
    assert_eq!(m["template"]["node_id"], json!(source));
    assert_eq!(m["template"]["version_id"], json!(version));
    assert_eq!(m["data_classes"]["public.t.a"], "normal");
}

/// Review D-3a 1: the memory store writes the `databases` row of a branch and its column rows
/// under one lock. A second insert is `409`; a node that has column rows already is `409`, and
/// no `databases` row is written.
#[tokio::test]
async fn the_row_and_the_columns_of_a_branch_are_written_together() {
    let w = world().await;
    let id = garden(&w).await;
    let t = w.team.id;
    let store = w.handles.databases.clone();
    let columns = w.s.databases.deps().columns.clone();
    let source = store.get(t, id).await.unwrap().unwrap();
    let branch_row = |node: NodeId| DatabaseRow {
        node_id: node,
        branch_of: Some(id),
        branch_data: Some(DataCopy::SchemaOnly),
        key_node_id: Some(node),
        ..source.clone()
    };
    // The source has column rows once a sync ran.
    w.s.databases.sync_columns(t, id).await.unwrap();
    let rows = columns.list(t, id).await.unwrap();
    assert!(!rows.is_empty());
    let created = crate::databases::BranchCreated {
        by: Actor::user(w.alice),
        constraints_left_out: 0,
        masked_as: None,
    };
    let b = NodeId::new();
    DatabaseStore::insert_branch(&*store, &branch_row(b), &[], &rows, &created)
        .await
        .unwrap();
    assert!(store.get(t, b).await.unwrap().is_some());
    assert_eq!(columns.list(t, b).await.unwrap().len(), rows.len());
    assert_eq!(
        code(DatabaseStore::insert_branch(&*store, &branch_row(b), &[], &[], &created).await).0,
        409
    );
    assert_eq!(columns.list(t, b).await.unwrap().len(), rows.len());
    // Column rows first (a sync that ran before): 409, and no row.
    let c = NodeId::new();
    columns
        .sync(
            t,
            c,
            &[LiveColumn {
                column: rows[0].column.clone(),
                data_type: rows[0].data_type.clone(),
                identity: None,
                parents: vec![],
                view: false,
            }],
            crate::now(),
        )
        .await
        .unwrap();
    assert_eq!(
        code(DatabaseStore::insert_branch(&*store, &branch_row(c), &[], &rows, &created).await).0,
        409
    );
    assert!(store.get(t, c).await.unwrap().is_none());
    assert_eq!(columns.list(t, c).await.unwrap().len(), 1);
}

/// Card MAIL-1, DATABASES-4: a class that becomes stricter on the live database after the branch
/// was made reaches the branch at once. A weaker class does not.
#[tokio::test]
async fn a_stricter_class_of_the_source_reaches_its_masked_branch() {
    use ruum_dbengine::DataClass;
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    let confirm = async |class: DataClass| {
        s.confirm_columns(
            &a,
            "https://ruum.localhost",
            id,
            ConfirmRequest {
                columns: vec![ConfirmItem {
                    schema: "main".into(),
                    table: "plants".into(),
                    column: "latin_name".into(),
                    class,
                }],
            },
            None,
        )
        .await
        .unwrap()
    };
    confirm(DataClass::Normal).await;
    let req: CreateBranch = serde_json::from_value(json!({ "name": "preview" })).unwrap();
    let b = s.create_branch(&a, id, req).await.unwrap().value.node.id;
    settled(&w.s, &a, b).await;
    let branch = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    let class = async || {
        let manifest = s.get(&a, b).await.unwrap().manifest;
        manifest["data_classes"]["main.plants.latin_name"]
            .as_str()
            .map(str::to_owned)
    };
    assert_eq!(
        s.outdated_columns(w.team.id, &branch).await.unwrap(),
        Some(vec![])
    );
    assert_eq!(class().await.as_deref(), Some("normal"));
    confirm(DataClass::Personal).await;
    let outdated = s
        .outdated_columns(w.team.id, &branch)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outdated.len(), 1);
    assert_eq!(outdated[0].1, DataClass::Personal);
    assert_eq!(class().await.as_deref(), Some("personal"));
    // The branch still holds the older values, but a second round has nothing to raise.
    assert_eq!(s.raise_branches(w.team.id, id).await.unwrap(), 0);
    // A branch of an earlier release has no record of its masking: the manifest that it was made
    // from says it.
    w.handles.databases.forget_masked_as(w.team.id, b);
    let outdated = s.outdated_columns(w.team.id, &branch).await.unwrap();
    assert_eq!(outdated.unwrap().len(), 1);
    // A class that is relaxed again does not relax the branch.
    confirm(DataClass::Normal).await;
    assert_eq!(class().await.as_deref(), Some("personal"));
}

/// Card MAIL-1, DATABASES-4: a column that the branch renamed is left out. The catalog sync would
/// remove its manifest key again, so each round would write two manifest versions for ever.
#[tokio::test]
async fn a_column_that_the_branch_renamed_is_not_raised_again_and_again() {
    use ruum_dbengine::DataClass;
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    let confirm = async |class: DataClass| {
        s.confirm_columns(
            &a,
            "https://ruum.localhost",
            id,
            ConfirmRequest {
                columns: vec![ConfirmItem {
                    schema: "main".into(),
                    table: "plants".into(),
                    column: "latin_name".into(),
                    class,
                }],
            },
            None,
        )
        .await
        .unwrap()
    };
    confirm(DataClass::Normal).await;
    let req: CreateBranch = serde_json::from_value(json!({ "name": "preview" })).unwrap();
    let b = s.create_branch(&a, id, req).await.unwrap().value.node.id;
    settled(&w.s, &a, b).await;
    s.apply_migration(
        &a,
        b,
        crate::databases::migrations::ApplyMigration {
            name: "0001_rename".into(),
            up: "alter table plants rename column latin_name to botanical_name".into(),
            approval_id: None,
            data_classes: None,
            dry_run: None,
        },
        "",
    )
    .await
    .unwrap();
    confirm(DataClass::Secret).await;
    let branch = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    // The data is still outdated (no preview may use it), but there is no class to raise.
    let outdated = s.outdated_columns(w.team.id, &branch).await.unwrap();
    assert_eq!(outdated.unwrap().len(), 1);
    assert_eq!(s.raise_branches(w.team.id, id).await.unwrap(), 0);
    let manifest = s.get(&a, b).await.unwrap().manifest;
    assert!(manifest["data_classes"]["main.plants.latin_name"].is_null());
}

/// Review D-3a 1: catalog syncs of the branch while it is made never unconfirm its copied
/// classes or strip them from its manifest, and the branch ends `ready`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn syncs_while_a_branch_is_made_change_nothing() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = w.s.databases.clone();
    s.list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    s.confirm_columns(
        &a,
        "https://ruum.localhost",
        id,
        ConfirmRequest {
            columns: vec![ConfirmItem {
                schema: "main".into(),
                table: "plants".into(),
                column: "latin_name".into(),
                class: ruum_dbengine::DataClass::Normal,
            }],
        },
        None,
    )
    .await
    .unwrap();
    for round in 0..5 {
        let b = s
            .create_branch(&a, id, schema_only(&format!("race {round}")))
            .await
            .unwrap()
            .value
            .node
            .id;
        // Sync the branch in a loop until it is not provisioning any more.
        let syncer = {
            let s = s.clone();
            let t = w.team.id;
            tokio::spawn(async move {
                for _ in 0..2000 {
                    let _ = s.sync_columns(t, b).await;
                    if s.deps().provider.holds_key(t, b) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
        };
        let db = settled(&w.s, &a, b).await;
        syncer.await.unwrap();
        assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
        let db = s.get(&a, b).await.unwrap();
        assert_eq!(
            db.manifest["data_classes"]["main.plants.latin_name"], "normal",
            "the copied class stays in the manifest"
        );
        let rows = s.deps().columns.list(w.team.id, b).await.unwrap();
        let latin = rows
            .iter()
            .find(|r| r.column.column == "latin_name")
            .unwrap();
        assert!(latin.confirmed.is_some(), "still confirmed: {latin:?}");
        let versions = s
            .deps()
            .store
            .list_versions(
                w.team.id,
                b,
                crate::versions::VersionFilter::default(),
                PageRequest::default(),
            )
            .await
            .unwrap();
        assert_eq!(versions.items.len(), 1, "no manifest version by a sync");
    }
}

/// Review D-3a 4: a branch counts as a branch while it is provisioning, and also when its
/// create was lost (no `databases` row ever), never as one more engine database.
#[tokio::test]
async fn a_branch_without_its_row_counts_as_a_branch() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let d = w.s.databases.deps();
    let before = d.store.usage(w.team.id).await.unwrap();
    assert_eq!((before.branches, before.sqlite.count), (0, 1));
    // A branch node whose copy never started (the create was lost): no row.
    let typed = d.typed.get(w.team.id, id).await.unwrap().unwrap();
    let source_manifest = d
        .store
        .manifest(w.team.id, typed.desired_version)
        .await
        .unwrap()
        .unwrap();
    let manifest = branch_manifest(&source_manifest, id, typed.desired_version);
    let lost = d
        .nodes
        .create_typed_child(
            &a,
            NewTyped {
                parent_id: id,
                name: "lost".into(),
                node_type: NODE_TYPE.into(),
                provider: PROVIDER_ID.into(),
                manifest: manifest.clone(),
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;
    d.store
        .created(&lost, lost.head_version.unwrap(), &manifest);
    assert!(d.store.get(w.team.id, lost.id).await.unwrap().is_none());
    let u = d.store.usage(w.team.id).await.unwrap();
    assert_eq!((u.branches, u.sqlite.count), (1, 1), "{u:?}");
    // A branch that was made: two branches, still one SQLite database.
    let b =
        w.s.databases
            .create_branch(&a, id, schema_only("made"))
            .await
            .unwrap()
            .value
            .node
            .id;
    settled(&w.s, &a, b).await;
    let u = d.store.usage(w.team.id).await.unwrap();
    assert_eq!((u.branches, u.sqlite.count), (2, 1), "{u:?}");
}

// ------------------------------------------------------------------- the Postgres engine

/// The Postgres engine of the data cluster, or `None` (the test is skipped; never in CI or
/// with `RUUM_DBENGINE_REQUIRE_POSTGRES`).
pub(in crate::databases) async fn pg_engine()
-> Option<std::sync::Arc<dyn ruum_dbengine::DatabaseEngine>> {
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

/// Polls `getDatabase` until the state is not `provisioning` (the data cluster can be slow
/// while other suites run: at most 60 s).
async fn settled_slow(s: &Services, c: &Context, id: NodeId) -> Database {
    for _ in 0..600 {
        let db = s.databases.get(c, id).await.unwrap();
        if db.status.state != ProviderState::Provisioning {
            return db;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("database {id} is still provisioning after 60 s");
}

/// The `email` of the row `id` of `people`, read through the masked lens (as an agent without
/// `read_personal` reads it) with the database's own key. The lens is built again from the
/// database's manifest first (the interim sync), so a table made by `run_sql` is in it.
async fn masked_email(s: &Services, tenant: TenantId, node: NodeId, id: i64) -> String {
    let row = s
        .databases
        .deps()
        .store
        .get(tenant, node)
        .await
        .unwrap()
        .unwrap();
    let engine = s.database_engines.get(row.engine).unwrap().clone();
    let key = s
        .tenant_keys
        .engine_key(tenant, row.key_node_id)
        .await
        .unwrap();
    let typed = s
        .databases
        .deps()
        .typed
        .get(tenant, node)
        .await
        .unwrap()
        .unwrap();
    let manifest = s
        .databases
        .deps()
        .store
        .manifest(tenant, typed.desired_version)
        .await
        .unwrap()
        .unwrap();
    let sync = crate::databases::query::interim_catalog_sync(row.engine, &manifest);
    engine
        .sync_lens(&row.database_ref(), &key, &sync)
        .await
        .unwrap();
    let out = engine
        .execute(
            &RoleRef::new(row.database_ref(), RoleKind::MaskedRead).unwrap(),
            &key,
            &StatementRequest {
                sql: format!("SELECT email FROM people WHERE id = {id}"),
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
        Cell::Text(t) => t.clone(),
        other => panic!("not a pseudonym: {other:?}"),
    }
}

#[tokio::test]
async fn a_schema_only_branch_on_postgres() {
    use crate::databases::{DatabaseParts, Engines, install};
    let Some(engine) = pg_engine().await else {
        return;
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
        masking: std::sync::Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: w.s.databases.deps().grants.clone(),
        queries: w.s.databases.deps().queries.log.clone(),
    };
    install(&mut w.s, parts).unwrap();
    let a = ctx(w.team.id, w.alice);
    let s = w.s.databases.clone();
    let id = s
        .create(
            &a,
            CreateDatabase {
                parent_id: w.folder,
                name: format!("People {}", uuid::Uuid::now_v7().simple()),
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
    assert_eq!(
        settled_slow(&w.s, &a, id).await.status.state,
        ProviderState::Ready
    );
    run_sql(
        &w.s,
        w.team.id,
        id,
        &[
            "create table people (id integer primary key, email text not null unique, born date)",
            "insert into people values (1, 'a@example.test', '1990-01-02'), (2, 'b@example.test', null)",
        ],
    )
    .await;
    s.list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    s.confirm_columns(
        &a,
        "https://ruum.localhost",
        id,
        ConfirmRequest {
            columns: vec![ConfirmItem {
                schema: "public".into(),
                table: "people".into(),
                column: "id".into(),
                class: ruum_dbengine::DataClass::Normal,
            }],
        },
        None,
    )
    .await
    .unwrap();
    let b = s
        .create_branch(&a, id, schema_only("people preview"))
        .await
        .unwrap()
        .value
        .node
        .id;
    let db = settled_slow(&w.s, &a, b).await;
    assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
    assert_eq!(db.branch_data, Some(DataCopy::SchemaOnly));
    // No rows; the constraints are there (the unique email still holds in the branch).
    let n = run_sql(&w.s, w.team.id, b, &["select count(*) from people"]).await;
    assert_eq!(n, vec![vec![Cell::Int(0)]]);
    let n = run_sql(&w.s, w.team.id, id, &["select count(*) from people"]).await;
    assert_eq!(n, vec![vec![Cell::Int(2)]]);
    // The copied rows take their identity from the branch's own catalog.
    let row = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    let catalog = engine.catalog(&row.database_ref()).await.unwrap();
    let live = live_columns(&catalog, "public");
    let rows = s.deps().columns.list(w.team.id, b).await.unwrap();
    assert_eq!(rows.len(), live.len());
    for l in &live {
        let r = rows.iter().find(|r| r.column == l.column).unwrap();
        assert_eq!(r.identity, l.identity, "{:?}", l.column);
        assert_eq!(r.data_type, l.data_type);
    }
    let idrow = rows.iter().find(|r| r.column.column == "id").unwrap();
    assert_eq!(
        idrow.confirmed.as_ref().map(|c| c.class),
        Some(ruum_dbengine::DataClass::Normal)
    );
    let outcome = s.sync_columns(w.team.id, b).await.unwrap();
    assert!(!outcome.rows_changed, "{outcome:?}");
    assert_eq!(
        s.get(&a, b).await.unwrap().unconfirmed_columns,
        s.get(&a, id).await.unwrap().unconfirmed_columns
    );
    // Decision 0004-25 (review D-3a 3): the same personal value gives another pseudonym in
    // the branch than in the source (its own key), and the same one on every read there.
    run_sql(
        &w.s,
        w.team.id,
        b,
        &["insert into people (id, email) values (1, 'a@example.test')"],
    )
    .await;
    let in_source = masked_email(&w.s, w.team.id, id, 1).await;
    let in_branch = masked_email(&w.s, w.team.id, b, 1).await;
    assert!(
        crate::privacy::Pseudonym::parse(&in_source).is_some(),
        "a masked read gives a pseudonym: {in_source}"
    );
    assert!(crate::privacy::Pseudonym::parse(&in_branch).is_some());
    assert_ne!(in_source, in_branch, "the branch has a key of its own");
    assert_eq!(
        in_branch,
        masked_email(&w.s, w.team.id, b, 1).await,
        "stable across reads"
    );
    let branch_key =
        w.s.tenant_keys
            .database_key(w.team.id, Some(b))
            .await
            .unwrap();
    let expected = crate::privacy::HmacPseudonymizer::new(branch_key)
        .pseudonym_of_canonical("a@example.test")
        .id()
        .to_string();
    assert_eq!(in_branch, expected, "the pseudonym of the branch's key");
    // Purge both: the engine databases go.
    let p = s.deps().provider.clone();
    for node in [b, id] {
        p.deliver_hook(
            crate::providers::DeliveryId::new(),
            crate::providers::HookDelivery {
                hook: crate::providers::HookKind::Purged,
                tenant_id: w.team.id,
                node_id: Some(node),
                seq: None,
                target_node_id: None,
                data: None,
                by: Actor::user(w.alice).into(),
                at: crate::now(),
            },
        )
        .await
        .unwrap();
    }
}

/// Card D-3b on the data cluster: a masked branch holds in its base tables the pseudonyms that
/// a masked read of the source shows (the source's key), non-text personal columns as `text`,
/// keys built again (nothing left out); the copied column rows take their identity and type
/// from the branch's catalog after the masking, so a sync changes nothing; the branch's own
/// lens gives other pseudonyms than the source's.
#[tokio::test]
async fn a_masked_branch_on_postgres() {
    use crate::databases::{DatabaseParts, Engines, install};
    let Some(engine) = pg_engine().await else {
        return;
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
        masking: std::sync::Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: w.s.databases.deps().grants.clone(),
        queries: w.s.databases.deps().queries.log.clone(),
    };
    install(&mut w.s, parts).unwrap();
    let a = ctx(w.team.id, w.alice);
    let s = w.s.databases.clone();
    let id = s
        .create(
            &a,
            CreateDatabase {
                parent_id: w.folder,
                name: format!("People {}", uuid::Uuid::now_v7().simple()),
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
    assert_eq!(
        settled_slow(&w.s, &a, id).await.status.state,
        ProviderState::Ready
    );
    run_sql(
        &w.s,
        w.team.id,
        id,
        &[
            "create table people (id integer primary key, email text not null unique, born date)",
            "insert into people values (1, 'a@example.test', '1990-01-02'), (2, 'b@example.test', null)",
        ],
    )
    .await;
    s.list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    s.confirm_columns(
        &a,
        "https://ruum.localhost",
        id,
        ConfirmRequest {
            columns: vec![ConfirmItem {
                schema: "public".into(),
                table: "people".into(),
                column: "id".into(),
                class: ruum_dbengine::DataClass::Normal,
            }],
        },
        None,
    )
    .await
    .unwrap();
    let in_source = masked_email(&w.s, w.team.id, id, 1).await;
    let b = s
        .create_branch(&a, id, branch_of("people masked", DataCopy::Masked))
        .await
        .unwrap()
        .value
        .node
        .id;
    let db = settled_slow(&w.s, &a, b).await;
    assert_eq!(db.status.state, ProviderState::Ready, "{:?}", db.status);
    assert_eq!(db.status.message, None, "no key was left out");
    assert_eq!(db.branch_data, Some(DataCopy::Masked));
    // The base table holds the source's masked view of the value; the normal id is kept; the
    // date is a pseudonym as text; NULL stays NULL.
    let rows = run_sql(
        &w.s,
        w.team.id,
        b,
        &["select id, email, born from people order by id"],
    )
    .await;
    assert_eq!(rows[0][0], Cell::Int(1));
    assert_eq!(rows[0][1], Cell::Text(in_source.clone()));
    assert!(
        matches!(&rows[0][2], Cell::Text(t) if crate::privacy::Pseudonym::parse(t).is_some()),
        "{rows:?}"
    );
    assert_eq!(rows[1][2], Cell::Null);
    let n = run_sql(
        &w.s,
        w.team.id,
        b,
        &["select count(*) from people where email like '%@example.test'"],
    )
    .await;
    assert_eq!(n, vec![vec![Cell::Int(0)]], "no email in clear");
    // The unique key on the masked column is there again.
    let u = run_sql(
        &w.s,
        w.team.id,
        b,
        &["select count(*) from pg_catalog.pg_constraint \
           where conrelid = 'public.people'::regclass and contype in ('p', 'u')"],
    )
    .await;
    assert_eq!(u, vec![vec![Cell::Int(2)]]);
    // Identity and type from the branch's catalog (born is text now); a sync changes nothing.
    let row = s.deps().store.get(w.team.id, b).await.unwrap().unwrap();
    assert_eq!(row.key_node_id, Some(b));
    let catalog = engine.catalog(&row.database_ref()).await.unwrap();
    let live = live_columns(&catalog, "public");
    let stored = s.deps().columns.list(w.team.id, b).await.unwrap();
    assert_eq!(stored.len(), live.len());
    for l in &live {
        let r = stored.iter().find(|r| r.column == l.column).unwrap();
        assert_eq!(r.identity, l.identity, "{:?}", l.column);
        assert_eq!(r.data_type, l.data_type);
    }
    let born = live.iter().find(|l| l.column.column == "born").unwrap();
    assert_eq!(born.data_type, "text");
    let outcome = s.sync_columns(w.team.id, b).await.unwrap();
    assert!(!outcome.rows_changed, "{outcome:?}");
    assert_eq!(
        s.get(&a, b).await.unwrap().unconfirmed_columns,
        s.get(&a, id).await.unwrap().unconfirmed_columns
    );
    // The branch's own lens: a pseudonym of the stored pseudonym, under the branch's key.
    let in_branch = masked_email(&w.s, w.team.id, b, 1).await;
    assert_ne!(in_branch, in_source);
    let branch_key =
        w.s.tenant_keys
            .database_key(w.team.id, Some(b))
            .await
            .unwrap();
    let expected = crate::privacy::HmacPseudonymizer::new(branch_key)
        .pseudonym_of_canonical(&in_source)
        .id()
        .to_string();
    assert_eq!(in_branch, expected);
    let p = s.deps().provider.clone();
    for node in [b, id] {
        p.deliver_hook(
            crate::providers::DeliveryId::new(),
            crate::providers::HookDelivery {
                hook: crate::providers::HookKind::Purged,
                tenant_id: w.team.id,
                node_id: Some(node),
                seq: None,
                target_node_id: None,
                data: None,
                by: Actor::user(w.alice).into(),
                at: crate::now(),
            },
        )
        .await
        .unwrap();
    }
}

/// Kimi review of D-3b, finding 2: a masked copy reads the classes of the source again after
/// the engine's copy and fails when they now give another plan (a class changed during the
/// copy, so a value could be in clear that is restricted now).
#[tokio::test]
async fn a_class_change_during_a_masked_copy_fails_it() {
    let w = world().await;
    let a = ctx(w.team.id, w.alice);
    let id = garden(&w).await;
    let s = &w.s.databases;
    let provider = s.deps().provider.clone();
    let deps = provider.deps();
    let row = s.deps().store.get(w.team.id, id).await.unwrap().unwrap();
    let engine = w.s.database_engines.get(row.engine).unwrap().clone();
    let catalog = engine.catalog(&row.database_ref()).await.unwrap();
    let plan = crate::databases::provider::current_mask_plan(
        deps,
        w.team.id,
        id,
        row.engine,
        engine.kind(),
        &catalog,
    )
    .await
    .unwrap();
    crate::databases::provider::require_same_mask_plan(
        deps,
        w.team.id,
        id,
        row.engine,
        engine.kind(),
        &catalog,
        &plan.columns,
    )
    .await
    .expect("no change, the same plan");
    s.list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    s.confirm_columns(
        &a,
        "https://ruum.localhost",
        id,
        ConfirmRequest {
            columns: vec![ConfirmItem {
                schema: "main".into(),
                table: "plants".into(),
                column: "email".into(),
                class: ruum_dbengine::DataClass::Secret,
            }],
        },
        None,
    )
    .await
    .unwrap();
    let (status, _, _) = code(
        crate::databases::provider::require_same_mask_plan(
            deps,
            w.team.id,
            id,
            row.engine,
            engine.kind(),
            &catalog,
            &plan.columns,
        )
        .await,
    );
    assert_eq!(
        status, 503,
        "personal became secret: the copy must not be used"
    );
}
