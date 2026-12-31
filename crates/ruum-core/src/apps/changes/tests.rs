//! Tests for server-computed app publish change summaries (backlog S-107).
//!
//! Covers:
//! - A table-driven test of every kind of change (bindings, database branches, API bindings,
//!   app roles & powers, offered APIs, public access & public role, migrations & planned columns,
//!   rollback across migrations, log fields, secrets by name without values, runtime, source
//!   folder, egress, scheduled jobs, and code-only releases).
//! - A fewer-rights test verifying that neither `getAppDeploymentChanges` nor `getAppApproval` /
//!   `listAppApprovals` ever leaks a target name, node ID, database ID, migration name, column
//!   name, or folder that the caller may not `view`, and instead reports `hidden` with whom to
//!   ask (while unchanged unreadable bindings are not falsely reported).
//! - Publish re-check via `summary_hash` (`409 summary_stale` when anything changes).
//! - Runs the full suite on **both** stores: in-memory (`#[tokio::test]`) and Postgres
//!   (`#[sqlx::test(migrations = "../../migrations")]`).

use super::*;
use crate::Services;
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::CreateApp;
use crate::apps::deployments::preview_migrations::{ArchiveRead, ArchiveUse};
use crate::apps::deployments::{CreateDeployment, PublishDeployment, Published, SourceRequest};
use crate::apps::secrets::SetSecretInput;
use crate::apps::settings::SettingsInput;
use crate::apps::store::{ApprovalChange, DeploymentState};
use crate::databases::CreateDatabase;
use crate::identity::VerifiedLogin;
use crate::ids::{TenantId, UserId};
use crate::nodes::{ChildOrder, NewNode, NodeKind, OnConflict};
use crate::paging::PageRequest;
use crate::providers::ProviderState;
use crate::runtime::SecretValue;
use crate::sharing::Grantee;
use crate::telemetry::FieldKind;
use crate::tenants::{MemberRole, Tenant};
use std::sync::Arc;
use std::time::Duration;

const INDEX: &[u8] = b"<!doctype html><h1>Plants</h1>\n";
const SPEC: &[u8] = b"openapi: 3.1.0\ninfo:\n  title: Orders\n  version: 1.0.0\npaths: {}\n";
const MIG_PLANTS: &str = "-- ruum:classes public.plants.id=normal public.plants.owner_email=personal\n\
     create table plants (id integer primary key, owner_email text)\n";
const URL: &str = "https://ruum.test";

struct World {
    s: Services,
    team: Tenant,
    /// Space owner (`manage` on everything in the space).
    owner: UserId,
    /// Guest with `edit` on `app_folder` ONLY (no `view` on `private_folder`).
    limited: UserId,
    /// Folder visible to both `owner` and `limited`.
    shared_folder: NodeId,
    /// Private folder visible ONLY to `owner` (`limited` cannot `view` anything inside).
    private_folder: NodeId,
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

fn hint(e: &Error) -> Option<String> {
    e.to_api().hint
}

fn services_memory() -> Services {
    let s = Services::in_memory();
    crate::apps::install_database_bindings(&s, None);
    s
}

fn services_postgres(pool: sqlx::PgPool) -> Services {
    use crate::audit::postgres::PgAuditLog;
    use crate::authz::memory::MemoryAuthz;
    use crate::blobs::memory::MemoryBlobStore;
    use crate::blobs::postgres::PgContentStore;
    use crate::blobs::{BlobStore, ContentSigner};
    use crate::databases::{self, DatabaseParts, Engines, PgDatabaseStore};
    use crate::identity::setup::{IdentitySettings, install as install_identity};
    use crate::journal::postgres::PgJournal;
    use crate::nodes::NodeStore;
    use crate::nodes::postgres::PgNodeStore;
    use crate::privacy::keys::{PgTenantKeyStore, TenantKeys};
    use crate::providers::postgres::PgTypedNodeStore;
    use crate::search::postgres::PgSearch;
    use crate::sharing::postgres::PgSharingStore;
    use crate::tags::postgres::PgTagStore;
    use crate::versions::PluginDiffService;

    let mut s = Services::in_memory();
    s.authz = Arc::new(MemoryAuthz::default());
    s.freshness = Arc::new(crate::authz::outbox::PgFreshness::new(pool.clone()));
    s.journal = Arc::new(PgJournal::new(pool.clone()));
    s.gateway_feed = Arc::new(crate::gateway_invalidations::GatewayFeed::new(Arc::new(
        crate::gateway_invalidations::postgres::PgGatewayInvalidations::new(pool.clone()),
    )));
    let nodes: Arc<dyn NodeStore> = Arc::new(PgNodeStore::new(pool.clone(), s.authz.clone()));
    s.nodes = nodes.clone();
    s.tags = Arc::new(PgTagStore::new(
        pool.clone(),
        s.authz.clone(),
        nodes.clone(),
    ));
    s.search = Arc::new(PgSearch::new(pool.clone(), s.authz.clone(), nodes.clone()));
    s.audit = Arc::new(PgAuditLog::new(pool.clone()));
    s.sharing = Arc::new(PgSharingStore::new(
        pool.clone(),
        s.authz.clone(),
        nodes.clone(),
    ));
    let blobs: Arc<dyn BlobStore> = Arc::new(MemoryBlobStore::default());
    let content = Arc::new(PgContentStore::new(
        pool.clone(),
        s.authz.clone(),
        nodes.clone(),
        blobs.clone(),
        ContentSigner::random(),
    ));
    s.blobs = blobs;
    s.transfers = content.clone();
    s.versions = content.clone();
    s.diffs = Arc::new(PluginDiffService::new(nodes, content.clone(), content));
    let settings = IdentitySettings {
        public_url: URL.into(),
        ..IdentitySettings::default()
    };
    install_identity(&mut s, &settings, Some(pool.clone())).expect("install identity");
    let db_parts = DatabaseParts {
        engines: Engines::memory(),
        keys: Arc::new(TenantKeys::new(
            Arc::new(PgTenantKeyStore::new(pool.clone())),
            databases::throwaway_kek(),
        )),
        store: Arc::new(PgDatabaseStore::new(pool.clone())),
        typed: Arc::new(PgTypedNodeStore::new(pool.clone())),
        columns: Arc::new(databases::classes::postgres::PgColumnStore::new(
            pool.clone(),
        )),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: Arc::new(databases::access::grants::PgGrantStore::new(pool.clone())),
        queries: Arc::new(databases::query::PgQueryLog::new(pool.clone())),
    };
    databases::install(&mut s, db_parts).expect("install databases");
    crate::apps::install(&mut s, crate::apps::AppParts::postgres(pool.clone()))
        .expect("install apps");
    crate::telemetry::query::install_postgres(&mut s, pool);
    s
}

impl World {
    async fn from_services(s: Services) -> Self {
        let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
        let limited = s
            .identity
            .upsert_from_login(&login("limited"))
            .await
            .unwrap();
        let team = s
            .tenants
            .create_team(&Actor::user(owner.id), "Garden Club".into())
            .await
            .unwrap();
        let o = ctx(team.id, owner.id);
        let (_, token) = s
            .tenants
            .invite(&o, limited.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(limited.id), &token)
            .await
            .unwrap();
        let shared_folder =
            Self::make_node(&s, &o, team.root_node_id, "Shared", NodeKind::Folder).await;
        let private_folder =
            Self::make_node(&s, &o, team.root_node_id, "Vault", NodeKind::Folder).await;
        s.sharing
            .add_grant(
                &o,
                shared_folder,
                Grantee::User { id: limited.id },
                Role::Edit,
            )
            .await
            .unwrap();
        World {
            s,
            team,
            owner: owner.id,
            limited: limited.id,
            shared_folder,
            private_folder,
        }
    }

