//! Card W-2d: the migrations of a preview on its database branch ([`super::preview_migrations`]),
//! on the in-memory services (the memory engine) and on the data cluster (`RUUM_DBHOST_URL`;
//! skipped without it, except in CI and with `RUUM_DBENGINE_REQUIRE_POSTGRES`). Every refusal is
//! shown next to the same deployer succeeding (decision 0006 G).

use super::preview_migrations::PlannedMigration;
use super::{CreateDeployment, PublishDeployment, Published, SourceRequest};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::store::{BindingKind, BindingQuery, DeploymentState};
use crate::apps::{AppDeployment, CreateApp};
use crate::authz::Role;
use crate::databases::CreateDatabase;
use crate::databases::app_roles::{AppRoleStore, AppRoles, MemoryAppRoleStore};
use crate::databases::migrations::{MigrationRow, MigrationStatus};
use crate::error::Error;
use crate::identity::VerifiedLogin;
use crate::ids::{NodeId, TenantId};
use crate::journal::EventType;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::paging::PageRequest;
use crate::providers::{DataCopy, ProviderState};
use crate::tenants::Tenant;
use crate::usage::{Charged, MemoryUsageSink, Meter};
use crate::{Services, UserId};
use ruum_dbengine::DataClass;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const INDEX: &[u8] = b"<!doctype html><title>x</title>";
const PLANTS: &str = "-- ruum:classes public.plants.id=normal public.plants.name=normal\n\
                      create table plants (id integer primary key, name text)\n";
const BEDS: &str = "create table beds (id integer primary key, note text)\n";
const FAILS: &str =
    "create table beds (id integer primary key);\ninsert into nope (id) values (1)\n";

struct World {
    s: Services,
    usage: Arc<MemoryUsageSink>,
    team: Tenant,
    /// The team's owner (`manage` on the team tree).
    alice: UserId,
    /// `Data` in the team root.
    data: NodeId,
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn login(name: &str) -> VerifiedLogin {
    let run = Uuid::now_v7().simple().to_string();
    VerifiedLogin {
        issuer: "https://test.ruum.localhost".into(),
        subject: format!("{name}-{run}"),
        email: Some(format!("{name}-{run}@example.test")),
        email_verified: true,
        name: Some(name.into()),
        id_token: None,
    }
}

async fn make(s: &Services, c: &Context, parent: NodeId, name: &str, kind: NodeKind) -> NodeId {
    s.nodes
        .create(
            c,
            NewNode {
                parent_id: parent,
                name: name.into(),
                kind,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id
}

/// The apps area with a counting usage sink (and `node22` when asked), database bindings on.
fn install(
    s: &mut Services,
    mut parts: crate::apps::AppParts,
    node22: bool,
) -> Arc<MemoryUsageSink> {
    let usage = Arc::new(MemoryUsageSink::new());
    parts.usage = usage.clone();
    let registry = crate::runtime::MemoryRegistry::new();
    let runtime_usage = Arc::new(crate::runtime::MemoryUsage::new());
    parts.runtime = Arc::new(crate::runtime::MemoryDriver::new(
        registry.clone(),
        runtime_usage.clone(),
    ));
    let store: Arc<dyn AppRoleStore> = parts.app_roles.clone().unwrap_or_else(|| {
        Arc::new(MemoryAppRoleStore::with_databases(
            s.databases.deps().store.clone(),
        ))
    });
    crate::apps::install(s, parts).unwrap();
    if node22 {
        s.apps.set_node22(super::node22::Node22 {
            builder: Arc::new(crate::runtime::MemoryBuilder::new(registry, runtime_usage)),
            settings: super::node22::Node22Settings {
                start_wait: Duration::from_secs(5),
                ..Default::default()
            },
            tokens: None,
        });
    }
    let roles = Arc::new(AppRoles::new(
        store,
        s.databases.deps().store.clone(),
        s.database_engines.clone(),
    ));
    s.apps.set_database_bindings(Arc::new(
        crate::apps::bindings::database::DatabaseBindings::new(roles, s.databases.clone())
            .with_branch_wait(Duration::from_secs(60)),
    ));
    usage
}

/// Memory services and app stores that share their journal.
fn memory() -> (Services, crate::apps::AppParts) {
    let (s, h) = Services::in_memory_with_handles();
    (s, crate::apps::AppParts::memory(Some(h.journal)))
}

async fn world_on((mut s, parts): (Services, crate::apps::AppParts), node22: bool) -> World {
    let usage = install(&mut s, parts, node22);
    let alice = s.identity.upsert_from_login(&login("alice")).await.unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(alice.id), "Garden Club".into())
        .await
        .unwrap();
    let a = ctx(team.id, alice.id);
    let data = make(&s, &a, team.root_node_id, "Data", NodeKind::Folder).await;
    World {
        s,
        usage,
        team,
        alice: alice.id,
        data,
    }
}

async fn world() -> World {
    world_on(memory(), false).await
}

impl World {
    fn a(&self) -> Context {
        ctx(self.team.id, self.alice)
    }

    /// An agent of Alice with `max_role` and its context.
    async fn agent(&self, max_role: Role) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &self.a(),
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
            .unwrap();
        Context {
            tenant: agent.tenant_id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(agent.owner_id),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    /// A ready Postgres database named `name` in `parent`.
    async fn database(&self, parent: NodeId, name: &str) -> NodeId {
        let id = self
            .s
            .databases
            .create(
                &self.a(),
                CreateDatabase {
                    parent_id: parent,
                    name: name.into(),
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
            let db = self.s.databases.get(&self.a(), id).await.unwrap();
            match db.status.state {
                ProviderState::Ready => return id,
                ProviderState::Provisioning => tokio::time::sleep(Duration::from_millis(100)).await,
                other => panic!("database {id}: {other:?} {:?}", db.status),
            }
        }
        panic!("database {id} is still provisioning");
    }

    async fn app(&self, parent: NodeId, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.a(),
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: parent,
                    name: name.into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    /// A source folder with `files` (paths with `/` make subfolders).
    async fn source(&self, files: &[(&str, &[u8])]) -> NodeId {
        let a = self.a();
        let root = make(
            &self.s,
            &a,
            self.data,
            &format!("src {}", Uuid::now_v7().simple()),
            NodeKind::Folder,
        )
        .await;
        let mut folders: std::collections::BTreeMap<String, NodeId> = Default::default();
        for (path, data) in files {
            let mut parent = root;
            let mut walked = String::new();
            let (dirs, name) = path.rsplit_once('/').unwrap_or(("", path));
            for seg in dirs.split('/').filter(|s| !s.is_empty()) {
                walked.push_str(seg);
                walked.push('/');
                parent = match folders.get(&walked) {
                    Some(f) => *f,
                    None => {
                        let f = make(&self.s, &a, parent, seg, NodeKind::Folder).await;
                        folders.insert(walked.clone(), f);
                        f
                    }
                };
            }
            let n = make(&self.s, &a, parent, name, NodeKind::File).await;
            self.s
                .transfers
                .put_content(&a, n, bytes::Bytes::copy_from_slice(data), None, None)
                .await
                .unwrap();
        }
        root
    }

    async fn deploy_files(
        &self,
        c: &Context,
        app: NodeId,
        files: &[(&str, &[u8])],
        draft: Option<&str>,
    ) -> crate::error::Result<AppDeployment> {
        let src = self.source(files).await;
        self.s
            .apps
            .create_deployment(
                c,
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: src,
                        version_id: None,
                    },
                    label: None,
                    draft: draft.map(str::to_string),
                },
            )
            .await
    }

    /// A static app with `yaml` and the migration files `(name, sql)` in `migrations/`.
    async fn deploy(
        &self,
        c: &Context,
        app: NodeId,
        yaml: &str,
        migrations: &[(&str, &str)],
        draft: Option<&str>,
    ) -> crate::error::Result<AppDeployment> {
        let paths: Vec<String> = migrations
            .iter()
            .map(|(n, _)| format!("migrations/{n}"))
            .collect();
        let mut files: Vec<(&str, &[u8])> =
            vec![("app.yaml", yaml.as_bytes()), ("index.html", INDEX)];
        for (p, (_, sql)) in paths.iter().zip(migrations) {
            files.push((p.as_str(), sql.as_bytes()));
        }
        self.deploy_files(c, app, &files, draft).await
    }

    async fn settled(&self, c: &Context, app: NodeId, dep: Uuid) -> AppDeployment {
        for _ in 0..200 {
            let d = self
                .s
                .apps
                .get_deployment(c, app, dep, Duration::from_secs(5))
                .await
                .unwrap();
            if !d.state.is_moving() {
                return d;
            }
        }
        panic!("deployment {dep} keeps moving");
    }

    async fn run(
        &self,
        c: &Context,
        app: NodeId,
        yaml: &str,
        migrations: &[(&str, &str)],
        draft: Option<&str>,
    ) -> AppDeployment {
        let d = self.deploy(c, app, yaml, migrations, draft).await.unwrap();
        self.settled(c, app, d.id).await
    }

    /// The branch that the preview `dep` binds as `binding`.
    async fn branch_of(&self, dep: Uuid, binding: &str) -> NodeId {
        self.s
            .apps
            .store()
            .list_bindings(
                self.team.id,
                &BindingQuery {
                    principal: Some(dep),
                    limit: 500,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .into_iter()
            .find(|b| b.name == binding && b.kind == BindingKind::DatabaseBranch)
            .unwrap()
            .target_node_id
    }

    async fn tables(&self, node: NodeId) -> Vec<String> {
        let row = self
            .s
            .databases
            .deps()
            .store
            .get(self.team.id, node)
            .await
            .unwrap()
            .unwrap();
        let engine = self.s.database_engines.get(row.engine).unwrap().clone();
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

    /// The migration rows of a database, oldest first.
    async fn migrations(&self, node: NodeId) -> Vec<MigrationRow> {
        let mut rows = self
            .s
            .databases
            .deps()
            .store
            .list_migrations(
                self.team.id,
                node,
                &PageRequest {
                    cursor: None,
                    limit: Some(200),
                },
            )
            .await
            .unwrap()
            .items;
        rows.reverse();
        rows
    }

    async fn column(
        &self,
        node: NodeId,
        table: &str,
        col: &str,
    ) -> crate::databases::classes::ColumnRow {
        let rows = self
            .s
            .databases
            .deps()
            .columns
            .list(self.team.id, node)
            .await
            .unwrap();
        rows.iter()
            .find(|r| r.is_live() && r.column.table == table && r.column.column == col)
            .cloned()
            .unwrap_or_else(|| panic!("no column {table}.{col} in {rows:?}"))
    }

    /// Runs `sql` as the owner of `node`: the rows an app writes on its live database.
    async fn live_sql(&self, node: NodeId, sql: &str) -> Vec<Vec<ruum_dbengine::Value>> {
        let row = self
            .s
            .databases
            .deps()
            .store
            .get(self.team.id, node)
            .await
            .unwrap()
            .unwrap();
        let engine = self.s.database_engines.get(row.engine).unwrap().clone();
        let key = self
            .s
            .tenant_keys
            .engine_key(self.team.id, row.key_node_id)
            .await
            .unwrap();
        engine
            .execute(
                &ruum_dbengine::RoleRef::new(row.database_ref(), ruum_dbengine::RoleKind::Owner)
                    .unwrap(),
                &key,
                &ruum_dbengine::StatementRequest {
                    sql: sql.into(),
                    params: vec![],
                    mode: ruum_dbengine::StatementMode::Write,
                    timeout: Duration::from_secs(30),
                    max_rows: 100,
                    max_bytes: None,
                },
            )
            .await
            .unwrap()
            .rows
    }

    /// The `app.deployed` entries of the live releases of `app`, newest first.
    async fn deployed_events(&self, app: NodeId) -> Vec<crate::journal::JournalEntry> {
        let mut out: Vec<_> = self
            .s
            .journal
            .read(&self.a(), None, 1000)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|e| {
                e.event == EventType::AppDeployed
                    && e.node_id == Some(app)
                    && e.data["environment"] == "live"
            })
            .collect();
        out.reverse();
        out
    }

    /// The journal of a failed publish's restore of `live` (review W-3a-m 2): the
    /// `database.restore_started` entry names the trigger, the restore point, the safety point
    /// of `entry` (a `details.rollback` item) and the migration rows; `database.restored`
    /// names the rows now `rolled_back`; a `database_restores` job is finished.
    async fn assert_publish_restore(&self, live: NodeId, entry: &Value, ids: &[Uuid]) {
        let started = self
            .s
            .journal
            .node_entries(
                &self.a(),
                live,
                i64::MAX,
                &[EventType::DatabaseRestoreStarted],
                10,
            )
            .await
            .unwrap();
        let started = started
            .iter()
            .find(|e| e.data["restore_id"] == entry["restore_id"])
            .unwrap_or_else(|| panic!("no restore_started for {entry}: {started:?}"));
        assert_eq!(
            started.data["trigger"], "publish_failed",
            "{:?}",
            started.data
        );
        assert_eq!(started.data["target"], "in_place");
        assert_eq!(
            started.data["safety_restore_point_id"],
            entry["safety_restore_point_id"]
        );
        assert_eq!(started.data["migration_ids"], json!(ids));
        assert!(started.data["deployment_id"].is_string());
        let points = self
            .s
            .databases
            .deps()
            .store
            .points(self.team.id, live, None, 100, None)
            .await
            .unwrap();
        let safety = points
            .iter()
            .find(|p| json!(p.id) == entry["safety_restore_point_id"])
            .expect("the safety point of the rollback");
        assert_eq!(safety.reason, "before_restore");
        let point: Uuid = serde_json::from_value(started.data["restore_point_id"].clone()).unwrap();
        assert_eq!(
            points
                .iter()
                .find(|p| p.id == point)
                .map(|p| p.reason.as_str()),
            Some("before_migration")
        );
        let restored = self
            .s
            .journal
            .node_entries(
                &self.a(),
                live,
                i64::MAX,
                &[EventType::DatabaseRestored],
                10,
            )
            .await
            .unwrap();
        let restored = restored
            .iter()
            .find(|e| e.data["restore_id"] == entry["restore_id"])
            .unwrap_or_else(|| panic!("no restored for {entry}: {restored:?}"));
        assert_eq!(restored.data["migration_ids"], json!(ids));
    }

    /// Restores `point` of `live` into a new database (D-4) and gives its node once it serves.
    async fn restored_copy(&self, live: NodeId, point: Uuid) -> NodeId {
        let copy = self
            .s
            .databases
            .restore_database(
                &self.a(),
                live,
                crate::databases::backups::RestoreRequest {
                    at: None,
                    restore_point_id: Some(point),
                    target: crate::databases::backups::Target::NewNode,
                    name: Some(format!("copy {}", Uuid::now_v7().simple())),
                },
                "https://ruum.test",
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        for _ in 0..600 {
            let db = self.s.databases.get(&self.a(), copy).await.unwrap();
            if db.status.state == ProviderState::Ready {
                return copy;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the restored copy {copy} does not serve");
    }

    fn meter(&self, app: NodeId, actor: Actor) -> i64 {
        self.usage.total(
            self.team.id,
            app,
            Charged::deployer(actor).unwrap(),
            Meter::Migrations,
        )
    }
}

fn yaml(binding: &str, db: NodeId, role: &str) -> String {
    format!(
        "runtime: static\nbindings:\n  {binding}:\n    node: \"node:{db}\"\n    role: {role}\n\
         migrations:\n  {binding}: migrations/\n"
    )
}

fn stage<'a>(d: &'a AppDeployment, name: &str) -> &'a Value {
    d.stages
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no stage {name}: {:?}", d.stages))
}

fn names(d: &AppDeployment) -> Vec<String> {
    d.stages
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect()
}

fn refusal(e: &Error) -> (u16, String, Option<String>, Value) {
    let a = e.to_api();
    (
        e.http_status(),
        a.code.as_str().to_string(),
        a.hint.clone(),
        a.details.as_deref().cloned().unwrap_or(Value::Null),
    )
}

// ------------------------------------------------------------------ the stage

/// A preview with two migrations gets them on its branch, in order, through D-2 (restore
/// points, rows with the deployer as actor, the header's classes confirmed for a person with
/// manage); the live database is untouched; the meter counts two runs for the deployer. A
/// manifest without migrations has no stage `migrations`.
#[tokio::test]
async fn a_preview_runs_its_migrations_on_its_branch_only() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[
                ("0002_beds.sql", BEDS),
                ("0001_plants.sql", PLANTS),
                ("README.md", "notes"),
            ],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    assert_eq!(
        names(&d),
        [
            "unpack",
            "validate",
            "build",
            "test",
            "bindings",
            "migrations",
            "image",
            "start",
            "check"
        ]
    );
    assert_eq!(stage(&d, "migrations")["state"], "done");
    let branch = w.branch_of(d.id, "db").await;
    assert_ne!(branch, live);
    let row =
        w.s.databases
            .deps()
            .store
            .get(w.team.id, branch)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.branch_of, Some(live));
    assert_eq!(row.branch_data, Some(DataCopy::Masked));
    assert_eq!(w.tables(branch).await, ["beds", "plants"]);
    // The live catalog and its migration rows are untouched.
    assert!(
        w.tables(live).await.is_empty(),
        "the live database is untouched"
    );
    assert!(w.migrations(live).await.is_empty());
    // The branch's rows: in name order, applied, with the deployer as actor and a restore point.
    let rows = w.migrations(branch).await;
    let got: Vec<(&str, MigrationStatus)> =
        rows.iter().map(|r| (r.name.as_str(), r.status)).collect();
    assert_eq!(
        got,
        [
            ("0001_plants", MigrationStatus::Applied),
            ("0002_beds", MigrationStatus::Applied)
        ]
    );
    for r in &rows {
        assert_eq!(r.actor, w.a().actor);
        assert!(r.restore_point_id.is_some());
    }
    // The header's classes: see the data cluster test (the memory engine keeps no column rows
    // of a Postgres database).
    assert_eq!(w.meter(app, w.a().actor), 2);
    // Without migrations the stages are as before.
    let plain = w
        .run(
            &w.a(),
            app,
            &format!(
                "runtime: static\nbindings:\n  db:\n    node: \"node:{live}\"\n    role: edit\n"
            ),
            &[],
            None,
        )
        .await;
    assert_eq!(plain.state, DeploymentState::Ready, "{:?}", plain.stages);
    assert!(!names(&plain).contains(&"migrations".to_string()));
    assert_eq!(w.meter(app, w.a().actor), 2);
}

/// A failing migration fails the stage with a machine-readable error and leaves the branch as
/// it was before that migration; nothing later runs; the live database is untouched.
#[tokio::test]
async fn a_failing_migration_fails_the_stage_and_leaves_the_branch() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", FAILS)],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Failed);
    let s = stage(&d, "migrations");
    assert_eq!(s["state"], "failed", "{s}");
    assert_eq!(s["error"]["code"], "migration_failed", "{s}");
    assert_eq!(s["error"]["hint"], "migration_failed");
    assert_eq!(s["error"]["details"]["pointer"], "/migrations/db");
    assert_eq!(s["error"]["details"]["binding"], "db");
    assert_eq!(s["error"]["details"]["migration"], "0002_beds");
    assert_eq!(s["error"]["details"]["file"], "migrations/0002_beds.sql");
    assert!(s["error"]["details"]["sqlstate"].is_string(), "{s}");
    for later in ["image", "start", "check"] {
        assert_eq!(stage(&d, later)["state"], "skipped");
    }
    let branch = w.branch_of(d.id, "db").await;
    assert_eq!(
        w.tables(branch).await,
        ["plants"],
        "the failed migration left nothing"
    );
    let rows = w.migrations(branch).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].status, MigrationStatus::Failed);
    assert!(w.tables(live).await.is_empty());
    // Both runs reached the engine.
    assert_eq!(w.meter(app, w.a().actor), 2);
}

/// A superseding preview of the same draft reuses the branch and runs only the migration the
/// branch has not applied; a changed migration that the branch applied fails with
/// `migration_changed`, never a silent skip.
#[tokio::test]
async fn a_superseding_preview_runs_only_new_migrations() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let y = yaml("db", live, "edit");
    let first = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS)],
            Some("feature"),
        )
        .await;
    assert_eq!(first.state, DeploymentState::Ready, "{:?}", first.stages);
    let branch = w.branch_of(first.id, "db").await;
    let second = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            Some("feature"),
        )
        .await;
    assert_eq!(second.state, DeploymentState::Ready, "{:?}", second.stages);
    assert_eq!(
        w.branch_of(second.id, "db").await,
        branch,
        "the same branch"
    );
    let rows = w.migrations(branch).await;
    let got: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(got, ["0001_plants", "0002_beds"], "0001 ran once");
    assert_eq!(w.tables(branch).await, ["beds", "plants"]);
    assert_eq!(w.meter(app, w.a().actor), 2);
    // A changed 0001: the stage fails, and nothing runs.
    let changed = "create table plants (id integer primary key, name text, size integer)\n";
    let third = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", changed), ("0002_beds.sql", BEDS)],
            Some("feature"),
        )
        .await;
    assert_eq!(third.state, DeploymentState::Failed);
    let s = stage(&third, "migrations");
    assert_eq!(s["error"]["code"], "conflict", "{s}");
    assert_eq!(s["error"]["hint"], "migration_changed");
    assert_eq!(s["error"]["details"]["migration"], "0001_plants");
    assert_eq!(s["error"]["details"]["file"], "migrations/0001_plants.sql");
    assert_eq!(w.migrations(branch).await.len(), 2);
    assert_eq!(w.meter(app, w.a().actor), 2);
}

/// The refusals before the answer: `422` with the pointer, nothing stored. The same deployer
/// with a database binding of role edit gets the `202`.
#[tokio::test]
async fn migrations_need_a_database_binding_with_role_edit() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let folder = make(&w.s, &w.a(), w.data, "Docs", NodeKind::Folder).await;
    let app = w.app(w.data, "Shop app").await;
    let ok = [("0001_plants.sql", PLANTS)];
    // (app.yaml, migration files, the pointer of the 422, the file it names)
    type Case<'a> = (String, Vec<(&'a str, &'a str)>, &'a str, Option<&'a str>);
    let cases: Vec<Case> = vec![
        // No binding of that name.
        (
            "runtime: static\nmigrations:\n  db: migrations/\n".to_string(),
            ok.to_vec(),
            "/migrations/db",
            None,
        ),
        // A database binding with role view.
        (
            yaml("db", live, "view"),
            ok.to_vec(),
            "/migrations/db",
            None,
        ),
        // A folder binding (view; edit is refused for it by the bindings rules).
        (
            format!(
                "runtime: static\nbindings:\n  db:\n    node: \"node:{folder}\"\n    role: view\n\
                 migrations:\n  db: migrations/\n"
            ),
            ok.to_vec(),
            "/migrations/db",
            None,
        ),
        // No migration file in the folder.
        (
            yaml("db", live, "edit"),
            vec![("notes.txt", "x")],
            "/migrations/db",
            None,
        ),
        // A file name that is not NNNN_name.sql.
        (
            yaml("db", live, "edit"),
            vec![("1_plants.sql", PLANTS)],
            "/migrations/db",
            Some("migrations/1_plants.sql"),
        ),
        // A header that does not parse.
        (
            yaml("db", live, "edit"),
            vec![(
                "0001_plants.sql",
                "-- ruum:classes plants.name=normal\ncreate table x (id int)\n",
            )],
            "/migrations/db",
            Some("migrations/0001_plants.sql"),
        ),
        // An empty file.
        (
            yaml("db", live, "edit"),
            vec![("0001_plants.sql", " \n")],
            "/migrations/db",
            Some("migrations/0001_plants.sql"),
        ),
    ];
    for (y, files, pointer, file) in cases {
        let e = w.deploy(&w.a(), app, &y, &files, None).await.unwrap_err();
        let (status, code, hint, details) = refusal(&e);
        assert_eq!(
            (status, code.as_str()),
            (422, "validation_failed"),
            "{y}: {e:?}"
        );
        assert_eq!(hint.as_deref(), Some(pointer), "{y}");
        assert_eq!(details["pointer"], pointer, "{y}");
        if let Some(f) = file {
            assert_eq!(details["file"], f, "{y}");
        }
    }
    let page =
        w.s.apps
            .list_deployments(&w.a(), app, None, PageRequest::default())
            .await
            .unwrap();
    assert!(page.items.is_empty(), "nothing stored");
    // Positive control.
    w.deploy(&w.a(), app, &yaml("db", live, "edit"), &ok, None)
        .await
        .unwrap();
}

/// A publish with two migrations applies both on live in order, records `migrations` on the live
/// deployment and `migrations_applied: 2` on `app.deployed`; a second publish with the same files
/// skips both (`already_applied`, `migrations_applied: 0`).
#[tokio::test]
async fn publishing_runs_new_migrations_on_live_and_skips_applied() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let y = yaml("db", live, "edit");
    let d1 = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            None,
        )
        .await;
    assert_eq!(d1.state, DeploymentState::Ready, "{:?}", d1.stages);

    let published =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d1.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap();
    let Published::Live(live1) = published else {
        panic!("expected live deployment");
    };
    assert_eq!(stage(&live1, "migrations")["state"], "done");
    assert_eq!(
        live1.migrations,
        vec![
            json!({ "binding": "db", "database_id": live, "name": "0001_plants", "status": "applied" }),
            json!({ "binding": "db", "database_id": live, "name": "0002_beds", "status": "applied" }),
        ]
    );
    assert_eq!(w.tables(live).await, ["beds", "plants"]);
    let rows = w.migrations(live).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].status, MigrationStatus::Applied);
    assert_eq!(rows[1].status, MigrationStatus::Applied);
    assert!(rows[0].restore_point_id.is_some());
    assert_eq!(rows[0].restore_point_id, rows[1].restore_point_id);
    let events = w.deployed_events(app).await;
    assert_eq!(events[0].data["migrations_applied"], 2, "{events:?}");

    // A second preview with the same migrations: publishing skips both (`already_applied`).
    let d2 = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            None,
        )
        .await;
    assert_eq!(d2.state, DeploymentState::Ready);
    let Published::Live(live2) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d2.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live deployment");
    };
    assert_eq!(
        live2.migrations,
        vec![
            json!({ "binding": "db", "database_id": live, "name": "0001_plants", "status": "already_applied" }),
            json!({ "binding": "db", "database_id": live, "name": "0002_beds", "status": "already_applied" }),
        ]
    );
    let events2 = w.deployed_events(app).await;
    assert_eq!(events2[0].data["migrations_applied"], 0, "{events2:?}");
    // Nothing ran twice: still one row per migration.
    assert_eq!(w.migrations(live).await.len(), 2);
}

const UNIQUE_NAMES: &str = "create unique index plants_name on plants (name)\n";