    async fn make_node(
        s: &Services,
        c: &Context,
        parent: NodeId,
        name: &str,
        kind: NodeKind,
    ) -> NodeId {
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

    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    fn l(&self) -> Context {
        ctx(self.team.id, self.limited)
    }

    async fn agent(&self, user: UserId) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &ctx(self.team.id, user),
                NewAgent {
                    name: format!("agent {}", Uuid::now_v7().simple()),
                    description: None,
                    scope: AgentScope {
                        subtree: None,
                        max_role: Role::Manage,
                        expires_at: None,
                        budget: Budget::default(),
                    },
                },
            )
            .await
            .unwrap();
        Context {
            tenant: self.team.id,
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

    async fn app(&self, parent: NodeId, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.o(),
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

    async fn database(&self, parent: NodeId, name: &str) -> NodeId {
        let db = self
            .s
            .databases
            .create(
                &self.o(),
                CreateDatabase {
                    parent_id: parent,
                    name: name.into(),
                    manifest: json!({
                        "engine": "postgres",
                        "version": "17",
                        "plan": "shared-small",
                    }),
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
            let view = self.s.databases.get(&self.o(), db).await.unwrap();
            if view.status.state == ProviderState::Ready {
                return db;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("database {name} did not become ready");
    }

    async fn site(&self, parent: NodeId, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let dir = Self::make_node(&self.s, &self.o(), parent, name, NodeKind::Folder).await;
        self.put_files(&self.o(), dir, files).await;
        dir
    }

    async fn put_files(&self, c: &Context, root: NodeId, files: &[(&str, &[u8])]) {
        for (path, data) in files {
            let parts: Vec<&str> = path.split('/').collect();
            let mut parent = root;
            for seg in &parts[..parts.len() - 1] {
                let existing = self
                    .s
                    .nodes
                    .list_children(c, parent, ChildOrder::default(), PageRequest::default())
                    .await
                    .unwrap()
                    .items
                    .into_iter()
                    .find(|n| n.name == *seg);
                parent = match existing {
                    Some(n) => n.id,
                    None => Self::make_node(&self.s, c, parent, seg, NodeKind::Folder).await,
                };
            }
            let fname = parts[parts.len() - 1];
            let existing = self
                .s
                .nodes
                .list_children(c, parent, ChildOrder::default(), PageRequest::default())
                .await
                .unwrap()
                .items
                .into_iter()
                .find(|n| n.name == fname);
            let file = match existing {
                Some(n) => n.id,
                None => Self::make_node(&self.s, c, parent, fname, NodeKind::File).await,
            };
            self.s
                .transfers
                .put_content(c, file, bytes::Bytes::from(data.to_vec()), None, None)
                .await
                .unwrap();
        }
    }

    async fn preview(&self, c: &Context, app: NodeId, folder: NodeId) -> Uuid {
        let dep = self
            .s
            .apps
            .create_deployment(
                c,
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: folder,
                        version_id: None,
                    },
                    label: None,
                    draft: None,
                },
            )
            .await
            .unwrap();
        for _ in 0..200 {
            let d = self
                .s
                .apps
                .get_deployment(c, app, dep.id, Duration::ZERO)
                .await
                .unwrap();
            if d.state == DeploymentState::Ready {
                return d.id;
            }
            if d.state == DeploymentState::Failed {
                panic!("preview failed: {:?}", d.stages);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("preview {} did not become ready", dep.id);
    }

    async fn publish(
        &self,
        c: &Context,
        app: NodeId,
        dep: Uuid,
        req: PublishDeployment,
    ) -> Result<Published> {
        self.s.apps.publish_deployment(c, app, dep, req, URL).await
    }

    async fn live(&self, app: NodeId) -> Option<Uuid> {
        self.s
            .apps
            .store()
            .get_app(self.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .live_deployment_id
    }
}

// ---------------------------------------------------------------------------- shared test suites

/// Table-driven test covering every kind of publish change in `compute_publish_changes` /
/// `publish_changes`.
async fn run_every_kind_of_change_table(w: &World) {
    // Prepare shared targets for the table cases.
    let docs_a = World::make_node(&w.s, &w.o(), w.shared_folder, "DocsA", NodeKind::Folder).await;
    let docs_b = World::make_node(&w.s, &w.o(), w.shared_folder, "DocsB", NodeKind::Folder).await;
    let db = w.database(w.shared_folder, "garden-db").await;

    // A second app offering an HTTP API so we can test API bindings.
    let api_app = w.app(w.shared_folder, "OrdersSvc").await;
    let api_src = w
        .site(
            w.shared_folder,
            "orders-svc-src",
            &[
                (
                    "app.yaml",
                    b"runtime: static\napis:\n  orders:\n    visibility: internal\n    protocol: http\n    spec: o.yaml\n    scopes: [orders.read, orders.write]\n    preview_scopes: [orders.read]\n",
                ),
                ("index.html", INDEX),
                ("o.yaml", SPEC),
            ],
        )
        .await;
    let api_dep = w.preview(&w.o(), api_app, api_src).await;
    w.publish(&w.o(), api_app, api_dep, PublishDeployment::default())
        .await
        .unwrap();

    // Approve public apps on the tenant for the public-access cases.
    w.s.apps
        .set_tenant_approval(
            w.team.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();

    struct Case {
        name: &'static str,
        live_yaml: Option<String>,
        next_yaml: String,
        extra_files: Vec<(&'static str, &'static [u8])>,
        secret_to_set: Option<(&'static str, &'static str)>,
        check: Box<dyn Fn(&PublishSummary)>,
    }

    let cases: Vec<Case> = vec![
        Case {
            name: "code_only_no_changes",
            live_yaml: Some("runtime: static\n".into()),
            next_yaml: "runtime: static\n".into(),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(|s| {
                assert_eq!(s.release_kind, "publish");
                assert_eq!(s.changes["bindings_added"], json!([]));
                assert_eq!(s.changes["bindings_removed"], json!([]));
                assert_eq!(s.changes["roles_added"], json!([]));
                assert_eq!(s.changes["roles_removed"], json!([]));
                assert_eq!(s.changes["roles_changed"], json!([]));
                assert_eq!(s.changes["apis_changed"], json!([]));
                assert_eq!(s.changes["secrets_added"], json!([]));
                assert_eq!(s.changes["secrets_removed"], json!([]));
                assert_eq!(s.changes["secrets_missing"], json!([]));
                assert_eq!(s.changes["migrations"], json!([]));
                assert_eq!(s.changes["runtime"], Value::Null);
                assert_eq!(s.changes["source"], Value::Null);
                assert_eq!(s.changes["egress"], Value::Null);
                assert_eq!(s.changes["jobs_changed"], json!([]));
                assert_eq!(s.changes["hidden"], json!([]));
                assert_eq!(s.changes["public_access"]["opens_public"], json!(false));
            }),
        },
        Case {
            name: "node_binding_added_with_target_name",
            live_yaml: Some("runtime: static\n".into()),
            next_yaml: format!(
                "runtime: static\nbindings:\n  docs:\n    node: \"node:{docs_a}\"\n    role: view\n"
            ),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(move |s| {
                let added = s.changes["bindings_added"].as_array().unwrap();
                assert_eq!(added.len(), 1);
                assert_eq!(added[0]["name"], "docs");
                assert_eq!(added[0]["target_node_id"], json!(docs_a));
                assert_eq!(added[0]["target_name"], "DocsA");
                assert_eq!(added[0]["role"], "view");
            }),
        },
        Case {
            name: "node_binding_changed_and_removed",
            live_yaml: Some(format!(
                "runtime: static\nbindings:\n  docs:\n    node: \"node:{docs_a}\"\n    role: view\n  old:\n    node: \"node:{docs_b}\"\n    role: view\n"
            )),
            next_yaml: format!(
                "runtime: static\nbindings:\n  docs:\n    node: \"node:{docs_b}\"\n    role: view\n"
            ),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(move |s| {
                assert_eq!(s.changes["bindings_removed"], json!(["docs", "old"]));
                let added = s.changes["bindings_added"].as_array().unwrap();
                assert_eq!(added.len(), 1);
                assert_eq!(added[0]["name"], "docs");
                assert_eq!(added[0]["target_name"], "DocsB");
                let details = s.changes["bindings_removed_details"].as_array().unwrap();
                assert_eq!(details.len(), 1);
                assert_eq!(details[0]["name"], "old");
                assert_eq!(details[0]["target_name"], "DocsB");
            }),
        },
        Case {
            name: "database_branch_unchanged_not_reported_as_change",
            live_yaml: Some(format!(
                "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n"
            )),
            next_yaml: format!(
                "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n"
            ),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(|s| {
                assert_eq!(s.changes["bindings_added"], json!([]));
                assert_eq!(s.changes["bindings_removed"], json!([]));
                assert_eq!(s.changes["hidden"], json!([]));
            }),
        },
        Case {
            name: "api_binding_added_and_removed",
            live_yaml: Some("runtime: static\n".into()),
            next_yaml: format!(
                "runtime: static\nbindings:\n  shop:\n    node: \"node:{api_app}\"\n    api: orders\n    scopes: [orders.read, orders.write]\n"
            ),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(move |s| {
                let added = s.changes["bindings_added"].as_array().unwrap();
                assert_eq!(added.len(), 1);
                assert_eq!(added[0]["kind"], "api");
                assert_eq!(added[0]["api"], "orders");
                assert_eq!(added[0]["target_name"], "OrdersSvc");
                assert_eq!(added[0]["scopes"], json!(["orders.read", "orders.write"]));
            }),
        },
        Case {
            name: "roles_added_removed_and_powers_changed",
            live_yaml: Some(
                "runtime: static\nroles:\n  viewer:\n    description: View\n    default: true\n  legacy:\n    description: Old\n".into(),
            ),
            next_yaml:
                "runtime: static\nroles:\n  viewer:\n    description: View\n    default: false\n    grants_roles: true\n  editor:\n    description: Edit\n    default: true\n".into(),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(|s| {
                assert_eq!(s.changes["roles_added"], json!(["editor"]));
                assert_eq!(s.changes["roles_removed"], json!(["legacy"]));
                let rc = s.changes["roles_changed"].as_array().unwrap();
                assert_eq!(rc.len(), 2);
            }),
        },
        Case {
            name: "offered_apis_changed",
            live_yaml: Some("runtime: static\n".into()),
            next_yaml: "runtime: static\napis:\n  orders:\n    visibility: external\n    protocol: http\n    spec: o.yaml\n    scopes: [orders.read]\n    audience: [users, partners]\n".into(),
            extra_files: vec![("o.yaml", SPEC)],
            secret_to_set: None,
            check: Box::new(|s| {
                let apis = s.changes["apis_changed"].as_array().unwrap();
                assert_eq!(apis.len(), 1);
                assert_eq!(apis[0]["api"], "orders");
                assert_eq!(apis[0]["from"], Value::Null);
                assert_eq!(apis[0]["to"]["visibility"], "external");
            }),
        },
        Case {
            name: "first_publish_opens_public_with_public_role",
            live_yaml: None,
            next_yaml: "runtime: static\naccess: public\npublic_role: guest\nroles:\n  guest:\n    description: Public visitor\n".into(),
            extra_files: vec![],
            secret_to_set: None,
            check: Box::new(|s| {
                let pa = &s.changes["public_access"];
                assert_eq!(pa["first_publish"], json!(true));
                assert_eq!(pa["app_is_public"], json!(false));
                assert_eq!(pa["manifest_asks_public"], json!(true));
                assert_eq!(pa["opens_public"], json!(true));
                assert_eq!(pa["blocked_reason"], Value::Null);
                assert_eq!(pa["public_role"], json!("guest"));
                assert_eq!(pa["public_role_added"], json!("guest"));
            }),
        },
        Case {
            name: "secrets_added_removed_missing_never_values",
            live_yaml: Some("runtime: static\nsecrets: [OLD_KEY]\n".into()),
            next_yaml: "runtime: static\nsecrets: [NEW_KEY, SET_KEY]\n".into(),
            extra_files: vec![],
            secret_to_set: Some(("SET_KEY", "super-secret-value-never-shown-12345")),
            check: Box::new(|s| {
                assert_eq!(s.changes["secrets_added"], json!(["NEW_KEY", "SET_KEY"]));
                assert_eq!(s.changes["secrets_removed"], json!(["OLD_KEY"]));
                assert_eq!(s.changes["secrets_missing"], json!(["NEW_KEY"]));
                let raw = serde_json::to_string(s).unwrap();
                assert!(
                    !raw.contains("super-secret-value-never-shown-12345"),
                    "secret value leaked into summary: {raw}"
                );
            }),
        },
        Case {
            name: "migrations_and_planned_columns",
            live_yaml: Some(format!(
                "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n"
            )),
            next_yaml: format!(
                "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\nmigrations:\n  db: migrations\n"
            ),
            extra_files: vec![("migrations/0001_plants.sql", MIG_PLANTS.as_bytes())],
            secret_to_set: None,
            check: Box::new(move |s| {
                let migs = s.changes["migrations"].as_array().unwrap();
                assert_eq!(migs.len(), 1);
                assert_eq!(migs[0]["binding"], "db");
                assert_eq!(migs[0]["database_id"], json!(db));
                assert_eq!(migs[0]["name"], "0001_plants");
                let cols = s.changes["planned_columns"].as_array().unwrap();
                assert_eq!(cols.len(), 2);
                assert_eq!(s.changes["unconfirmed_columns"], json!(2));
            }),
        },
    ];

    for case in cases {
        let app = w
            .app(w.shared_folder, &format!("Table {}", case.name))
            .await;
        if let Some((sec_name, sec_val)) = case.secret_to_set {
            w.s.apps
                .set_app_secret(
                    &w.o(),
                    app,
                    sec_name,
                    SetSecretInput {
                        value: Some(SecretValue::new(sec_val)),
                        preview: None,
                    },
                )
                .await
                .unwrap();
        }
        // For OLD_KEY live publish to succeed when `live_yaml` uses OLD_KEY:
        if case
            .live_yaml
            .as_deref()
            .is_some_and(|y| y.contains("OLD_KEY"))
        {
            w.s.apps
                .set_app_secret(
                    &w.o(),
                    app,
                    "OLD_KEY",
                    SetSecretInput {
                        value: Some(SecretValue::new("old-secret-never-shown")),
                        preview: None,
                    },
                )
                .await
                .unwrap();
        }
        let folder = w
            .site(
                w.shared_folder,
                &format!("src-{}", case.name),
                &[("index.html", INDEX)],
            )
            .await;
        if let Some(live_yaml) = &case.live_yaml {
            w.put_files(&w.o(), folder, &[("app.yaml", live_yaml.as_bytes())])
                .await;
            let first = w.preview(&w.o(), app, folder).await;
            w.publish(&w.o(), app, first, PublishDeployment::default())
                .await
                .unwrap();
        }
        let mut next_files: Vec<(&str, &[u8])> = vec![("app.yaml", case.next_yaml.as_bytes())];
        next_files.extend(case.extra_files.iter().copied());
        w.put_files(&w.o(), folder, &next_files).await;
        let dep = w.preview(&w.o(), app, folder).await;
        let summary =
            w.s.apps
                .publish_changes(&w.o(), app, dep, false)
                .await
                .unwrap_or_else(|e| panic!("case {} failed: {e:?}", case.name));
        (case.check)(&summary);
    }

    // Source folder change + telemetry log field count + rollback across migrations.
    let app = w.app(w.shared_folder, "ExtraChanges").await;
    let folder_a = w
        .site(
            w.shared_folder,
            "FolderAlpha",
            &[
                (
                    "app.yaml",
                    format!(
                        "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\n"
                    )
                    .as_bytes(),
                ),
                ("index.html", INDEX),
            ],
        )
        .await;
    let p1 = w.preview(&w.o(), app, folder_a).await;
    let Published::Live(l1) = w
        .publish(&w.o(), app, p1, PublishDeployment::default())
        .await
        .unwrap()
    else {
        panic!("expected live");
    };
    // Record an unconfirmed log field.
    w.s.telemetry
        .fields()
        .record_seen(
            w.team.id,
            app,
            &[(FieldKind::LogField, "customer_email".into())],
            crate::now(),
        )
        .await
        .unwrap();
    let folder_b = w
        .site(
            w.shared_folder,
            "FolderBeta",
            &[
                (
                    "app.yaml",
                    format!(
                        "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\nmigrations:\n  db: migrations\n"
                    )
                    .as_bytes(),
                ),
                ("index.html", INDEX),
                ("migrations/0001_plants.sql", MIG_PLANTS.as_bytes()),
            ],
        )
        .await;
    let p2 = w.preview(&w.o(), app, folder_b).await;
    let summary_p2 =
        w.s.apps
            .publish_changes(&w.o(), app, p2, false)
            .await
            .unwrap();
    assert_eq!(
        summary_p2.changes["source"],
        json!({ "from": folder_a, "to": folder_b })
    );
    assert_eq!(
        summary_p2.changes["source_names"],
        json!({ "from": "FolderAlpha", "to": "FolderBeta" })
    );
    assert_eq!(summary_p2.changes["unconfirmed_telemetry_fields"], json!(1));
    // Publish p2 (applies 0001_plants on live db), then inspect rollback summary to l1.
    // The check under the live switch runs before the migrations, so the hash still fits.
    w.publish(
        &w.o(),
        app,
        p2,
        PublishDeployment {
            summary_hash: summary_p2.summary_hash,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let rb_summary =
        w.s.apps
            .publish_changes(&w.o(), app, l1.id, false)
            .await
            .unwrap();
    assert_eq!(rb_summary.release_kind, "rollback");
    assert_eq!(rb_summary.changes["force_required"], json!(true));
    assert_eq!(
        rb_summary.changes["force_across"].as_array().unwrap().len(),
        1
    );
    assert_eq!(rb_summary.changes.get("force"), None);
    // The person says yes to that: the same summary, so the same hash, with `force`.
    w.publish(
        &w.o(),
        app,
        l1.id,
        PublishDeployment {
            force: true,
            summary_hash: rb_summary.summary_hash,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Pure diff checks for runtime, egress, and scheduled jobs (without requiring a node22 builder).
    let live_m = json!({
        "runtime": "static",
    });
    let next_m = json!({
        "runtime": "node22",
        "egress": { "allow": ["api.example.test"] },
        "jobs": {
            "nightly": { "schedule": "0 3 * * *", "path": "/jobs/nightly", "timeout_seconds": 60 },
        },
    });
    assert_eq!(
        changed_pair(live_m.get("runtime"), next_m.get("runtime")),
        json!({ "from": "static", "to": "node22" })
    );
    assert_eq!(
        egress_changed(&next_m, Some(&live_m)),
        json!({ "from": null, "to": { "any": false, "hosts": ["api.example.test"] } })
    );
    assert_eq!(
        json!(jobs_changed(&next_m, Some(&live_m))),
        json!([{
            "job": "nightly",
            "from": null,
            "to": { "schedule": "0 3 * * *", "path": "/jobs/nightly", "timeout_seconds": 60 },
        }])
    );
}

/// A person with `edit` on the app who cannot `view` a binding target, database, or source folder
/// never sees any unreadable name, ID, migration, or column in EITHER `getAppDeploymentChanges`
/// OR `getAppApproval` / `listAppApprovals`, and gets `hidden` entries telling whom to ask.
async fn run_fewer_rights_redacts(w: &World) {
    let app = w.app(w.shared_folder, "RedactedApp").await;
    let secret_node = World::make_node(
        &w.s,
        &w.o(),
        w.private_folder,
        "TopSecretNotes",
        NodeKind::Folder,
    )
    .await;
    let unchanged_secret = World::make_node(
        &w.s,
        &w.o(),
        w.private_folder,
        "UnchangedVault",
        NodeKind::Folder,
    )
    .await;
    let secret_db = w.database(w.private_folder, "PayrollDb").await;
    let secret_src = w
        .site(
            w.private_folder,
            "PrivateSourceFolder",
            &[
                (
                    "app.yaml",
                    format!(
                        "runtime: static\nbindings:\n  kept:\n    node: \"node:{unchanged_secret}\"\n    role: view\n"
                    )
                    .as_bytes(),
                ),
                ("index.html", INDEX),
            ],
        )
        .await;
    let first = w.preview(&w.o(), app, secret_src).await;
    let Published::Live(l1) = w
        .publish(&w.o(), app, first, PublishDeployment::default())
        .await
        .unwrap()
    else {
        panic!("expected live");
    };

    // Next preview comes from a shared folder (different from PrivateSourceFolder), keeps
    // `kept` unchanged, adds a binding to `TopSecretNotes`, and binds `PayrollDb` with a
    // migration adding `owner_email`.
    let next_src = w
        .site(
            w.shared_folder,
            "PublicSourceFolder",
            &[
                (
                    "app.yaml",
                    format!(
                        "runtime: static\nbindings:\n  kept:\n    node: \"node:{unchanged_secret}\"\n    role: view\n  notes:\n    node: \"node:{secret_node}\"\n    role: view\n  payroll:\n    node: \"node:{secret_db}\"\n    role: edit\nmigrations:\n  payroll: migrations\n"
                    )
                    .as_bytes(),
                ),
                ("index.html", INDEX),
                ("migrations/0001_payroll.sql", MIG_PLANTS.as_bytes()),
            ],
        )
        .await;
    let dep = w.preview(&w.o(), app, next_src).await;

    // 1. Check `getAppDeploymentChanges` as `limited` (edit on app, no view on Vault).
    let limited_summary =
        w.s.apps
            .publish_changes(&w.l(), app, dep, false)
            .await
            .unwrap();
    let serialized = serde_json::to_string(&limited_summary).unwrap();
    for forbidden in [
        "TopSecretNotes",
        &secret_node.to_string(),
        "UnchangedVault",
        &unchanged_secret.to_string(),
        "PayrollDb",
        &secret_db.to_string(),
        "0001_payroll",
        "owner_email",
        "PrivateSourceFolder",
        &secret_src.to_string(),
    ] {
        assert!(
            !serialized.contains(forbidden),
            "summary leaked {forbidden:?} to fewer-rights caller: {serialized}"
        );
    }
    assert_eq!(limited_summary.changes["bindings_added"], json!([]));
    assert_eq!(limited_summary.changes["migrations"], json!([]));
    assert_eq!(limited_summary.changes["planned_columns"], json!([]));
    assert_eq!(limited_summary.changes["unconfirmed_columns"], json!(0));
    assert_eq!(limited_summary.changes["source"], Value::Null);
    let hidden = limited_summary.changes["hidden"].as_array().unwrap();
    // 2 hidden bindings (`notes` + `payroll`, NOT `kept` which is unchanged!), 1 hidden
    // database migration, 1 hidden source folder change.
    assert!(
        hidden.contains(&json!({ "kind": "binding", "count": 2, "ask": "target_owner" })),
        "expected 2 hidden bindings (excluding unchanged kept): {hidden:?}"
    );
    assert!(
        hidden.contains(&json!({ "kind": "migrations", "count": 1, "ask": "database_manager" })),
        "expected 1 hidden migration db: {hidden:?}"
    );
    assert!(
        hidden.contains(&json!({ "kind": "source", "count": 1, "ask": "app_manager" })),
        "expected 1 hidden source change: {hidden:?}"
    );

    // 2. `getAppApproval` and `listAppApprovals` as `limited` for an agent's request of the same
    //    preview: no name of a target or a folder, no table change. The bindings and the source
    //    stay, by app.yaml name and ID (`getAppDeployment` gives an editor of the app both): a page
    //    of the release before shows only those lines, and must not say that nothing changes.
    let owners_agent = w.agent(w.owner).await;
    let Published::ApprovalRequired(req_body) = w
        .publish(&owners_agent, app, dep, PublishDeployment::default())
        .await
        .unwrap()
    else {
        panic!("expected approval");
    };
    let approval_id: Uuid = req_body["approval"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let limited_approval =
        w.s.apps
            .get_approval(&w.l(), app, approval_id, Duration::ZERO, URL)
            .await
            .unwrap();
    let approval_raw = serde_json::to_string(&limited_approval).unwrap();
    for forbidden in [
        "TopSecretNotes",
        "PayrollDb",
        "0001_payroll",
        "owner_email",
        "PrivateSourceFolder",
    ] {
        assert!(
            !approval_raw.contains(forbidden),
            "getAppApproval leaked {forbidden:?} to fewer-rights caller: {approval_raw}"
        );
    }
    let lines = limited_approval["changes"]["bindings_added"]
        .as_array()
        .unwrap();
    assert_eq!(
        lines.iter().map(|b| &b["name"]).collect::<Vec<_>>(),
        ["notes", "payroll"]
    );
    assert!(lines.iter().all(|b| b.get("target_name").is_none()));
    assert_eq!(
        limited_approval["changes"]["source"]["from"],
        json!(secret_src)
    );
    assert_eq!(limited_approval["changes"].get("source_names"), None);
    let app_hidden = limited_approval["changes"]["hidden"].as_array().unwrap();
    assert!(
        app_hidden.contains(&json!({ "kind": "binding", "count": 2, "ask": "target_owner" })),
        "approval hidden bindings: {app_hidden:?}"
    );
    assert!(
        app_hidden
            .contains(&json!({ "kind": "migrations", "count": 1, "ask": "database_manager" })),
        "approval hidden migrations: {app_hidden:?}"
    );
    assert!(
        app_hidden.contains(&json!({ "kind": "source", "count": 1, "ask": "app_manager" })),
        "approval hidden source: {app_hidden:?}"
    );

    let listed =
        w.s.apps
            .list_approvals(&w.l(), app, None, PageRequest::default(), URL)
            .await
            .unwrap();
    let listed_raw = serde_json::to_string(&listed.items).unwrap();
    assert!(!listed_raw.contains("TopSecretNotes"));
    assert!(!listed_raw.contains("0001_payroll"));

    // Owner sees full details and empty `hidden`.
    let owner_approval =
        w.s.apps
            .get_approval(&w.o(), app, approval_id, Duration::ZERO, URL)
            .await
            .unwrap();
    assert_eq!(owner_approval["changes"]["hidden"], json!([]));
    assert_eq!(
        owner_approval["changes"]["migrations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 3. Publish `dep` as owner, then check rollback summary as `limited`: `force_across` must be
    //    redacted into `rollback_migrations` without leaking `PayrollDb` or `0001_payroll`.
    w.publish(&w.o(), app, dep, PublishDeployment::default())
        .await
        .unwrap();
    let limited_rb =
        w.s.apps
            .publish_changes(&w.l(), app, l1.id, false)
            .await
            .unwrap();
    let rb_raw = serde_json::to_string(&limited_rb).unwrap();
    assert!(!rb_raw.contains("PayrollDb"));
    assert!(!rb_raw.contains(&secret_db.to_string()));
    assert!(!rb_raw.contains("0001_payroll"));
    assert_eq!(limited_rb.changes["force_required"], json!(true));
    assert_eq!(limited_rb.changes["force_across"], json!([]));
    assert!(
        limited_rb.changes["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!({
                "kind": "rollback_migrations",
                "count": 1,
                "ask": "database_manager",
            })),
        "expected hidden rollback_migrations: {}",
        limited_rb.changes["hidden"]
    );

    //    An approval of that rollback keeps the crossed runs as the agent asked for them, as main
    //    does: its reader may approve it, and a page that does not know `hidden` shows only them.
    let Published::ApprovalRequired(rb_req) = w
        .publish(
            &owners_agent,
            app,
            l1.id,
            PublishDeployment {
                force: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected approval");
    };
    let rb_id: Uuid = rb_req["approval"]["id"].as_str().unwrap().parse().unwrap();
    let rb_approval =
        w.s.apps
            .get_approval(&w.l(), app, rb_id, Duration::ZERO, URL)
            .await
            .unwrap();
    assert_eq!(rb_approval["changes"]["force"], json!(true));
    assert_eq!(
        rb_approval["changes"]["force_across"][0]["name"],
        json!("0001_payroll")
    );
    assert!(
        rb_approval["changes"]["hidden"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["kind"] == json!("rollback_migrations")),
        "{rb_approval}"
    );

    // 4. First publish asking `access: public` as `limited` (lacks manage and is a guest):
    //    must report `no_manage`, never leaking `public_apps_approved`.
    let pub_app = w.app(w.shared_folder, "PublicCheck").await;
    let pub_src = w
        .site(
            w.shared_folder,
            "PublicCheckSrc",
            &[
                ("app.yaml", b"runtime: static\naccess: public\n"),
                ("index.html", INDEX),
            ],
        )
        .await;
    let pub_dep = w.preview(&w.o(), pub_app, pub_src).await;
    let pub_summary =
        w.s.apps
            .publish_changes(&w.l(), pub_app, pub_dep, false)
            .await
            .unwrap();
    assert_eq!(
        pub_summary.changes["public_access"]["opens_public"],
        json!(false)
    );
    assert_eq!(
        pub_summary.changes["public_access"]["blocked_reason"],
        json!("no_manage")
    );
}

/// `publishAppDeployment` re-checks `summary_hash`: matching hash publishes, any change since
/// the summary returns `409 summary_stale` and leaves live unchanged.
async fn run_summary_hash_recheck(w: &World) {
    let app = w.app(w.shared_folder, "StaleCheck").await;
    let folder = w
        .site(
            w.shared_folder,
            "StaleSrc",
            &[
                ("app.yaml", b"runtime: static\nsecrets: [API_TOKEN]\n"),
                ("index.html", INDEX),
            ],
        )
        .await;
    w.s.apps
        .set_app_secret(
            &w.o(),
            app,
            "API_TOKEN",
            SetSecretInput {
                value: Some(SecretValue::new("tok-initial")),
                preview: None,
            },
        )
        .await
        .unwrap();

    let dep1 = w.preview(&w.o(), app, folder).await;
    let sum1 =
        w.s.apps
            .publish_changes(&w.o(), app, dep1, false)
            .await
            .unwrap();
    assert!(sum1.summary_hash.as_ref().unwrap().starts_with("blake3:"));

    // Tampered / wrong hash fails with `409 summary_stale`, changing nothing.
    let err = w
        .publish(
            &w.o(),
            app,
            dep1,
            PublishDeployment {
                summary_hash: Some("blake3:00000000".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
    assert_eq!(hint(&err).as_deref(), Some("summary_stale"));
    assert_eq!(w.live(app).await, None);

    // Matching hash succeeds.
    let Published::Live(live1) = w
        .publish(
            &w.o(),
            app,
            dep1,
            PublishDeployment {
                summary_hash: sum1.summary_hash,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected live");
    };
    assert_eq!(w.live(app).await, Some(live1.id));

    // Compute summary for dep2, then publish dep3 first -> dep2's summary_hash is now stale.
    let dep2 = w.preview(&w.o(), app, folder).await;
    let sum2 =
        w.s.apps
            .publish_changes(&w.o(), app, dep2, false)
            .await
            .unwrap();
    let dep3 = w.preview(&w.o(), app, folder).await;
    let Published::Live(live3) = w
        .publish(&w.o(), app, dep3, PublishDeployment::default())
        .await
        .unwrap()
    else {
        panic!("expected live");
    };
    let err = w
        .publish(
            &w.o(),
            app,
            dep2,
            PublishDeployment {
                summary_hash: sum2.summary_hash,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
    assert_eq!(hint(&err).as_deref(), Some("summary_stale"));
    assert_eq!(w.live(app).await, Some(live3.id));

    // What says nothing about the publish changes no hash: a log field that waits for a class.
    let noisy = w.preview(&w.o(), app, folder).await;
    let before =
        w.s.apps
            .publish_changes(&w.o(), app, noisy, false)
            .await
            .unwrap();
    w.s.telemetry
        .fields()
        .record_seen(
            w.team.id,
            app,
            &[(FieldKind::LogField, "visitor_city".into())],
            crate::now(),
        )
        .await
        .unwrap();
    let after =
        w.s.apps
            .publish_changes(&w.o(), app, noisy, false)
            .await
            .unwrap();
    assert_ne!(
        before.changes["unconfirmed_telemetry_fields"],
        after.changes["unconfirmed_telemetry_fields"]
    );
    assert_eq!(before.summary_hash, after.summary_hash);

    // Nobody can work the hash out without the key, also not with everything that it covers.
    let row = w.s.apps.store().get_app(w.team.id, app).await.unwrap();
    let row = row.unwrap();
    let dep = w.s.apps.store().get_deployment(w.team.id, app, noisy).await;
    let dep = dep.unwrap().unwrap();
    let mode = ChangesMode::Review {
        trash_seq: w
            .s
            .apps
            .deps
            .typed
            .last_trash(w.team.id, app)
            .await
            .unwrap(),
        migrations: SummaryMigrations::Read,
    };
    let found =
        w.s.apps
            .compute_publish_changes(&w.o(), &row, &dep, mode)
            .await
            .unwrap();
    let mut open = blake3::Hasher::new();
    open.update(SUMMARY_HASH_VERSION);
    open.update(&canonical(&found.fingerprint));
    assert_ne!(
        after.summary_hash,
        Some(format!("blake3:{}", open.finalize().to_hex()))
    );
    let with_key =
        w.s.apps
            .summary_hash(w.team.id, app, &found.fingerprint)
            .await
            .unwrap();
    assert_eq!(after.summary_hash, Some(with_key));

    // Re-fetching summary gets a fresh hash, and changing a secret invalidates it too.
    let dep4 = w.preview(&w.o(), app, folder).await;
    let sum4 =
        w.s.apps
            .publish_changes(&w.o(), app, dep4, false)
            .await
            .unwrap();
    w.s.apps
        .delete_app_secret(&w.o(), app, "API_TOKEN")
        .await
        .unwrap();
    let err = w
        .publish(
            &w.o(),
            app,
            dep4,
            PublishDeployment {
                summary_hash: sum4.summary_hash,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
    assert_eq!(hint(&err).as_deref(), Some("summary_stale"));
    assert_eq!(w.live(app).await, Some(live3.id));

    // A caller with only `view` on the app is refused `403`, and a share link gets `403 user_required`.
    let viewer =
        w.s.identity
            .upsert_from_login(&login("viewer"))
            .await
            .unwrap();
    let (_, tok) =
        w.s.tenants
            .invite(&w.o(), viewer.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(viewer.id), &tok)
        .await
        .unwrap();
    w.s.sharing
        .add_grant(&w.o(), app, Grantee::User { id: viewer.id }, Role::View)
        .await
        .unwrap();
    let view_err =
        w.s.apps
            .publish_changes(&ctx(w.team.id, viewer.id), app, dep4, false)
            .await
            .unwrap_err();
    assert_eq!(view_err.http_status(), 403);

    let link_ctx = Context {
        tenant: w.team.id,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::ShareLink,
                id: crate::ids::PrincipalId(Uuid::now_v7()),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    };
    let link_err =
        w.s.apps
            .publish_changes(&link_ctx, app, dep4, false)
            .await
            .unwrap_err();
    assert_eq!(link_err.to_api().code, ErrorCode::UserRequired);

    // Changing app settings (public access) also invalidates `summary_hash`.
    w.s.apps
        .set_app_secret(
            &w.o(),
            app,
            "API_TOKEN",
            SetSecretInput {
                value: Some(SecretValue::new("tok-restored")),
                preview: None,
            },
        )
        .await
        .unwrap();
    let sum5 =
        w.s.apps
            .publish_changes(&w.o(), app, dep4, false)
            .await
            .unwrap();
    w.s.apps
        .set_tenant_approval(
            w.team.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    w.s.apps
        .update_settings(
            &w.o(),
            app,
            SettingsInput {
                access: Some(Access::Public),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let err = w
        .publish(
            &w.o(),
            app,
            dep4,
            PublishDeployment {
                summary_hash: sum5.summary_hash,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
    assert_eq!(hint(&err).as_deref(), Some("summary_stale"));
}

/// A preview of a new app in the private folder whose migration makes the table `plants`.
async fn preview_with_tables(w: &World, name: &str) -> (NodeId, NodeId, Uuid) {
    let app = w.app(w.shared_folder, name).await;
    let db = w.database(w.private_folder, &format!("{name}Db")).await;
    let yaml = format!(
        "runtime: static\nbindings:\n  db:\n    node: \"node:{db}\"\n    role: edit\nmigrations:\n  db: migrations\n"
    );
    let src = w
        .site(
            w.shared_folder,
            &format!("{name}Src"),
            &[
                ("app.yaml", yaml.as_bytes()),
                ("index.html", INDEX),
                ("migrations/0001_plants.sql", MIG_PLANTS.as_bytes()),
            ],
        )
        .await;
    let dep = w.preview(&w.o(), app, src).await;
    (app, db, dep)
}

/// Summaries read archives in slots of their own (review of S-107, 1): with all of them taken, a
/// publish still goes through, and a page that skips the migrations gets its answer.
#[tokio::test]
async fn full_summary_slots_never_stop_a_publish() {
    let w = World::from_services(services_memory()).await;
    let (app, _, dep) = preview_with_tables(&w, "Slots").await;
    let apps = &w.s.apps;
    let full = apps.publish_changes(&w.o(), app, dep, false).await.unwrap();
    assert_eq!(full.changes["migrations"].as_array().unwrap().len(), 1);

    let mut held = Vec::new();
    for tenant in [w.team.id, TenantId(Uuid::now_v7())] {
        held.push(
            ArchiveRead::take(tenant, ArchiveUse::Summary)
                .await
                .unwrap(),
        );
    }
    let owner = w.o();
    let waiting = apps.publish_changes(&owner, app, dep, false);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), waiting)
            .await
            .is_err(),
        "a summary waits for a slot"
    );
    let light = apps.publish_changes(&w.o(), app, dep, true).await.unwrap();
    assert_eq!(light.summary_hash, None);
    assert_eq!(light.changes["migrations"], json!([]));
    assert_eq!(
        light.changes["bindings_added"],
        full.changes["bindings_added"]
    );
    let published = w
        .publish(
            &w.o(),
            app,
            dep,
            PublishDeployment {
                summary_hash: full.summary_hash,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(matches!(published, Published::Live(_)));
    drop(held);

    // The summary that gave up while it waited left no slot taken.
    let (app, _, dep) = preview_with_tables(&w, "Again").await;
    let again = apps.publish_changes(&w.o(), app, dep, false).await.unwrap();
    assert_eq!(again.changes["migrations"].as_array().unwrap().len(), 1);
}

/// Nobody approves table changes that the answer cannot show, and the version that is live is no
/// request (review of S-107, N1 and the second review, 3).
#[tokio::test]
async fn an_approval_needs_what_the_page_can_show() {
    let w = World::from_services(services_memory()).await;
    let (app, db, dep) = preview_with_tables(&w, "Trashed").await;
    let agent = w.agent(w.owner).await;
    let Published::ApprovalRequired(req) = w
        .publish(&agent, app, dep, PublishDeployment::default())
        .await
        .unwrap()
    else {
        panic!("expected approval");
    };
    let id: Uuid = req["approval"]["id"].as_str().unwrap().parse().unwrap();
    w.s.nodes.trash(&w.o(), db, None).await.unwrap();
    let decision =
        json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES });
    let err =
        w.s.apps
            .decide_approval(
                &w.s,
                &w.o(),
                app,
                id,
                serde_json::from_value(decision).unwrap(),
                URL,
            )
            .await
            .unwrap_err();
    assert_eq!(err.http_status(), 409, "{err:?}");
    assert!(err.to_string().contains("in the trash"), "{err:?}");

    let live_app = w.app(w.shared_folder, "LiveNow").await;
    let src = w
        .site(
            w.shared_folder,
            "LiveNowSrc",
            &[("app.yaml", b"runtime: static\n"), ("index.html", INDEX)],
        )
        .await;
    let dep = w.preview(&w.o(), live_app, src).await;
    let Published::Live(live) = w
        .publish(&w.o(), live_app, dep, PublishDeployment::default())
        .await
        .unwrap()
    else {
        panic!("expected live");
    };
    let store = w.s.apps.store();
    let row = store.get_app(w.team.id, live_app).await.unwrap().unwrap();
    let live = store
        .get_deployment(w.team.id, live_app, live.id)
        .await
        .unwrap()
        .unwrap();
    let mode = ChangesMode::Approval { force: false };
    let err =
        w.s.apps
            .compute_publish_changes(&agent, &row, &live, mode)
            .await
            .unwrap_err();
    assert_eq!(err.http_status(), 409, "{err:?}");
}

// ---------------------------------------------------------------------------- in-memory runs

#[tokio::test]
async fn every_kind_of_change_table_memory() {
    let w = World::from_services(services_memory()).await;
    run_every_kind_of_change_table(&w).await;
}

#[tokio::test]
async fn fewer_rights_redacts_memory() {
    let w = World::from_services(services_memory()).await;
    run_fewer_rights_redacts(&w).await;
}

#[tokio::test]
async fn summary_hash_recheck_memory() {
    let w = World::from_services(services_memory()).await;
    run_summary_hash_recheck(&w).await;
}

// ---------------------------------------------------------------------------- Postgres runs

#[sqlx::test(migrations = "../../migrations")]
async fn every_kind_of_change_table_postgres(pool: sqlx::PgPool) {
    let w = World::from_services(services_postgres(pool)).await;
    run_every_kind_of_change_table(&w).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn fewer_rights_redacts_postgres(pool: sqlx::PgPool) {
    let w = World::from_services(services_postgres(pool)).await;
    run_fewer_rights_redacts(&w).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn summary_hash_recheck_postgres(pool: sqlx::PgPool) {
    let w = World::from_services(services_postgres(pool)).await;
    run_summary_hash_recheck(&w).await;
}