/// The publish of a deployment whose second new migration fails on live (card W-3a-m): the
/// preview of `0001`..`0003` is ready (its branch has no rows), then the live app writes two
/// plants with one name, so `0003` (a unique index) fails on live after `0002` applied. The live
/// database is restored to its state before the publish (the rows stay, `beds` is gone, `0002`
/// is `rolled_back`, `0003` `failed`), the publish fails with the stage error and the live
/// deployment does not change. After the live data is fixed, the same preview publishes and
/// runs `0002` and `0003` (never `0001` again), and a rerun runs nothing. Returns the branches
/// it made.
async fn a_failed_publish_leaves_live_as_it_was(w: &World, live: NodeId) -> Vec<NodeId> {
    let app = w.app(w.data, "Shop app").await;
    let y = yaml("db", live, "edit");
    let d1 = w
        .run(&w.a(), app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    assert_eq!(d1.state, DeploymentState::Ready, "{:?}", d1.stages);
    let b1 = w.branch_of(d1.id, "db").await;
    let Published::Live(live1) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d1.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live v1");
    };
    assert_eq!(w.tables(live).await, ["plants"]);
    let files = [
        ("0001_plants.sql", PLANTS),
        ("0002_beds.sql", BEDS),
        ("0003_unique_names.sql", UNIQUE_NAMES),
    ];
    let d2 = w.run(&w.a(), app, &y, &files, None).await;
    assert_eq!(d2.state, DeploymentState::Ready, "{:?}", d2.stages);
    let b2 = w.branch_of(d2.id, "db").await;
    w.live_sql(
        live,
        "insert into plants (id, name) values (1, 'fern'), (2, 'fern')",
    )
    .await;

    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d2.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, _, details) = refusal(&err);
    assert_eq!(
        (status, code.as_str()),
        (422, "migration_failed"),
        "{err:?}"
    );
    assert_eq!(details["stage"], "migrations", "{details}");
    assert_eq!(details["migration"], "0003_unique_names", "{details}");
    // The answer says that the live database was restored, and where the writes made during
    // the publish are kept (review W-3a-m 3).
    let rollback = details["rollback"].as_array().cloned().unwrap_or_default();
    assert_eq!(rollback.len(), 1, "{details}");
    assert_eq!(rollback[0]["database_id"], json!(live), "{details}");
    assert_eq!(rollback[0]["outcome"], "restored", "{details}");
    // The live deployment and the live database are as they were.
    assert_eq!(
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id,
        Some(live1.id)
    );
    assert_eq!(w.tables(live).await, ["plants"]);
    assert_eq!(w.live_sql(live, "select id from plants").await.len(), 2);
    let hist = w.migrations(live).await;
    let status_of = |name: &str| -> Vec<MigrationStatus> {
        hist.iter()
            .filter(|m| m.name == name)
            .map(|m| m.status)
            .collect()
    };
    assert_eq!(status_of("0001_plants"), [MigrationStatus::Applied]);
    assert_eq!(status_of("0002_beds"), [MigrationStatus::RolledBack]);
    assert_eq!(status_of("0003_unique_names"), [MigrationStatus::Failed]);
    let cols =
        w.s.databases
            .deps()
            .columns
            .list(w.team.id, live)
            .await
            .unwrap();
    assert!(
        !cols.iter().any(|c| c.is_live() && c.column.table == "beds"),
        "a rolled back table is still in the catalog: {cols:?}"
    );
    assert_eq!(w.deployed_events(app).await.len(), 1);
    // One restore point before the migrations of the publish, one safety point before the
    // rollback (it keeps writes that landed after the first one).
    let reasons: Vec<String> =
        w.s.databases
            .deps()
            .store
            .points(w.team.id, live, None, 100, None)
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.reason)
            .collect();
    assert_eq!(
        reasons.iter().filter(|r| *r == "before_restore").count(),
        1,
        "{reasons:?}"
    );
    let beds_id = hist.iter().find(|m| m.name == "0002_beds").unwrap().id;
    w.assert_publish_restore(live, &rollback[0], &[beds_id])
        .await;

    // The live data fixed, the same preview publishes: 0002 and 0003 run, 0001 does not.
    w.live_sql(live, "delete from plants where id = 2").await;
    let Published::Live(live2) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d2.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live v2");
    };
    assert_eq!(
        live2.migrations,
        vec![
            json!({ "binding": "db", "database_id": live, "name": "0001_plants", "status": "already_applied" }),
            json!({ "binding": "db", "database_id": live, "name": "0002_beds", "status": "applied" }),
            json!({ "binding": "db", "database_id": live, "name": "0003_unique_names", "status": "applied" }),
        ]
    );
    assert_eq!(w.tables(live).await, ["beds", "plants"]);
    assert_eq!(w.live_sql(live, "select id from plants").await.len(), 1);

    // A rerun: a new preview of the same files publishes and runs nothing.
    let d3 = w.run(&w.a(), app, &y, &files, None).await;
    assert_eq!(d3.state, DeploymentState::Ready, "{:?}", d3.stages);
    let b3 = w.branch_of(d3.id, "db").await;
    let rows_before: Vec<Uuid> = w.migrations(live).await.iter().map(|m| m.id).collect();
    let Published::Live(live3) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d3.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live v3");
    };
    assert_eq!(live3.migrations.len(), 3);
    assert!(
        live3
            .migrations
            .iter()
            .all(|m| m["status"] == "already_applied"),
        "{:?}",
        live3.migrations
    );
    let rows_after: Vec<Uuid> = w.migrations(live).await.iter().map(|m| m.id).collect();
    assert_eq!(rows_before, rows_after);
    assert_eq!(
        w.deployed_events(app).await[0].data["migrations_applied"],
        0
    );
    vec![b1, b2, b3]
}

#[tokio::test]
async fn a_failed_second_migration_at_publish_leaves_live_as_it_was() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    a_failed_publish_leaves_live_as_it_was(&w, live).await;
}

/// A live hook that writes a row to the live database (a write of the live app while the
/// publish runs, after the publish's restore point), then fails the release.
struct WriteThenRefuse {
    engine: Arc<dyn ruum_dbengine::DatabaseEngine>,
    role: ruum_dbengine::RoleRef,
    key: ruum_dbengine::PseudonymKey,
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for WriteThenRefuse {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> crate::error::Result<()> {
        self.engine
            .execute(
                &self.role,
                &self.key,
                &ruum_dbengine::StatementRequest {
                    sql: "insert into plants (id, name) values (7, 'late')".into(),
                    params: vec![],
                    mode: ruum_dbengine::StatementMode::Write,
                    timeout: Duration::from_secs(30),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        Err(Error::Api(crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the hook refuses the release",
        )))
    }
}

/// Review W-3a-m 6: a failure *after* the migrations (a live hook) restores the live database
/// to the publish's restore point: the publish answers with the hook's error and
/// `details.rollback` (restored, with the safety point), the run is `rolled_back`, the live
/// deployment does not change, and the journal tells it. The hook wrote a row after the
/// publish's restore point: it is not on live after the rollback, and a D-4 restore of the
/// safety point brings it back (with the migration's table). Returns the databases it made.
async fn a_failure_after_the_migrations_restores_live(w: &World, live: NodeId) -> Vec<NodeId> {
    let app = w.app(w.data, "Hooked app").await;
    let y = yaml("db", live, "edit");
    let d1 = w
        .run(&w.a(), app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    let Published::Live(live1) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d1.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live v1");
    };
    let d2 = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            None,
        )
        .await;
    assert_eq!(d2.state, DeploymentState::Ready, "{:?}", d2.stages);
    let mut made = vec![
        w.branch_of(d1.id, "db").await,
        w.branch_of(d2.id, "db").await,
    ];
    let row =
        w.s.databases
            .deps()
            .store
            .get(w.team.id, live)
            .await
            .unwrap()
            .unwrap();
    w.s.apps.add_live_hook(Arc::new(WriteThenRefuse {
        engine: w.s.database_engines.get(row.engine).unwrap().clone(),
        role: ruum_dbengine::RoleRef::new(row.database_ref(), ruum_dbengine::RoleKind::Owner)
            .unwrap(),
        key: w
            .s
            .tenant_keys
            .engine_key(w.team.id, row.key_node_id)
            .await
            .unwrap(),
    }));
    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d2.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, _, _, details) = refusal(&err);
    assert_eq!(status, 409, "{err:?}");
    let rollback = details["rollback"].as_array().cloned().unwrap_or_default();
    assert_eq!(rollback.len(), 1, "{details}");
    assert_eq!(rollback[0]["outcome"], "restored", "{details}");
    let beds = w
        .migrations(live)
        .await
        .into_iter()
        .find(|m| m.name == "0002_beds")
        .unwrap();
    assert_eq!(beds.status, MigrationStatus::RolledBack);
    assert_eq!(rollback[0]["migration_ids"], json!([beds.id]), "{details}");
    assert_eq!(w.tables(live).await, ["plants"]);
    assert!(w.live_sql(live, "select id from plants").await.is_empty());
    assert_eq!(
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id,
        Some(live1.id)
    );
    w.assert_publish_restore(live, &rollback[0], &[beds.id])
        .await;
    // The late write is kept in the safety point.
    let safety: Uuid =
        serde_json::from_value(rollback[0]["safety_restore_point_id"].clone()).unwrap();
    let copy = w.restored_copy(live, safety).await;
    assert_eq!(w.tables(copy).await, ["beds", "plants"]);
    assert_eq!(w.live_sql(copy, "select id from plants").await.len(), 1);
    made.push(copy);
    made
}

/// A live hook that applies another migration to the live database with D-2 (a person's
/// `applyDatabaseMigration` after the publish's batch), then fails the release.
struct MigrateThenRefuse {
    databases: Arc<crate::databases::DatabaseService>,
    ctx: Context,
    node: NodeId,
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for MigrateThenRefuse {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> crate::error::Result<()> {
        self.databases
            .apply_migration(
                &self.ctx,
                self.node,
                crate::databases::migrations::ApplyMigration {
                    name: "0100_seeds".into(),
                    up: "create table seeds (id integer primary key)\n".into(),
                    approval_id: None,
                    data_classes: None,
                    dry_run: None,
                },
                "https://ruum.test",
            )
            .await
            .unwrap();
        Err(Error::Api(crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the hook refuses the release",
        )))
    }
}

/// Kimi W-3a-m re-check 2, 10: a migration applied after the publish's batch (here by a person
/// with D-2, from a live hook) would be undone by a restore to the batch's point, with its row
/// left `applied`: the failed publish keeps its batch instead (`kept`, reason
/// `database_changed_since`); schema and history agree.
#[tokio::test]
async fn a_migration_after_the_batch_keeps_the_batch() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    w.s.apps.add_live_hook(Arc::new(MigrateThenRefuse {
        databases: w.s.databases.clone(),
        ctx: w.a(),
        node: live,
    }));
    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, _, _, details) = refusal(&err);
    assert_eq!(status, 409, "{err:?}");
    let rollback = details["rollback"].as_array().cloned().unwrap_or_default();
    assert_eq!(rollback.len(), 1, "{details}");
    assert_eq!(rollback[0]["outcome"], "kept", "{details}");
    assert_eq!(rollback[0]["reason"], "database_changed_since", "{details}");
    assert_eq!(w.tables(live).await, ["plants", "seeds"]);
    let hist = w.migrations(live).await;
    assert!(
        hist.iter().all(|m| m.status == MigrationStatus::Applied),
        "{hist:?}"
    );
    assert_eq!(hist.len(), 2, "{hist:?}");
}

#[tokio::test]
async fn a_failure_after_the_migrations_restores_live_on_memory() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    a_failure_after_the_migrations_restores_live(&w, live).await;
}

/// Review W-3a-m 6: two bindings of one deployment on the same live database, the second
/// batch failing after one of its migrations ran: the second batch restores itself, then the
/// first is restored, newest first; both runs are `rolled_back`, the failed one `failed`.
#[tokio::test]
async fn two_bindings_of_one_database_are_undone_in_reverse_order() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Two bindings").await;
    let one = yaml("db", live, "edit");
    let d1 = w
        .run(&w.a(), app, &one, &[("0001_plants.sql", PLANTS)], None)
        .await;
    w.s.apps
        .publish_deployment(
            &w.a(),
            app,
            d1.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    let two = format!(
        "runtime: static\nbindings:\n  a:\n    node: \"node:{live}\"\n    role: edit\n  \
         b:\n    node: \"node:{live}\"\n    role: edit\nmigrations:\n  a: ma/\n  b: mb/\n"
    );
    let d2 = w
        .deploy_files(
            &w.a(),
            app,
            &[
                ("app.yaml", two.as_bytes()),
                ("index.html", INDEX),
                ("ma/0001_plants.sql", PLANTS.as_bytes()),
                ("ma/0002_beds.sql", BEDS.as_bytes()),
                (
                    "mb/0003_seeds.sql",
                    b"create table seeds (id integer primary key)\n",
                ),
                ("mb/0004_unique_names.sql", UNIQUE_NAMES.as_bytes()),
            ],
            None,
        )
        .await
        .unwrap();
    let d2 = w.settled(&w.a(), app, d2.id).await;
    assert_eq!(d2.state, DeploymentState::Ready, "{:?}", d2.stages);
    w.live_sql(
        live,
        "insert into plants (id, name) values (1, 'fern'), (2, 'fern')",
    )
    .await;
    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d2.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, _, details) = refusal(&err);
    assert_eq!(
        (status, code.as_str()),
        (422, "migration_failed"),
        "{err:?}"
    );
    assert_eq!(details["migration"], "0004_unique_names", "{details}");
    let rollback = details["rollback"].as_array().cloned().unwrap_or_default();
    assert_eq!(rollback.len(), 2, "{details}");
    assert!(
        rollback.iter().all(|r| r["outcome"] == "restored"),
        "{details}"
    );
    let hist = w.migrations(live).await;
    let id_of = |name: &str| hist.iter().find(|m| m.name == name).unwrap().id;
    let status_of = |name: &str| hist.iter().find(|m| m.name == name).unwrap().status;
    assert_eq!(status_of("0001_plants"), MigrationStatus::Applied);
    assert_eq!(status_of("0002_beds"), MigrationStatus::RolledBack);
    assert_eq!(status_of("0003_seeds"), MigrationStatus::RolledBack);
    assert_eq!(status_of("0004_unique_names"), MigrationStatus::Failed);
    // The batch of `b` first (it restored itself), then the batch of `a`.
    w.assert_publish_restore(live, &rollback[0], &[id_of("0003_seeds")])
        .await;
    w.assert_publish_restore(live, &rollback[1], &[id_of("0002_beds")])
        .await;
    assert_eq!(w.tables(live).await, ["plants"]);
    assert_eq!(w.live_sql(live, "select id from plants").await.len(), 2);
}

/// Kimi W-3a-m 1: the batch checks the preflight's authorization again under the migration
/// lock. A pending migration that the publish did not check (here: an empty allowed set, as
/// when another publish's rollback made an applied one pending) is refused with `409` and
/// nothing runs (no restore point); for an agent the hint is `approval_stale`. A person's
/// `manage` is checked again too: without it, `403` and nothing runs.
#[tokio::test]
async fn the_batch_checks_the_authorization_again_under_the_lock() {
    use crate::databases::migrations::{
        DecidedElsewhere, PublishAuth, PublishMigration, PublishOf,
    };
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let row =
        w.s.databases
            .deps()
            .store
            .get(w.team.id, live)
            .await
            .unwrap()
            .unwrap();
    let batch = [PublishMigration {
        name: "0001_plants".into(),
        up: PLANTS.into(),
        data_classes: Default::default(),
    }];
    let publish = PublishOf {
        app_id: live,
        deployment_id: Uuid::now_v7(),
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let none = std::collections::HashSet::new();
    let decided = DecidedElsewhere {
        approval_id: Some(Uuid::now_v7()),
        decided_by: w.alice,
        classes: vec![],
    };
    let e =
        w.s.databases
            .run_publish_batch(
                &w.a(),
                &row,
                &batch,
                false,
                false,
                Some(&decided),
                PublishAuth {
                    allowed_new: &none,
                    require_manage: false,
                    guard: None,
                },
                publish,
                deadline,
            )
            .await
            .unwrap_err();
    let (status, _, hint, _) = refusal(&e.error);
    assert_eq!((status, hint.as_deref()), (409, Some("approval_stale")));
    assert!(e.restore.is_none());
    let e =
        w.s.databases
            .run_publish_batch(
                &w.a(),
                &row,
                &batch,
                true,
                true,
                None,
                PublishAuth {
                    allowed_new: &none,
                    require_manage: true,
                    guard: None,
                },
                publish,
                deadline,
            )
            .await
            .unwrap_err();
    assert_eq!(
        refusal(&e.error).2.as_deref(),
        Some("live_migrations_changed")
    );

    // A person without manage on the database: refused now, although the name is allowed.
    let bob = w.s.identity.upsert_from_login(&login("bob")).await.unwrap();
    let (_, token) =
        w.s.tenants
            .invite_as(
                &w.a(),
                bob.email.clone(),
                crate::tenants::MemberRole::Member,
                Some(Role::Edit),
                None,
            )
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(bob.id), &token)
        .await
        .unwrap();
    let allowed: std::collections::HashSet<String> = ["0001_plants".to_string()].into();
    let e =
        w.s.databases
            .run_publish_batch(
                &ctx(w.team.id, bob.id),
                &row,
                &batch,
                true,
                true,
                None,
                PublishAuth {
                    allowed_new: &allowed,
                    require_manage: true,
                    guard: None,
                },
                publish,
                deadline,
            )
            .await
            .unwrap_err();
    assert_eq!(refusal(&e.error).0, 403);
    assert!(w.tables(live).await.is_empty());
    assert!(w.migrations(live).await.is_empty());
    let points =
        w.s.databases
            .deps()
            .store
            .points(w.team.id, live, None, 10, None)
            .await
            .unwrap();
    assert!(points.is_empty(), "{points:?}");

    // A `failed` row of the name whose outcome is open (Kimi W-3a-m re-check, 2) fences the
    // name: `409`, hint `migration_outcome_unknown`, nothing runs.
    let fence = MigrationRow {
        id: Uuid::now_v7(),
        tenant_id: w.team.id,
        node_id: live,
        name: "0001_plants".into(),
        checksum: crate::databases::migrations::checksum(PLANTS),
        up_sql: PLANTS.into(),
        data_classes: json!({}),
        status: MigrationStatus::Failed,
        error: Some(format!(
            "{}: the connection broke",
            crate::databases::migrations::OUTCOME_UNKNOWN
        )),
        restore_point_id: None,
        actor: w.a().actor,
        at: crate::now(),
    };
    let record = |row: MigrationRow| crate::databases::migrations::MigrationRecord {
        row,
        event: None,
        take: None,
    };
    w.s.databases
        .deps()
        .store
        .record_migration(
            &w.a(),
            record(fence.clone()),
            &*w.s.databases.deps().approvals,
        )
        .await
        .unwrap();
    let e =
        w.s.databases
            .run_publish_batch(
                &w.a(),
                &row,
                &batch,
                true,
                true,
                None,
                PublishAuth {
                    allowed_new: &allowed,
                    require_manage: true,
                    guard: None,
                },
                publish,
                deadline,
            )
            .await
            .unwrap_err();
    assert_eq!(
        refusal(&e.error).2.as_deref(),
        Some("migration_outcome_unknown")
    );
    assert!(w.tables(live).await.is_empty());
    // A newer row of the name (a person's later run that failed cleanly) does not lift the
    // fence (Kimi W-3a-m re-check 2, 9); only the fence row itself going does.
    w.s.databases
        .deps()
        .store
        .record_migration(
            &w.a(),
            record(MigrationRow {
                id: Uuid::now_v7(),
                error: Some("SQLSTATE 42P01: x".into()),
                at: crate::now(),
                ..fence.clone()
            }),
            &*w.s.databases.deps().approvals,
        )
        .await
        .unwrap();
    let e =
        w.s.databases
            .run_publish_batch(
                &w.a(),
                &row,
                &batch,
                true,
                true,
                None,
                PublishAuth {
                    allowed_new: &allowed,
                    require_manage: true,
                    guard: None,
                },
                publish,
                deadline,
            )
            .await
            .unwrap_err();
    assert_eq!(
        refusal(&e.error).2.as_deref(),
        Some("migration_outcome_unknown")
    );
    assert_eq!(
        w.s.databases
            .deps()
            .store
            .drop_migration_intents(w.team.id, live, &[fence.id])
            .await
            .unwrap(),
        1
    );

    // The same batch with the authorization: it runs.
    let ok =
        w.s.databases
            .run_publish_batch(
                &w.a(),
                &row,
                &batch,
                true,
                true,
                None,
                PublishAuth {
                    allowed_new: &allowed,
                    require_manage: true,
                    guard: None,
                },
                publish,
                deadline,
            )
            .await
            .unwrap();
    assert!(ok.rollback.is_some());
    assert_eq!(w.tables(live).await, ["plants"]);
}

/// Changed migration checksum on publish is refused (`409 conflict`, hint `migration_changed`),
/// and a person with only `edit` (not `manage`) on the live database cannot publish new live
/// migrations (`403 permission_denied`).
#[tokio::test]
async fn publish_checks_migration_checksum_and_live_manage_role() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let y = yaml("db", live, "edit");
    let d1 = w
        .run(&w.a(), app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    // Made before the first publish, so its preview (on a branch without migrations) is ready.
    let changed_dep = w
        .run(
            &w.a(),
            app,
            &y,
            &[(
                "0001_plants.sql",
                "create table plants (id integer primary key, title text)\n",
            )],
            None,
        )
        .await;
    assert_eq!(changed_dep.state, DeploymentState::Ready);
    w.s.apps
        .publish_deployment(
            &w.a(),
            app,
            d1.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                changed_dep.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, hint, _) = refusal(&err);
    assert_eq!(
        (status, code.as_str(), hint.as_deref()),
        (409, "conflict", Some("migration_changed"))
    );

    let bob = w.s.identity.upsert_from_login(&login("bob")).await.unwrap();
    let (_, token) =
        w.s.tenants
            .invite_as(
                &w.a(),
                bob.email.clone(),
                crate::tenants::MemberRole::Member,
                Some(Role::Edit),
                None,
            )
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(bob.id), &token)
        .await
        .unwrap();
    let bob_ctx = ctx(w.team.id, bob.id);
    let d_new = w
        .run(
            &bob_ctx,
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            None,
        )
        .await;
    assert_eq!(d_new.state, DeploymentState::Ready);
    let e =
        w.s.apps
            .publish_deployment(
                &bob_ctx,
                app,
                d_new.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    assert_eq!(refusal(&e).0, 403);
    assert_eq!(w.tables(live).await, ["plants"]);

    // All-already-applied deployment publishes fine with `edit`.
    let d_same = w
        .run(&bob_ctx, app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    w.s.apps
        .publish_deployment(
            &bob_ctx,
            app,
            d_same.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap();
}

/// An agent's publish of a deployment with new migrations asks for W-3b app approval listing
/// `changes.migrations`, `changes.planned_columns`, and `changes.unconfirmed_columns`, and when
/// approved with `classes`, runs the live migrations recording `approval_id` on
/// `database.migration_applied` and confirming the columns as the decider.
#[tokio::test]
async fn agent_publish_with_migrations_uses_approval_and_confirms_decider_classes() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    // The memory engine keeps no column catalog of a Postgres database (its schema is `main`):
    // the decider's classes are checked on the data cluster.
    an_approved_agent_publish_runs_the_migrations(&w, live, false).await;
}

/// The approval plan and the locked batch both read the current classes of the live target.
async fn live_publish_checks_secret_classes(w: &World) {
    use crate::databases::classes::LiveColumn;
    use crate::databases::migrations::{PublishAuth, PublishMigration, PublishOf};
    use crate::databases::query::agent_statements::HINT_SECRET_REACH;

    let live = w.database(w.data, "Labels").await;
    let app = w.app(w.data, "Labels app").await;
    let agent = w.agent(Role::Edit).await;
    let up = "create table totals as select 1 as total";
    let name = "0001_totals";
    let preview = w
        .run(
            &agent,
            app,
            &yaml("db", live, "edit"),
            &[("0001_totals.sql", up)],
            None,
        )
        .await;
    assert_eq!(
        preview.state,
        DeploymentState::Ready,
        "{:?}",
        preview.stages
    );
    let databases = &w.s.databases;
    let deps = databases.deps();
    let version = deps
        .typed
        .get(w.team.id, live)
        .await
        .unwrap()
        .unwrap()
        .desired_version;
    // The test changes the live catalog metadata after the preview is ready.
    let column = LiveColumn {
        column: ruum_dbengine::ColumnRef {
            schema: "public".into(),
            table: "labels".into(),
            column: "title".into(),
        },
        data_type: "text".into(),
        identity: None,
        parents: vec![],
        view: false,
    };
    deps.columns
        .sync(w.team.id, live, std::slice::from_ref(&column), crate::now())
        .await
        .unwrap();
    deps.columns
        .confirm(&w.a(), live, &[(column.column, DataClass::Secret)], version)
        .await
        .unwrap();

    let err =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                preview.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, hint, details) = refusal(&err);
    assert_eq!(
        (status, code.as_str(), hint.as_deref()),
        (403, "class_read_required", Some(HINT_SECRET_REACH))
    );
    assert_eq!(details["migration"], name);
    let apps = &w.s.apps;
    let dep = apps
        .deps
        .store
        .get_deployment(w.team.id, app, preview.id)
        .await
        .unwrap()
        .unwrap();
    let manifest = dep.manifest.as_ref().unwrap();
    let resolved = apps
        .check_publish_bindings(&agent, app, dep.id, manifest)
        .await
        .unwrap();
    let planned = apps
        .deployment_migrations(
            w.team.id,
            &dep,
            manifest,
            super::preview_migrations::ArchiveUse::Publish,
        )
        .await
        .unwrap();
    use crate::apps::approvals::{ApprovedDatabase, ApprovedMigration, ApprovedMigrations};
    let approved = ApprovedMigrations {
        approval_id: Some(Uuid::now_v7()),
        decided_by: w.alice,
        databases: vec![ApprovedDatabase {
            database_id: live,
            classes: Vec::new(),
            migrations: vec![ApprovedMigration {
                binding: "db".into(),
                name: name.into(),
            }],
        }],
    };
    let err = apps
        .preflight_live_migrations(&agent, &resolved, &planned, Some(&approved))
        .await
        .unwrap_err();
    assert_eq!(refusal(&err).1, "class_read_required");
    apps.preflight_live_migrations(&w.a(), &resolved, &planned, None)
        .await
        .unwrap();
    let db = deps.store.get(w.team.id, live).await.unwrap().unwrap();
    let batch = [PublishMigration {
        name: name.into(),
        up: up.into(),
        data_classes: Default::default(),
    }];
    let allowed = [name.to_string()].into_iter().collect();
    let err = databases
        .run_publish_batch(
            &agent,
            &db,
            &batch,
            false,
            false,
            None,
            PublishAuth {
                allowed_new: &allowed,
                require_manage: false,
                guard: None,
            },
            PublishOf {
                app_id: app,
                deployment_id: preview.id,
            },
            std::time::Instant::now() + Duration::from_secs(60),
        )
        .await
        .unwrap_err();
    assert_eq!(refusal(&err.error).1, "class_read_required");
    assert!(w.migrations(live).await.is_empty());
    assert!(w.tables(live).await.is_empty());

    let blocked = w
        .run(
            &agent,
            app,
            &yaml("db", live, "edit"),
            &[("0001_totals.sql", up)],
            None,
        )
        .await;
    let error = &stage(&blocked, "migrations")["error"];
    assert_eq!(error["code"], "class_read_required");
    assert_eq!(error["hint"], HINT_SECRET_REACH);
    assert_eq!(error["details"]["migration"], name);
}

#[tokio::test]
async fn live_publish_checks_secret_classes_in_memory() {
    live_publish_checks_secret_classes(&world().await).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn live_publish_checks_secret_classes_in_postgres(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        let services = crate::nodes::copy_limits_tests::pg_services(pool.clone());
        let w = world_on((services, crate::apps::AppParts::postgres(pool)), false).await;
        live_publish_checks_secret_classes(&w).await;
    })
    .await;
}

/// An agent's publish with migrations: the approval lists them, the publish with the approval
/// runs them as covered by it (`approval_id` on `database.migration_applied`), and with
/// `columns` the decider's class of `plants.name` is confirmed as the decider's. Returns the
/// branch of the preview.
async fn an_approved_agent_publish_runs_the_migrations(
    w: &World,
    live: NodeId,
    columns: bool,
) -> NodeId {
    let app = w.app(w.data, "Agent shop app").await;
    let y = yaml("db", live, "edit");
    let agent = w.agent(Role::Edit).await;
    let d = w
        .run(&agent, app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);

    let Published::ApprovalRequired(body) =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected approval_required");
    };
    let ap = &body["approval"];
    let ap_id: Uuid = serde_json::from_value(ap["id"].clone()).unwrap();
    assert_eq!(
        ap["changes"]["migrations"],
        json!([{
            "binding": "db",
            "database_id": live,
            "name": "0001_plants",
            "status": "pending",
        }])
    );
    assert!(
        ap["changes"]["unconfirmed_columns"].as_u64().unwrap_or(0) >= 2,
        "{}",
        ap["changes"]
    );

    let decide_req: crate::apps::approvals::DecideAppApproval = serde_json::from_value(json!({
        "decision": "approve",
        "review_rules": crate::apps::approvals::REVIEW_RULES,
        "classes": [
            {
                "database_id": live,
                "schema": "public",
                "table": "plants",
                "column": "name",
                "class": "secret",
            }
        ]
    }))
    .unwrap();
    w.s.apps
        .decide_approval(&w.s, &w.a(), app, ap_id, decide_req, "https://ruum.test")
        .await
        .unwrap();

    let Published::Live(live_dep) =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                d.id,
                PublishDeployment {
                    approval_id: Some(ap_id),
                    ..Default::default()
                },
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live deployment after approval");
    };
    assert_eq!(
        live_dep.migrations,
        vec![json!({
            "binding": "db",
            "database_id": live,
            "name": "0001_plants",
            "status": "applied",
        })]
    );
    assert_eq!(w.tables(live).await, ["plants"]);
    let db_events =
        w.s.journal
            .node_entries(
                &w.a(),
                live,
                i64::MAX,
                &[EventType::DatabaseMigrationApplied],
                10,
            )
            .await
            .unwrap();
    assert_eq!(db_events[0].data["approval_id"], json!(ap_id));
    assert_eq!(db_events[0].actor, agent.actor);
    assert_eq!(
        w.deployed_events(app).await[0].data["approval_id"],
        json!(ap_id)
    );
    if columns {
        let name_col = w.column(live, "plants", "name").await;
        let conf = name_col.confirmed.expect("decider confirmed column class");
        assert_eq!(conf.class, DataClass::Secret);
        assert_eq!(conf.by, w.alice);
        // The agent's own class of `id` stays a suggestion.
        assert!(w.column(live, "plants", "id").await.confirmed.is_none());
    }
    w.branch_of(d.id, "db").await
}

/// DATABASES-1 on the memory engine: the answer that lists the columns, and that nothing runs
/// before each has a class. The classes themselves are checked on the data cluster.
#[tokio::test]
async fn a_persons_publish_asks_for_the_class_of_each_new_column() {
    let w = world().await;
    let live = w.database(w.data, "Signups").await;
    a_persons_publish_confirms_only_the_classes_they_choose(&w, live, false).await;
}

/// DATABASES-1: a person publishes an agent's preview. The classes in the headers are the
/// agent's: without `classes` they stay suggestions, with an incomplete list nothing runs and the
/// answer names the columns, and with a class for each the person's own choice is confirmed.
/// Returns the branches of the previews.
async fn a_persons_publish_confirms_only_the_classes_they_choose(
    w: &World,
    live: NodeId,
    columns: bool,
) -> Vec<NodeId> {
    let app = w.app(w.data, "Signup app").await;
    let y = yaml("db", live, "edit");
    let agent = w.agent(Role::Edit).await;
    let publish = |dep: Uuid, classes: Option<Value>| async move {
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                dep,
                PublishDeployment {
                    classes: classes.map(|c| serde_json::from_value(c).unwrap()),
                    ..Default::default()
                },
                "https://ruum.test",
            )
            .await
    };
    let class = |table: &str, column: &str, class: &str| {
        json!({ "database_id": live, "schema": "public", "table": table, "column": column,
            "class": class })
    };
    let d1 = w
        .run(&agent, app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    assert_eq!(d1.state, DeploymentState::Ready, "{:?}", d1.stages);
    // Not every column has a class: nothing runs, and the answer lists them all.
    for some in [json!([]), json!([class("plants", "id", "normal")])] {
        let e = publish(d1.id, Some(some)).await.unwrap_err();
        let (status, _, hint, details) = refusal(&e);
        assert_eq!((status, hint.as_deref()), (409, Some("classes_needed")));
        let listed = details["planned_columns"].as_array().unwrap();
        assert_eq!(listed.len(), 2, "{details}");
        assert_eq!(listed[1]["column"], "name");
        assert_eq!(listed[1]["suggested_class"], "normal");
    }
    // A class for a column that the publish does not make.
    let e = publish(d1.id, Some(json!([class("plants", "email", "normal")])))
        .await
        .unwrap_err();
    assert_eq!(refusal(&e).0, 422);
    assert!(w.tables(live).await.is_empty(), "a refused publish ran");
    // Without `classes` (an older client): it goes live, and nothing is confirmed.
    assert!(matches!(
        publish(d1.id, None).await.unwrap(),
        Published::Live(_)
    ));
    assert_eq!(w.tables(live).await, ["plants"]);
    if columns {
        let name = w.column(live, "plants", "name").await;
        assert!(
            name.confirmed.is_none(),
            "the publisher confirmed the agent's class"
        );
        assert_eq!(name.suggestion.map(|s| s.class), Some(DataClass::Normal));
    }
    // With a class for each: the person's choice, not the header's.
    let notes = "-- ruum:classes public.notes.body=normal\n\
                 create table notes (id integer primary key, body text)\n";
    let d2 = w
        .run(
            &agent,
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_notes.sql", notes)],
            None,
        )
        .await;
    assert_eq!(d2.state, DeploymentState::Ready, "{:?}", d2.stages);
    let chosen = json!([
        class("notes", "id", "normal"),
        class("notes", "body", "secret")
    ]);
    assert!(matches!(
        publish(d2.id, Some(chosen)).await.unwrap(),
        Published::Live(_)
    ));
    assert_eq!(w.tables(live).await, ["notes", "plants"]);
    if columns {
        let body = w.column(live, "notes", "body").await.confirmed.unwrap();
        assert_eq!((body.class, body.by), (DataClass::Secret, w.alice));
        // A column of an earlier publish is not touched.
        assert!(w.column(live, "plants", "name").await.confirmed.is_none());
    }
    let mut branches = vec![
        w.branch_of(d1.id, "db").await,
        w.branch_of(d2.id, "db").await,
    ];
    if columns {
        // A rename of the secret column: the answer says the class that it has now (T-595).
        let files = [
            ("0001_plants.sql", PLANTS),
            ("0002_notes.sql", notes),
            (
                "0003_label.sql",
                "alter table notes rename column body to label",
            ),
        ];
        let d3 = w.run(&w.a(), app, &y, &files, None).await;
        assert_eq!(d3.state, DeploymentState::Ready, "{:?}", d3.stages);
        let e = publish(d3.id, Some(json!([]))).await.unwrap_err();
        let (_, _, hint, details) = refusal(&e);
        assert_eq!(hint.as_deref(), Some("classes_needed"));
        let listed = &details["planned_columns"][0];
        assert_eq!(
            (&listed["column"], &listed["current_class"]),
            (&json!("label"), &json!("secret"))
        );
        branches.push(w.branch_of(d3.id, "db").await);
    }
    branches
}

/// Rolling back to an earlier live deployment across a release that ran migrations requires
/// `force: true`, and keeps the live database intact.
#[tokio::test]
async fn rollback_across_migration_requires_force() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let v1_preview = w.run(&w.a(), app, "runtime: static\n", &[], None).await;
    let Published::Live(v1_live) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                v1_preview.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected v1 live");
    };
    let v2_preview = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    w.s.apps
        .publish_deployment(
            &w.a(),
            app,
            v2_preview.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap();

    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                v1_live.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, _, details) = refusal(&err);
    assert_eq!((status, code.as_str()), (409, "conflict"), "{err:?}");
    assert_eq!(details["force_required"], true);

    let Published::Live(rolled_back) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                v1_live.id,
                PublishDeployment {
                    force: true,
                    ..Default::default()
                },
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected forced rollback");
    };
    assert_eq!(rolled_back.state, DeploymentState::Live);
    assert_eq!(w.tables(live).await, ["plants"]);
}

/// Review W-3a-m 6: `restoreVersion` has no `force`, so a restore of a version older than a
/// release that ran migrations is always refused (`409`, hint `force_rollback`).
#[tokio::test]
async fn restore_version_across_a_migration_is_refused() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let v1_preview = w.run(&w.a(), app, "runtime: static\n", &[], None).await;
    let Published::Live(v1_live) =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                v1_preview.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected v1 live");
    };
    let v2_preview = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    w.s.apps
        .publish_deployment(
            &w.a(),
            app,
            v2_preview.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    let version = v1_live.version_id.expect("a live deployment has a version");
    let e =
        w.s.apps
            .restore_version(&w.a(), app, version)
            .await
            .unwrap_err();
    let (status, _, hint, details) = refusal(&e);
    assert_eq!(
        (status, hint.as_deref()),
        (409, Some("force_rollback")),
        "{e:?}"
    );
    assert_eq!(details["force_required"], true);
    assert_eq!(w.tables(live).await, ["plants"]);
}

/// Review W-3a-m 1, Kimi 7: an agent's approval is bound to `force`. A rollback across a
/// release that ran migrations is refused without `force`; with it the approval shows
/// `changes.force: true`, and its use without `force` is refused. An approval asked for a
/// rollback that crossed no such release is refused when a release with migrations came in
/// between and the agent now sends `force` (the person approved a different risk).
#[tokio::test]
async fn an_agents_rollback_approval_is_bound_to_force() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let agent = w.agent(Role::Edit).await;
    let publish = |c: Context, dep: Uuid, approval_id: Option<Uuid>, force: bool| {
        let s = w.s.apps.clone();
        async move {
            s.publish_deployment(
                &c,
                app,
                dep,
                PublishDeployment {
                    approval_id,
                    force,
                    classes: None,
                    summary_hash: None,
                },
                "https://ruum.test",
            )
            .await
        }
    };
    let live_of = |p: crate::error::Result<Published>| match p.unwrap() {
        Published::Live(d) => *d,
        Published::ApprovalRequired(b) => panic!("expected live: {b}"),
    };
    let approval_of = |p: crate::error::Result<Published>| match p.unwrap() {
        Published::ApprovalRequired(b) => b["approval"].clone(),
        Published::Live(_) => panic!("expected an approval request"),
    };
    let v1 = w.run(&w.a(), app, "runtime: static\n", &[], None).await;
    let v1_live = live_of(publish(w.a(), v1.id, None, false).await);
    let v2 = w.run(&w.a(), app, "runtime: static\n", &[], None).await;
    live_of(publish(w.a(), v2.id, None, false).await);

    // Asked while nothing crossed: no `force` in the changes.
    let early = approval_of(publish(agent.clone(), v1_live.id, None, true).await);
    assert!(early["changes"].get("force").is_none(), "{early}");
    let early_id: Uuid = serde_json::from_value(early["id"].clone()).unwrap();
    w.s.apps
        .decide_approval(
            &w.s,
            &w.a(),
            app,
            early_id,
            serde_json::from_value(json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES })).unwrap(),
            "https://ruum.test",
        )
        .await
        .unwrap();

    // A release that runs a migration comes in between.
    let v3 = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    live_of(publish(w.a(), v3.id, None, false).await);
    let e = publish(agent.clone(), v1_live.id, Some(early_id), true)
        .await
        .unwrap_err();
    let (status, _, hint, _) = refusal(&e);
    assert_eq!(
        (status, hint.as_deref()),
        (409, Some("approval_stale")),
        "{e:?}"
    );

    // Without force: refused before any approval.
    let e = publish(agent.clone(), v1_live.id, None, false)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e).2.as_deref(), Some("force_rollback"));
    // With force: the approval shows it.
    let forced = approval_of(publish(agent.clone(), v1_live.id, None, true).await);
    assert_eq!(forced["changes"]["force"], true, "{forced}");
    assert_eq!(
        forced["changes"]["force_across"],
        json!([{ "deployment_id": rolled_from(&w, app).await, "database_id": live, "name": "0001_plants" }]),
        "{forced}"
    );
    let forced_id: Uuid = serde_json::from_value(forced["id"].clone()).unwrap();
    w.s.apps
        .decide_approval(
            &w.s,
            &w.a(),
            app,
            forced_id,
            serde_json::from_value(json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES })).unwrap(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    // Its use without force is refused; with force it goes live and the database stays.
    let e = publish(agent.clone(), v1_live.id, Some(forced_id), false)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e).2.as_deref(), Some("force_rollback"));
    let rolled = live_of(publish(agent.clone(), v1_live.id, Some(forced_id), true).await);
    assert_eq!(rolled.state, DeploymentState::Live);
    assert_eq!(w.tables(live).await, ["plants"]);

    // A forced approval covers the barrier it showed: a release with another migration that
    // comes in between makes it stale (Kimi W-3a-m re-check, 7).
    let barrier = approval_of(publish(agent.clone(), v1_live.id, None, true).await);
    let barrier_id: Uuid = serde_json::from_value(barrier["id"].clone()).unwrap();
    w.s.apps
        .decide_approval(
            &w.s,
            &w.a(),
            app,
            barrier_id,
            serde_json::from_value(json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES })).unwrap(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    let v4 = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            None,
        )
        .await;
    live_of(publish(w.a(), v4.id, None, false).await);
    let e = publish(agent.clone(), v1_live.id, Some(barrier_id), true)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e).2.as_deref(), Some("approval_stale"), "{e:?}");
}

/// The live release of `app` that ran `0001_plants` (the newest live deployment with an
/// `applied` run).
async fn rolled_from(w: &World, app: NodeId) -> Uuid {
    w.s.apps
        .store()
        .list_deployments(
            w.team.id,
            app,
            Some(crate::apps::store::Environment::Live),
            PageRequest {
                cursor: None,
                limit: Some(100),
            },
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|d| {
            d.migrations
                .as_array()
                .is_some_and(|m| m.iter().any(|r| r["status"] == "applied"))
        })
        .unwrap()
        .id
}

/// An agent's preview runs the migrations as the agent (its user's right intersected with its
/// scope): the rows name the agent pair, the header's classes are suggestions only, the meter
/// is charged to the agent pair, and the catalog-text rule of D-2 applies (a person with
/// manage passes it and the engine runs the statement).
#[tokio::test]
async fn an_agents_preview_runs_them_as_the_agent() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let agent = w.agent(Role::Edit).await;
    let d = w
        .run(
            &agent,
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let branch = w.branch_of(d.id, "db").await;
    let rows = w.migrations(branch).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor, agent.actor);
    // The classes of an agent's header are suggestions: see the data cluster test.
    assert_eq!(w.meter(app, agent.actor), 1);
    assert_eq!(w.meter(app, w.a().actor), 0);
    assert!(w.tables(live).await.is_empty());
    // The catalog-text rule: refused for the agent before the engine...
    let reads = "create table copy as select prosrc from pg_proc\n";
    let refused = w
        .run(
            &agent,
            app,
            &yaml("db", live, "edit"),
            &[("0001_copy.sql", reads)],
            None,
        )
        .await;
    assert_eq!(refused.state, DeploymentState::Failed);
    let s = stage(&refused, "migrations");
    assert_eq!(s["error"]["code"], "statement_not_allowed", "{s}");
    assert_eq!(s["error"]["hint"], "catalog_text_needs_manage", "{s}");
    assert_eq!(w.meter(app, agent.actor), 1, "nothing reached the engine");
    // ...and not for Alice (manage): the memory engine has no pg_proc, so the engine fails it.
    let person = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_copy.sql", reads)],
            None,
        )
        .await;
    assert_eq!(person.state, DeploymentState::Failed);
    assert_eq!(
        stage(&person, "migrations")["error"]["code"],
        "migration_failed"
    );
}

/// The statement rules of `applyDatabaseMigration` hold for preview migrations too.
#[tokio::test]
async fn refused_statements_fail_the_stage() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[
                ("0001_plants.sql", PLANTS),
                ("0002_tx.sql", "commit;\ncreate table x (id int)\n"),
            ],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Failed);
    let s = stage(&d, "migrations");
    assert_eq!(s["error"]["code"], "statement_not_allowed", "{s}");
    assert_eq!(s["error"]["details"]["migration"], "0002_tx");
    let branch = w.branch_of(d.id, "db").await;
    assert_eq!(w.tables(branch).await, ["plants"]);
    assert_eq!(
        w.migrations(branch).await.len(),
        1,
        "a refused migration writes no row"
    );
}

#[test]
fn planned_migrations_keep_name_order_and_classes() {
    let unpacked = crate::apps::archive::Unpacked {
        entries: [
            ("app.yaml", "x"),
            ("db/0002_b.sql", BEDS),
            ("db/0001_a.sql", PLANTS),
            ("db/deeper/0003_c.sql", BEDS),
            ("db/README.md", "x"),
        ]
        .into_iter()
        .map(|(n, d)| crate::apps::archive::Entry {
            name: n.into(),
            data: bytes::Bytes::copy_from_slice(d.as_bytes()),
        })
        .collect(),
    };
    let manifest = json!({
        "runtime": "static",
        "bindings": { "main": { "node": "../db", "role": "edit" } },
        "migrations": { "main": "./db/" },
    });
    let planned = super::preview_migrations::planned(&unpacked, &manifest).unwrap();
    let got: Vec<(&str, &str)> = planned
        .iter()
        .map(|m| (m.name.as_str(), m.file.as_str()))
        .collect();
    assert_eq!(
        got,
        [("0001_a", "db/0001_a.sql"), ("0002_b", "db/0002_b.sql")]
    );
    let first: &PlannedMigration = &planned[0];
    assert_eq!(first.binding, "main");
    assert_eq!(
        first.classes.get("public.plants.name"),
        Some(&DataClass::Normal)
    );
    assert_eq!(first.classes.len(), 2);
}

// ------------------------------------------------------------------ the data cluster

/// The Postgres engine of the data cluster, or `None` (skipped; never in CI or with
/// `RUUM_DBENGINE_REQUIRE_POSTGRES`).
async fn pg_engine() -> Option<Arc<dyn ruum_dbengine::DatabaseEngine>> {
    let required = std::env::var_os("CI").is_some()
        || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some();
    let Some(mut config) = ruum_dbengine::postgres::PostgresConfig::from_env() else {
        assert!(
            !required,
            "RUUM_DBHOST_URL is not set: this test needs the data cluster"
        );
        eprintln!("skipped: RUUM_DBHOST_URL is not set");
        return None;
    };
    config.app_connection_budget = Some(1_000_000);
    match ruum_dbengine::postgres::PostgresEngine::connect(config).await {
        Ok(e) => Some(Arc::new(e)),
        Err(e) => {
            assert!(!required, "the data cluster: {e}");
            eprintln!("skipped: the data cluster does not answer: {e}");
            None
        }
    }
}

/// Services whose Postgres databases live on the data cluster of `engine`.
fn pg_services(
    engine: Arc<dyn ruum_dbengine::DatabaseEngine>,
) -> (Services, crate::apps::AppParts) {
    let (mut s, apps) = memory();
    use_engine(&mut s, engine);
    (s, apps)
}

/// Puts the Postgres databases of `s` on the data cluster of `engine`.
fn use_engine(s: &mut Services, engine: Arc<dyn ruum_dbengine::DatabaseEngine>) {
    use crate::databases::{DatabaseParts, Engines};
    let parts = DatabaseParts {
        engines: Engines {
            postgres: Some(engine),
            sqlite: None,
        },
        keys: s.tenant_keys.clone(),
        store: s.databases.deps().store.clone(),
        typed: s.databases.deps().typed.clone(),
        columns: s.databases.deps().columns.clone(),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: s.databases.deps().grants.clone(),
        queries: s.databases.deps().queries.log.clone(),
    };
    crate::databases::install(s, parts).unwrap();
}

async fn pg_drop(w: &World, nodes: &[NodeId]) {
    for n in nodes {
        if let Some(row) = w.s.databases.deps().store.get(w.team.id, *n).await.unwrap() {
            let engine = w.s.database_engines.get(row.engine).unwrap().clone();
            let _ = engine.drop_database(&row.database_ref()).await;
        }
    }
}

/// On the data cluster: two Postgres migrations on the preview's masked branch, the live
/// catalog untouched; a failing third one rolls back and leaves the branch as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_migrations_on_the_data_cluster() {
    let Some(engine) = pg_engine().await else {
        return;
    };
    let w = world_on(pg_services(engine), false).await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let plants = "-- ruum:classes public.plants.id=normal public.plants.name=personal\n\
                  create table plants (id bigint generated always as identity primary key, \
                  name text not null, created_at timestamptz not null default now())";
    let beds = "create table beds (id bigint primary key, plant bigint references plants (id));\n\
                create index beds_plant on beds (plant)";
    let y = yaml("db", live, "edit");
    let d = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", plants), ("0002_beds.sql", beds)],
            Some("pg"),
        )
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let branch = w.branch_of(d.id, "db").await;
    assert_eq!(w.tables(branch).await, ["beds", "plants"]);
    assert!(
        w.tables(live).await.is_empty(),
        "the live catalog is untouched"
    );
    assert!(w.migrations(live).await.is_empty());
    // The header's classes: confirmed for Alice (manage on the branch).
    let name = w.column(branch, "plants", "name").await;
    assert_eq!(
        name.confirmed.map(|c| (c.class, c.by)),
        Some((DataClass::Personal, w.alice))
    );
    assert!(
        w.column(branch, "plants", "created_at")
            .await
            .confirmed
            .is_none()
    );
    // An agent's preview (no draft: a branch of its own): its header's classes are
    // suggestions, and the rows name the agent pair.
    let agent = w.agent(Role::Edit).await;
    let by_agent = w
        .run(&agent, app, &y, &[("0001_plants.sql", plants)], None)
        .await;
    assert_eq!(
        by_agent.state,
        DeploymentState::Ready,
        "{:?}",
        by_agent.stages
    );
    let agent_branch = w.branch_of(by_agent.id, "db").await;
    assert_eq!(w.migrations(agent_branch).await[0].actor, agent.actor);
    let name = w.column(agent_branch, "plants", "name").await;
    assert!(name.confirmed.is_none(), "an agent confirms no class");
    assert_eq!(
        name.suggestion.map(|s| (s.class, s.by)),
        Some((DataClass::Personal, agent.actor))
    );
    // A failing third migration on the same branch (the same draft).
    let bad = "alter table beds add column size integer;\nalter table nowhere add column x int";
    let failed = w
        .run(
            &w.a(),
            app,
            &y,
            &[
                ("0001_plants.sql", plants),
                ("0002_beds.sql", beds),
                ("0003_bad.sql", bad),
            ],
            Some("pg"),
        )
        .await;
    assert_eq!(failed.state, DeploymentState::Failed);
    let s = stage(&failed, "migrations");
    assert_eq!(s["error"]["code"], "migration_failed", "{s}");
    assert_eq!(s["error"]["details"]["sqlstate"], "42P01", "{s}");
    // D-2's sanitized text (decision 0004-8: object names, no DETAIL or value).
    assert!(
        s["message"]
            .as_str()
            .unwrap()
            .starts_with("migration 0003_bad: ")
    );
    assert_eq!(w.branch_of(failed.id, "db").await, branch);
    let catalog = {
        let row =
            w.s.databases
                .deps()
                .store
                .get(w.team.id, branch)
                .await
                .unwrap()
                .unwrap();
        let engine = w.s.database_engines.get(row.engine).unwrap().clone();
        engine.catalog(&row.database_ref()).await.unwrap()
    };
    let beds_cols: Vec<String> = catalog
        .tables
        .iter()
        .find(|t| t.name == "beds")
        .unwrap()
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect();
    assert!(
        !beds_cols.contains(&"size".to_string()),
        "rolled back: {beds_cols:?}"
    );
    assert!(w.tables(live).await.is_empty());
    pg_drop(&w, &[branch, agent_branch, live]).await;
}

/// The gallery template "web app + Postgres + sign-in" (gallery/web-app-postgres/app, as in the
/// repository): its node22 app with the binding `db` to `../app-db` and the migration
/// `migrations/0001_init.sql` reaches a ready preview, with the table on the preview's branch
/// and not on the live database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gallery_postgres_app_reaches_a_ready_preview() {
    let Some(engine) = pg_engine().await else {
        return;
    };
    const DIR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../gallery/web-app-postgres/app"
    );
    let w = world_on(pg_services(engine), true).await;
    let project = make(&w.s, &w.a(), w.data, "Notes", NodeKind::Folder).await;
    let live = w.database(project, "app-db").await;
    let app = w.app(project, "app").await;
    let names = [
        "app.yaml",
        "server.js",
        "package.json",
        "telemetry-privacy.yaml",
        "migrations/0001_init.sql",
    ];
    let files: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|n| (*n, std::fs::read(format!("{DIR}/{n}")).unwrap()))
        .collect();
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    let d = w.deploy_files(&w.a(), app, &refs, None).await.unwrap();
    let d = w.settled(&w.a(), app, d.id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    assert_eq!(stage(&d, "migrations")["state"], "done");
    let branch = w.branch_of(d.id, "db").await;
    assert_eq!(w.tables(branch).await, ["notes"]);
    assert!(w.tables(live).await.is_empty());
    let rows = w.migrations(branch).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "0001_init");
    let title = w.column(branch, "notes", "title").await;
    assert_eq!(title.confirmed.map(|c| c.class), Some(DataClass::Personal));
    pg_drop(&w, &[branch, live]).await;
}

/// Backlog D2-7: the live deployment names what a migration took from `PUBLIC` on the live database,
/// and only for the migration that did it. Returns the branch of the preview.
async fn a_publish_names_what_it_took_from_public(w: &World, live: NodeId) -> NodeId {
    let app = w.app(w.data, "Counted shop app").await;
    let total = "create function total() returns integer language sql security definer \
                 set search_path = public as $$ select count(*)::integer from plants $$";
    let files = [("0001_plants.sql", PLANTS), ("0002_total.sql", total)];
    let d = w
        .run(&w.a(), app, &yaml("db", live, "edit"), &files, None)
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let published =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap();
    let Published::Live(done) = published else {
        panic!("expected live deployment");
    };
    assert_eq!(
        done.migrations,
        vec![
            json!({ "binding": "db", "database_id": live, "name": "0001_plants", "status": "applied" }),
            json!({ "binding": "db", "database_id": live, "name": "0002_total", "status": "applied",
                    "closed_to_public": ["routine public.total()"] }),
        ]
    );
    w.branch_of(d.id, "db").await
}

/// Real `PostgresEngine` data-cluster test for publishing migrations live: applies migrations,
/// fails on a subsequent publish's second migration and restores the live DB in place (`rolled_back`
/// + column drop + lens rebuild), and then fixes and republishes cleanly.
/// Card W-3a-m on the data cluster: a failed second migration at publish leaves the live
/// database as it was (restored from the restore point of the publish), the fixed publish runs
/// the rest, and a rerun runs nothing (see [`a_failed_publish_leaves_live_as_it_was`]).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_publish_migrations_and_rollback_on_the_data_cluster() {
    let Some(engine) = pg_engine().await else {
        return;
    };
    let w = world_on(pg_services(engine), false).await;
    let live = w.database(w.data, "Shop").await;
    let mut made = a_failed_publish_leaves_live_as_it_was(&w, live).await;
    let agents_db = w.database(w.data, "Agent shop").await;
    made.push(an_approved_agent_publish_runs_the_migrations(&w, agents_db, true).await);
    let signups = w.database(w.data, "Signups").await;
    made.extend(a_persons_publish_confirms_only_the_classes_they_choose(&w, signups, true).await);
    let counted = w.database(w.data, "Counted shop").await;
    made.push(a_publish_names_what_it_took_from_public(&w, counted).await);
    made.extend([live, agents_db, signups, counted]);
    // Last: its hook refuses every later release of this world.
    let hooked = w.database(w.data, "Hooked shop").await;
    made.extend(a_failure_after_the_migrations_restores_live(&w, hooked).await);
    made.push(hooked);
    pg_drop(&w, &made).await;
}

// ------------------------------------------------------------------ limits (review of W-2d)

/// Card W-3a-m: the time budget holds at publish too, checked before each migration: past it
/// the publish fails (`504 statement_timeout`, hint `migrations_too_slow`), nothing runs on live
/// and the live deployment does not change; with the default budget the same preview publishes.
#[tokio::test]
async fn a_publish_past_its_budget_runs_no_migration() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    super::preview_migrations::TEST_BUDGETS
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert(app, Duration::ZERO);
    let e =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, hint, details) = refusal(&e);
    assert_eq!(
        (status, code.as_str(), hint.as_deref()),
        (504, "statement_timeout", Some("migrations_too_slow")),
        "{e:?}"
    );
    assert_eq!(details["migration"], "0001_plants");
    assert!(w.tables(live).await.is_empty(), "nothing ran on live");
    assert!(w.migrations(live).await.is_empty());
    assert_eq!(
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id,
        None
    );
    // Positive control: the default budget.
    super::preview_migrations::TEST_BUDGETS
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .remove(&app);
    let published =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap();
    assert!(matches!(published, Published::Live(_)));
    assert_eq!(w.tables(live).await, ["beds", "plants"]);
}

/// The migrations of one deployment have a time budget, checked before each migration: past
/// it the stage fails (`504 statement_timeout`, hint `migrations_too_slow`) and the rest does
/// not run (Kimi review of W-2d, 1).
#[tokio::test]
async fn migrations_past_their_budget_stop_the_stage() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    super::preview_migrations::TEST_BUDGETS
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert(app, Duration::ZERO);
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Failed);
    let s = stage(&d, "migrations");
    assert_eq!(s["error"]["code"], "statement_timeout", "{s}");
    assert_eq!(s["error"]["hint"], "migrations_too_slow");
    assert_eq!(s["error"]["details"]["migration"], "0001_plants");
    let branch = w.branch_of(d.id, "db").await;
    assert!(w.tables(branch).await.is_empty(), "nothing ran");
    assert_eq!(w.meter(app, w.a().actor), 0);
    // Positive control: another app with the default budget runs it.
    let other = w.app(w.data, "Other app").await;
    let ok = w
        .run(
            &w.a(),
            other,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    assert_eq!(ok.state, DeploymentState::Ready, "{:?}", ok.stages);
}

/// A branch in the trash runs no migration: a preview of the same draft after its branch went
/// to the trash fails, and the trashed branch keeps its tables (Kimi review of W-2d, 2).
#[tokio::test]
async fn a_trashed_branch_runs_no_migration() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let y = yaml("db", live, "edit");
    let first = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS)],
            Some("feature"),
        )
        .await;
    assert_eq!(first.state, DeploymentState::Ready, "{:?}", first.stages);
    let branch = w.branch_of(first.id, "db").await;
    w.s.nodes.trash(&w.a(), branch, None).await.unwrap();
    let second = w
        .run(
            &w.a(),
            app,
            &y,
            &[("0001_plants.sql", PLANTS), ("0002_beds.sql", BEDS)],
            Some("feature"),
        )
        .await;
    if second.state == DeploymentState::Ready {
        // A new branch (the trashed one was not reused): the migrations ran there.
        assert_ne!(w.branch_of(second.id, "db").await, branch);
    } else {
        assert_eq!(second.state, DeploymentState::Failed, "{:?}", second.stages);
    }
    assert_eq!(
        w.tables(branch).await,
        ["plants"],
        "the trashed branch ran nothing"
    );
    assert_eq!(w.migrations(branch).await.len(), 1);
}

/// D-2's conflicts other than a changed migration keep their own code and hint (the database
/// does not serve); only a name applied with another text is `migration_changed`.
#[test]
fn a_conflict_of_the_database_is_not_a_changed_migration() {
    let m = PlannedMigration {
        binding: "db".into(),
        name: "0001_plants".into(),
        file: "migrations/0001_plants.sql".into(),
        up: PLANTS.into(),
        classes: Default::default(),
    };
    let e = Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the database does not serve",
        )
        .with_hint("try again later"),
    );
    let s = super::preview_migrations::run_failed(&m, &e);
    assert_eq!(s.reason, "migrations_failed");
    assert_eq!(s.hint.as_deref(), Some("try again later"));
    assert!(
        s.message.contains("the database does not serve"),
        "{}",
        s.message
    );
}

// ------------------------------------------------------------------ review fixes of W-2d

/// An archive of `(path, text)` entries.
fn unpacked(entries: &[(&str, &str)]) -> crate::apps::archive::Unpacked {
    crate::apps::archive::Unpacked {
        entries: entries
            .iter()
            .map(|(n, d)| crate::apps::archive::Entry {
                name: (*n).into(),
                data: bytes::Bytes::copy_from_slice(d.as_bytes()),
            })
            .collect(),
    }
}

/// A manifest whose bindings `names` (database bindings, role edit) all run the folder `db/`.
fn shared_folder_manifest(names: &[&str]) -> Value {
    let mut bindings = serde_json::Map::new();
    let mut migrations = serde_json::Map::new();
    for n in names {
        bindings.insert(
            (*n).into(),
            json!({ "node": format!("../{n}"), "role": "edit" }),
        );
        migrations.insert((*n).into(), json!("db/"));
    }
    json!({ "runtime": "static", "bindings": bindings, "migrations": migrations })
}

/// Bindings that name one folder share its texts: the planned SQL is never larger than the
/// archive; the count of migrations is checked before a folder's texts are copied (review of
/// W-2d, 1).
#[test]
fn bindings_that_share_a_folder_share_its_texts() {
    let archive = unpacked(&[("db/0001_a.sql", PLANTS), ("db/0002_b.sql", BEDS)]);
    let planned =
        super::preview_migrations::planned(&archive, &shared_folder_manifest(&["one", "two"]))
            .unwrap();
    let got: Vec<(&str, &str)> = planned
        .iter()
        .map(|m| (m.binding.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("one", "0001_a"),
            ("one", "0002_b"),
            ("two", "0001_a"),
            ("two", "0002_b")
        ]
    );
    assert!(Arc::ptr_eq(&planned[0].up, &planned[2].up), "one text");
    assert!(Arc::ptr_eq(&planned[0].classes, &planned[2].classes));
    assert_eq!(planned[2].classes.len(), 2);
    // 300 files named by two bindings: 600 migrations, refused with the pointer of the second.
    let files: Vec<(String, &str)> = (1..=300)
        .map(|i| (format!("db/{i:04}_t.sql"), BEDS))
        .collect();
    let refs: Vec<(&str, &str)> = files.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let archive = unpacked(&refs);
    let e = super::preview_migrations::planned(&archive, &shared_folder_manifest(&["one", "two"]))
        .unwrap_err();
    let (status, code, hint, _) = refusal(&e);
    assert_eq!((status, code.as_str()), (422, "validation_failed"));
    assert_eq!(hint.as_deref(), Some("/migrations/two"));
    // Positive control: one binding of the same folder.
    let planned =
        super::preview_migrations::planned(&archive, &shared_folder_manifest(&["one"])).unwrap();
    assert_eq!(planned.len(), 300);
}

/// The size limit of a file is in characters: a file of two-byte characters at the limit
/// passes (twice as many bytes), one character more is refused.
#[test]
fn the_size_limit_counts_characters_of_multibyte_text() {
    let max = super::preview_migrations::MAX_UP_CHARS;
    let at = "ä".repeat(max);
    assert_eq!(at.len(), 2 * max);
    let manifest = shared_folder_manifest(&["one"]);
    let planned =
        super::preview_migrations::planned(&unpacked(&[("db/0001_a.sql", &at)]), &manifest)
            .unwrap();
    assert_eq!(planned[0].up.chars().count(), max);
    let over = format!("{at}ä");
    let e = super::preview_migrations::planned(&unpacked(&[("db/0001_a.sql", &over)]), &manifest)
        .unwrap_err();
    let (status, _, _, details) = refusal(&e);
    assert_eq!(status, 422);
    assert_eq!(details["file"], "db/0001_a.sql");
}

/// Migration names follow the app contract's `AppMigrationRun.name`
/// (`^[0-9]{4}_[a-z0-9_]{1,80}$`): 80 characters after `NNNN_` pass, 81 are refused with the
/// file (review of W-2d, 3).
#[test]
fn migration_names_follow_the_app_contract() {
    let manifest = shared_folder_manifest(&["one"]);
    let ok = format!("db/0001_{}.sql", "a".repeat(80));
    let planned = super::preview_migrations::planned(&unpacked(&[(&ok, BEDS)]), &manifest).unwrap();
    assert_eq!(planned[0].name.len(), 85);
    let long = format!("db/0001_{}.sql", "a".repeat(81));
    let e = super::preview_migrations::planned(&unpacked(&[(&long, BEDS)]), &manifest).unwrap_err();
    let (status, code, hint, details) = refusal(&e);
    assert_eq!((status, code.as_str()), (422, "validation_failed"));
    assert_eq!(hint.as_deref(), Some("/migrations/one"));
    assert_eq!(details["file"], long);
    assert!(!super::preview_migrations::valid_name("0001_"));
    assert!(super::preview_migrations::valid_name("0001_a"));
}

/// D-2's answer for a name applied with the same text (a run that waited for the migration
/// lock while another applied it) is not a run of the engine, so it is not metered; the real
/// run is (review of W-2d, 4).
#[tokio::test]
async fn a_replay_of_d2_does_not_count_as_a_run() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let row =
        w.s.databases
            .deps()
            .store
            .get(w.team.id, live)
            .await
            .unwrap()
            .unwrap();
    let a = w.a();
    let run = || crate::databases::migrations::MigrationRun {
        ctx: &a,
        db: row.clone(),
        name: "0001_beds".into(),
        up: BEDS.into(),
        data_classes: Default::default(),
        author_confirms: true,
        engine_text: false,
        dry_run: false,
        approval: None,
        decided: None,
    };
    let first = w.s.databases.run_migration(run()).await.unwrap();
    assert!(super::preview_migrations::ran_the_engine(&first));
    let replay = w.s.databases.run_migration(run()).await.unwrap();
    assert!(!super::preview_migrations::ran_the_engine(&replay));
    assert_eq!(w.migrations(live).await.len(), 1, "one run");
}

/// More new migrations than [`super::preview_migrations::MAX_NEW_RUNS`]: the stage fails
/// before any runs (`quota_exceeded`, hint `too_many_migrations`), nothing is metered; at the
/// limit they run (Kimi fresh pass of W-2d, 2).
#[tokio::test]
async fn more_new_migrations_than_the_limit_run_none() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let max = super::preview_migrations::MAX_NEW_RUNS;
    let files: Vec<(String, String)> = (1..=max + 1)
        .map(|i| {
            (
                format!("{i:04}_t.sql"),
                format!("create table t{i} (id integer primary key)\n"),
            )
        })
        .collect();
    let all: Vec<(&str, &str)> = files
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_str()))
        .collect();
    let d = w
        .run(&w.a(), app, &yaml("db", live, "edit"), &all, None)
        .await;
    assert_eq!(d.state, DeploymentState::Failed);
    let s = stage(&d, "migrations");
    assert_eq!(s["error"]["code"], "quota_exceeded", "{s}");
    assert_eq!(s["error"]["hint"], "too_many_migrations");
    let branch = w.branch_of(d.id, "db").await;
    assert!(w.tables(branch).await.is_empty(), "nothing ran");
    assert!(w.migrations(branch).await.is_empty());
    assert_eq!(w.meter(app, w.a().actor), 0);
    // At the limit: all run.
    let d = w
        .run(&w.a(), app, &yaml("db", live, "edit"), &all[..max], None)
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    assert_eq!(w.meter(app, w.a().actor), max as i64);
}

/// A node22 app with migrations runs bindings, migrations, then build. After a failure the
/// stages that did not run are `skipped` and the ones that ran stay `done` (review of W-2d, 2).
#[tokio::test]
async fn node22_stages_after_a_failure_tell_what_ran() {
    let w = world_on(memory(), true).await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let y = format!(
        "runtime: node22\nstart: node server.js\nbindings:\n  db:\n    node: \"node:{live}\"\n    \
         role: edit\nmigrations:\n  db: migrations/\n"
    );
    let server: &[u8] =
        b"require('http').createServer((q, s) => s.end('hi')).listen(process.env.PORT)\n";
    let deploy = |sql: &'static str, js: &'static [u8]| {
        let y = y.clone();
        let w = &w;
        async move {
            let files: Vec<(&str, &[u8])> = vec![
                ("app.yaml", y.as_bytes()),
                ("server.js", js),
                ("migrations/0001_plants.sql", sql.as_bytes()),
            ];
            let d = w.deploy_files(&w.a(), app, &files, None).await.unwrap();
            w.settled(&w.a(), app, d.id).await
        }
    };
    // A failed migration: build did not run.
    let d = deploy(FAILS, server).await;
    assert_eq!(d.state, DeploymentState::Failed);
    assert_eq!(stage(&d, "bindings")["state"], "done");
    assert_eq!(stage(&d, "migrations")["state"], "failed");
    for s in ["build", "image", "start", "check"] {
        assert_eq!(stage(&d, s)["state"], "skipped", "{s}: {:?}", d.stages);
    }
    // A failed build after the migrations ran: they stay done.
    let d = deploy(PLANTS, b"// ruum-memory-builder:fail\n").await;
    assert_eq!(d.state, DeploymentState::Failed);
    assert_eq!(stage(&d, "build")["state"], "failed", "{:?}", d.stages);
    assert_eq!(stage(&d, "bindings")["state"], "done");
    assert_eq!(stage(&d, "migrations")["state"], "done", "{:?}", d.stages);
    for s in ["image", "start", "check"] {
        assert_eq!(stage(&d, s)["state"], "skipped", "{s}");
    }
    assert_eq!(w.tables(w.branch_of(d.id, "db").await).await, ["plants"]);
    // (A ready node22 preview with migrations: `the_gallery_postgres_app_reaches_a_ready_preview`;
    // the memory services make no environment for a database binding.)
}

/// The stage checks the deployer on the branch itself, whatever the stage `bindings` did:
/// an agent whose scope is `view`, a user without a right in the team and a context of another
/// tenant run nothing on the branch; the deployer of the preview runs it (Kimi fresh pass of
/// W-2d, 5).
#[tokio::test]
async fn the_stage_checks_the_deployer_on_the_branch_itself() {
    let w = world().await;
    let live = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    let d = w
        .run(
            &w.a(),
            app,
            &yaml("db", live, "edit"),
            &[("0001_plants.sql", PLANTS)],
            None,
        )
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let branch = w.branch_of(d.id, "db").await;
    let granted =
        w.s.apps
            .store()
            .list_bindings(
                w.team.id,
                &BindingQuery {
                    principal: Some(d.id),
                    limit: 500,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    let planned = vec![PlannedMigration {
        binding: "db".into(),
        name: "0002_beds".into(),
        file: "migrations/0002_beds.sql".into(),
        up: BEDS.into(),
        classes: Default::default(),
    }];
    let viewer = w.agent(Role::View).await;
    let e =
        w.s.apps
            .migrations_stage(&viewer, app, d.id, &planned, &granted)
            .await
            .unwrap_err();
    assert_eq!(e.hint.as_deref(), Some("binding_not_allowed"), "{e:?}");
    let bob = w.s.identity.upsert_from_login(&login("bob")).await.unwrap();
    w.s.apps
        .migrations_stage(&ctx(w.team.id, bob.id), app, d.id, &planned, &granted)
        .await
        .unwrap_err();
    let other =
        w.s.tenants
            .create_team(&Actor::user(w.alice), "Other club".into())
            .await
            .unwrap();
    let e =
        w.s.apps
            .migrations_stage(&ctx(other.id, w.alice), app, d.id, &planned, &granted)
            .await
            .unwrap_err();
    assert_eq!(e.reason, "migrations_failed", "{e:?}");
    assert_eq!(w.tables(branch).await, ["plants"], "nothing ran");
    assert_eq!(w.migrations(branch).await.len(), 1);
    assert_eq!(w.meter(app, viewer.actor), 0);
    // Positive control: the deployer of the preview.
    w.s.apps
        .migrations_stage(&w.a(), app, d.id, &planned, &granted)
        .await
        .unwrap();
    assert_eq!(w.tables(branch).await, ["beds", "plants"]);
    assert!(w.tables(live).await.is_empty());
}

// The database password of an app over sleep, a long run and a release (card DB-RENEW).
mod renewal;

/// Card PUBLISH-2: a release that was cut off after its migrations ran and before it went live
/// opens one issue of the app that names them; nothing is undone. Migrations that did not run and
/// a release that went live open none.
#[tokio::test]
async fn migrations_of_a_cut_release_open_one_issue() {
    use crate::apps::store::{NewReleaseRun, RunMigration};
    let w = world().await;
    let live_db = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    w.s.apps
        .set_cut_release_notice(Arc::new(super::runs::CutReleaseIssues::new(w.s.clone())));
    let store = w.s.apps.store();
    let issues = async || {
        w.s.issues
            .list(&w.s, &w.a(), Default::default())
            .await
            .unwrap()
            .items
    };
    let run = |deployment_id: Uuid| NewReleaseRun {
        trash_seq: 0,
        app_node_id: app,
        deployment_id,
        regrant_live: None,
        migrations: ["0001_plants", "0002_beds"]
            .map(|name| RunMigration {
                database_id: live_db,
                name: name.into(),
            })
            .into(),
        targets: Default::default(),
    };
    // Cut off before anything ran.
    store
        .begin_release_run(&w.a(), run(Uuid::now_v7()))
        .await
        .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert!(issues().await.is_empty());
    // Cut off after the first one.
    w.s.databases
        .apply_migration(
            &w.a(),
            live_db,
            crate::databases::migrations::ApplyMigration {
                name: "0001_plants".into(),
                up: PLANTS.into(),
                approval_id: None,
                data_classes: None,
                dry_run: None,
            },
            "https://ruum.test",
        )
        .await
        .unwrap();
    let cut = Uuid::now_v7();
    // In the trash nobody is told, and the record waits for the restore (Kimi r17).
    store.begin_release_run(&w.a(), run(cut)).await.unwrap();
    w.s.nodes.trash(&w.a(), app, None).await.unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert_eq!(store.release_runs(10).await.unwrap().len(), 1);
    w.s.nodes
        .restore(&w.a(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert!(store.release_runs(10).await.unwrap().is_empty());
    assert_eq!(issues().await.len(), 1);
    for _ in 0..2 {
        store.begin_release_run(&w.a(), run(cut)).await.unwrap();
        w.s.apps.sweep_previews().await.unwrap();
        assert!(store.release_runs(10).await.unwrap().is_empty());
    }
    let open = issues().await;
    assert_eq!(open.len(), 1, "one issue per release");
    let got = w.s.issues.get(&w.s, &w.a(), open[0].node.id).await.unwrap();
    assert_eq!(got.content.links.app_id, Some(app));
    let body = got.content.body;
    assert!(body.contains("0001_plants"), "{body}");
    assert!(!body.contains("0002_beds"), "{body}");
    assert!(body.contains(&cut.to_string()), "{body}");
    assert_eq!(w.tables(live_db).await, ["plants"], "nothing is undone");
    // The release still ran and finished its second migration after that issue (Kimi r8, 3).
    w.s.databases
        .apply_migration(
            &w.a(),
            live_db,
            crate::databases::migrations::ApplyMigration {
                name: "0002_beds".into(),
                up: BEDS.into(),
                approval_id: None,
                data_classes: None,
                dry_run: None,
            },
            "https://ruum.test",
        )
        .await
        .unwrap();
    store.begin_release_run(&w.a(), run(cut)).await.unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    let open = issues().await;
    assert_eq!(open.len(), 2);
    let mut told = false;
    for i in open {
        let got = w.s.issues.get(&w.s, &w.a(), i.node.id).await.unwrap();
        told |= got.content.body.contains("0002_beds");
    }
    assert!(told, "the second migration was not told");
}

/// Card PUBLISH-2 (Kimi r8, 1): another server takes a publish over while its batch runs. No further
/// migration runs, and a batch that fails then is not restored.
#[tokio::test]
async fn a_batch_of_a_publish_that_was_taken_over_stops_and_restores_nothing() {
    use crate::databases::migrations::{PublishAuth, PublishGuard, PublishMigration, PublishOf};
    /// The answers, last one first; `true` when there are none left.
    #[derive(Debug)]
    struct Answers(std::sync::Mutex<Vec<bool>>);
    #[async_trait::async_trait]
    impl PublishGuard for Answers {
        async fn holds(&self) -> bool {
            self.0.lock().unwrap().pop().unwrap_or(true)
        }
        async fn hold(&self) -> Option<crate::databases::migrations::PublishHold> {
            if self.holds().await {
                Some(Box::new(()))
            } else {
                None
            }
        }
    }
    let second_ran = "0002_beds";
    for (answers, tables, ran, restored) in [
        // Before the second migration.
        (vec![false, false, true], vec!["plants"], false, false),
        // The second one fails, and then the publish is not its own any more.
        (vec![false, true, true], vec!["plants"], true, false),
        // Control: the batch goes back.
        (vec![], vec![], true, true),
    ] {
        let w = world().await;
        let live = w.database(w.data, "Shop").await;
        let store = &w.s.databases.deps().store;
        let row = store.get(w.team.id, live).await.unwrap().unwrap();
        let batch =
            [("0001_plants", PLANTS), (second_ran, FAILS)].map(|(name, up)| PublishMigration {
                name: name.into(),
                up: up.into(),
                data_classes: Default::default(),
            });
        let names = batch.iter().map(|m| m.name.clone()).collect();
        let guard = Answers(std::sync::Mutex::new(answers));
        let e =
            w.s.databases
                .run_publish_batch(
                    &w.a(),
                    &row,
                    &batch,
                    false,
                    true,
                    None,
                    PublishAuth {
                        allowed_new: &names,
                        require_manage: true,
                        guard: Some(&guard),
                    },
                    PublishOf {
                        app_id: live,
                        deployment_id: Uuid::now_v7(),
                    },
                    std::time::Instant::now() + Duration::from_secs(60),
                )
                .await
                .unwrap_err();
        assert_eq!(e.index, 1);
        assert_eq!(w.tables(live).await, tables);
        let tried = w
            .migrations(live)
            .await
            .iter()
            .any(|m| m.name == second_ran);
        assert_eq!(tried, ran);
        assert_eq!(e.restore.is_some_and(|r| r.restored()), restored);
    }
}

/// Card PUBLISH-2 (review, 2; Kimi r5, 2): a release was cut off after its migration, and before
/// the sweeper looks another version goes live. The issue still comes, unless that version has the
/// migration too, and not for a release that went live itself.
#[tokio::test]
async fn a_publish_does_not_hide_the_migrations_of_an_earlier_cut_release() {
    use crate::apps::store::{NewReleaseRun, RunMigration};
    for (name, with_it, went_live) in [
        ("without", false, false),
        ("with", true, false),
        ("replaced", false, true),
    ] {
        let w = world().await;
        w.s.apps
            .set_cut_release_notice(Arc::new(super::runs::CutReleaseIssues::new(w.s.clone())));
        let live_db = w.database(w.data, "Shop").await;
        let app = w.app(w.data, "Shop app").await;
        let store = w.s.apps.store();
        let publish = async |yaml: &str, migrations: &[(&str, &str)]| {
            let d = w.run(&w.a(), app, yaml, migrations, None).await;
            assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
            let done =
                w.s.apps
                    .publish_deployment(
                        &w.a(),
                        app,
                        d.id,
                        PublishDeployment::default(),
                        "https://ruum.test",
                    )
                    .await
                    .unwrap();
            match done {
                Published::Live(d) => d.id,
                Published::ApprovalRequired(v) => panic!("an approval: {v}"),
            }
        };
        let plants = [("0001_plants.sql", PLANTS)];
        let cut = if went_live {
            publish(&yaml("db", live_db, "edit"), &plants).await
        } else {
            w.s.databases
                .apply_migration(
                    &w.a(),
                    live_db,
                    crate::databases::migrations::ApplyMigration {
                        name: "0001_plants".into(),
                        up: PLANTS.into(),
                        approval_id: None,
                        data_classes: None,
                        dry_run: None,
                    },
                    "https://ruum.test",
                )
                .await
                .unwrap();
            Uuid::now_v7()
        };
        store
            .begin_release_run(
                &w.a(),
                NewReleaseRun {
                    trash_seq: 0,
                    app_node_id: app,
                    deployment_id: cut,
                    regrant_live: None,
                    migrations: vec![RunMigration {
                        database_id: live_db,
                        name: "0001_plants".into(),
                    }],
                    targets: Default::default(),
                },
            )
            .await
            .unwrap();
        if with_it {
            publish(&yaml("db", live_db, "edit"), &plants).await;
        } else {
            publish("runtime: static\n", &[]).await;
        }
        w.s.apps.sweep_previews().await.unwrap();
        assert!(store.release_runs(10).await.unwrap().is_empty());
        let open =
            w.s.issues
                .list(&w.s, &w.a(), Default::default())
                .await
                .unwrap()
                .items;
        let want = usize::from(!with_it && !went_live);
        assert_eq!(open.len(), want, "{name}");
    }
}

/// A hook that waits once after the migrations of a release ran.
#[derive(Default)]
struct WaitOnce {
    entered: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for WaitOnce {
    async fn live_changed(
        &self,
        _: TenantId,
        _: NodeId,
        _: Option<&Value>,
        _: &Value,
        _: &crate::actor::Actor,
    ) -> crate::error::Result<()> {
        self.entered.notify_one();
        self.open.notified().await;
        Ok(())
    }
}

/// Card PUBLISH-2 (Kimi r7, 2): a release lost its record after its migration ran, because another
/// server took it over and finished. It does not restore the database: the live app went on
/// writing to it. The issue names the migration.
#[tokio::test]
async fn a_release_that_lost_its_record_restores_no_database() {
    let w = world().await;
    let live_db = w.database(w.data, "Shop").await;
    let app = w.app(w.data, "Shop app").await;
    w.s.apps
        .set_cut_release_notice(Arc::new(super::runs::CutReleaseIssues::new(w.s.clone())));
    let y = yaml("db", live_db, "edit");
    let d = w
        .run(&w.a(), app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let hook = Arc::new(WaitOnce::default());
    w.s.apps.add_live_hook(hook.clone());
    let (s, a) = (w.s.clone(), w.a());
    let publish = tokio::spawn(async move {
        s.apps
            .publish_deployment(
                &a,
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
    });
    hook.entered.notified().await;
    assert_eq!(w.tables(live_db).await, ["plants"]);
    let store = w.s.apps.store();
    let run = store.release_runs(10).await.unwrap().remove(0);
    let taken = store.take_release_run(w.team.id, run.deployment_id).await;
    let fence = taken.unwrap().unwrap().fence();
    assert!(
        store
            .end_release_run(w.team.id, app, Some(fence))
            .await
            .unwrap()
    );
    hook.open.notify_one();
    let e = publish.await.unwrap().unwrap_err();
    assert_eq!(refusal(&e).0, 409, "{e:?}");
    assert_eq!(
        w.tables(live_db).await,
        ["plants"],
        "the database went back"
    );
    w.s.apps.sweep_previews().await.unwrap();
    assert!(store.release_runs(10).await.unwrap().is_empty());
    let open =
        w.s.issues
            .list(&w.s, &w.a(), Default::default())
            .await
            .unwrap()
            .items;
    assert_eq!(open.len(), 1);
}

/// T-206: `with_rollback` attaches `details.rollback` to every error kind, including internal
/// (`500`) errors, without leaking internal text.
#[test]
fn with_rollback_preserves_report_on_internal_error() {
    let report = vec![json!({
        "database_id": NodeId::new(),
        "outcome": "restored",
    })];
    let err = super::preview_migrations::with_rollback(
        Error::Internal("secret internal detail".into()),
        report.clone(),
    );
    let (status, code, _hint, details) = refusal(&err);
    assert_eq!(status, 500);
    assert_eq!(code, "internal");
    assert!(!err.to_api().message.contains("secret internal detail"));
    assert_eq!(details["rollback"], json!(report));
}

/// T-206: an injected failed safety point (`MemoryEngine::fail_next_restore_point`) leaves the
/// publish's migrations kept (`outcome: "kept"`, `reason: "safety_point_failed"`) and carries
/// `details.rollback` even on a `500` internal error.
#[tokio::test]
async fn failed_safety_point_reports_kept_with_rollback_details() {
    struct ArmSafetyFault(Arc<ruum_dbengine::memory::MemoryEngine>);
    #[async_trait::async_trait]
    impl crate::apps::deployments::LiveReleaseHook for ArmSafetyFault {
        async fn live_changed(
            &self,
            _tenant: TenantId,
            _app: NodeId,
            _before: Option<&Value>,
            _after: &Value,
            _actor: &Actor,
        ) -> crate::error::Result<()> {
            self.0.fail_next_restore_point(1);
            Err(Error::Internal("injected store error".into()))
        }
    }
    let engine = Arc::new(ruum_dbengine::memory::MemoryEngine::new());
    let w = world_on(pg_services(engine.clone()), false).await;
    let live = w.database(w.data, "SafetyKept").await;
    let app = w.app(w.data, "SafetyApp").await;
    let y = yaml("db", live, "edit");
    let d = w
        .run(&w.a(), app, &y, &[("0001_plants.sql", PLANTS)], None)
        .await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    w.s.apps
        .add_live_hook(Arc::new(ArmSafetyFault(engine.clone())));
    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, code, _hint, details) = refusal(&err);
    assert_eq!(status, 500);
    assert_eq!(code, "internal");
    let rollback = details["rollback"].as_array().expect("details.rollback");
    assert_eq!(rollback.len(), 1);
    assert_eq!(rollback[0]["outcome"], "kept");
    assert_eq!(rollback[0]["reason"], "safety_point_failed");
    assert_eq!(w.tables(live).await, ["plants"]);
}

/// T-206: when two bindings of a publish migrate the same live database and the rollback of the
/// later batch fails (`MemoryEngine::fail_next_restore_in_place`), the earlier batch is kept
/// with `reason: "later_restore_not_done"`.
#[tokio::test]
async fn failed_later_restore_blocks_earlier_batch_as_later_restore_not_done() {
    let engine = Arc::new(ruum_dbengine::memory::MemoryEngine::new());
    let w = world_on(pg_services(engine.clone()), false).await;
    let live = w.database(w.data, "TwoBatches").await;
    let app = w.app(w.data, "TwoBatchApp").await;
    let two_yaml = format!(
        "runtime: static\nbindings:\n  db_a:\n    node: \"node:{live}\"\n    role: edit\n  \
         db_b:\n    node: \"node:{live}\"\n    role: edit\n\
         migrations:\n  db_a: migrations_a/\n  db_b: migrations_b/\n"
    );
    let dep = w
        .deploy_files(
            &w.a(),
            app,
            &[
                ("app.yaml", two_yaml.as_bytes()),
                ("index.html", INDEX),
                ("migrations_a/0001_plants.sql", PLANTS.as_bytes()),
                ("migrations_b/0002_beds.sql", BEDS.as_bytes()),
            ],
            None,
        )
        .await
        .unwrap();
    let d = w.settled(&w.a(), app, dep.id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);

    struct ArmRestoreFault(Arc<ruum_dbengine::memory::MemoryEngine>);
    #[async_trait::async_trait]
    impl crate::apps::deployments::LiveReleaseHook for ArmRestoreFault {
        async fn live_changed(
            &self,
            _tenant: TenantId,
            _app: NodeId,
            _before: Option<&Value>,
            _after: &Value,
            _actor: &Actor,
        ) -> crate::error::Result<()> {
            self.0.fail_next_restore_in_place(1);
            Err(Error::Internal("injected release error".into()))
        }
    }
    w.s.apps
        .add_live_hook(Arc::new(ArmRestoreFault(engine.clone())));
    let err =
        w.s.apps
            .publish_deployment(
                &w.a(),
                app,
                d.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    let (status, _code, _hint, details) = refusal(&err);
    assert_eq!(status, 500);
    let rollback = details["rollback"].as_array().expect("details.rollback");
    assert_eq!(rollback.len(), 2, "{rollback:?}");
    assert_eq!(rollback[0]["outcome"], "restore_failed");
    assert_eq!(rollback[1]["outcome"], "kept");
    assert_eq!(rollback[1]["reason"], "later_restore_not_done");
}

mod automatic_rollback;
mod space_busy;
