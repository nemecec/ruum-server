//! Card L-2 on the in-memory services (with the memory node22 builder and database bindings,
//! as the server has them), and the Postgres setup store (`#[sqlx::test]`). The API-level cases
//! on both backends are `crates/ruum-testkit/tests/templates_setup.rs`.
//!
//! Every refusal test has a positive control in the same test (decision 0006 G).

use super::*;
use crate::actor::{Actor, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::deployments::node22::{Node22, Node22Settings};
use crate::identity::VerifiedLogin;
use crate::ids::{TenantId, UserId};
use crate::journal::{EventType, Journal};
use crate::runtime::{MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage};
use crate::templates::source::{LoadOptions, MemoryTemplateSource, pack_tar_gz};
use crate::templates::{DirTemplateSource, TemplateService};
use crate::tenants::{Tenant, TenantPolicyChange};
use std::path::PathBuf;

fn gallery() -> DirTemplateSource {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../gallery");
    DirTemplateSource::load(&dir, &LoadOptions::default()).expect("the gallery loads")
}

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    member: UserId,
    guest: UserId,
    projects: NodeId,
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
        name: Some(format!("{name} {run}")),
        id_token: None,
    }
}

fn folder(parent: NodeId, name: &str, t: Option<&str>) -> NewNode {
    NewNode {
        parent_id: parent,
        name: name.into(),
        kind: NodeKind::Folder,
        node_type: t.map(str::to_string),
        link: None,
        on_conflict: OnConflict::Fail,
    }
}

/// The services with the gallery, the memory node22 builder and database bindings; a team with
/// an owner, a member and a guest with `edit` on `Projects`.
async fn world() -> World {
    world_with(None).await
}

/// The data cluster's Postgres engine (`RUUM_DBHOST_URL`): required in CI and on the build
/// server (`RUUM_DBENGINE_REQUIRE_POSTGRES`), else the test is skipped.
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
    // The data cluster is shared by every test of the run: the app roles of other tests count
    // against the cluster's app connection budget (as in the W-2d and B-1d tests).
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

/// [`world`] with a Postgres engine for `engine: postgres` manifests (the memory engine runs
/// SQLite's dialect).
async fn world_with(engine: Option<Arc<dyn ruum_dbengine::DatabaseEngine>>) -> World {
    let (mut s, h) = Services::in_memory_with_handles();
    if let Some(engine) = engine {
        use crate::databases::{DatabaseParts, Engines, install};
        let parts = DatabaseParts {
            engines: Engines {
                postgres: Some(engine),
                sqlite: s.database_engines.sqlite.clone(),
            },
            keys: s.tenant_keys.clone(),
            store: h.databases.clone(),
            typed: h.typed.clone(),
            columns: s.databases.deps().columns.clone(),
            masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
            grants: s.databases.deps().grants.clone(),
            queries: s.databases.deps().queries.log.clone(),
        };
        install(&mut s, parts).unwrap();
    }
    let registry = MemoryRegistry::new();
    let usage = Arc::new(MemoryUsage::new());
    let mut parts = crate::apps::AppParts::memory(Some(h.journal.clone()));
    parts.runtime = Arc::new(MemoryDriver::new(registry.clone(), usage.clone()));
    crate::apps::install(&mut s, parts).unwrap();
    s.apps.set_node22(Node22 {
        builder: Arc::new(MemoryBuilder::new(registry, usage)),
        settings: Node22Settings::default(),
        tokens: None,
    });
    crate::apps::install_database_bindings(&s, None);
    s.templates = Arc::new(TemplateService::new(Arc::new(gallery())));
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let member = s
        .identity
        .upsert_from_login(&login("member"))
        .await
        .unwrap();
    let guest = s.identity.upsert_from_login(&login("guest")).await.unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Garden Club".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
    for (who, role) in [(&member, MemberRole::Member), (&guest, MemberRole::Guest)] {
        let (_, token) = s
            .tenants
            .invite(&o, who.email.clone(), role, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(who.id), &token)
            .await
            .unwrap();
    }
    let projects = s
        .nodes
        .create(&o, folder(team.root_node_id, "Projects", None))
        .await
        .unwrap()
        .value
        .id;
    s.sharing
        .add_grant(&o, projects, Grantee::User { id: guest.id }, Role::Edit)
        .await
        .unwrap();
    World {
        s,
        team,
        owner: owner.id,
        member: member.id,
        guest: guest.id,
        projects,
    }
}

impl World {
    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    fn m(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    fn g(&self) -> Context {
        ctx(self.team.id, self.guest)
    }

    async fn agent(&self, user: UserId, subtree: Option<NodeId>, max_role: Role) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &ctx(self.team.id, user),
                NewAgent {
                    name: format!("agent {}", Uuid::now_v7().simple()),
                    description: None,
                    scope: AgentScope {
                        subtree,
                        max_role,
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

    fn req(&self, name: &str) -> InstantiateTemplate {
        InstantiateTemplate {
            parent_id: self.projects,
            name: name.into(),
            version: None,
            placeholders: BTreeMap::new(),
        }
    }

    /// Starts a setup and waits for its end (at most a minute).
    async fn run(&self, c: &Context, template: &str, req: InstantiateTemplate) -> TemplateSetup {
        let first = instantiate_t(&self.s, c, template, req).await.unwrap();
        assert_eq!(first.state, SetupState::Running);
        self.finish(c, first.id).await
    }

    async fn finish(&self, c: &Context, id: Uuid) -> TemplateSetup {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let now = get(&self.s, c, id, Duration::from_secs(5)).await.unwrap();
            if now.state != SetupState::Running {
                return now;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the setup ends: {now:?}"
            );
        }
    }

    async fn child(&self, parent: NodeId, name: &str) -> Option<Node> {
        let page = self
            .s
            .nodes
            .list_children(
                &self.o(),
                parent,
                ChildOrder::Name,
                PageRequest {
                    cursor: None,
                    limit: Some(200),
                },
            )
            .await
            .unwrap();
        page.items.into_iter().find(|n| n.name == name)
    }

    async fn content(&self, id: NodeId) -> Vec<u8> {
        let c = self
            .s
            .transfers
            .open_content(&self.o(), id, None, None)
            .await
            .unwrap();
        let mut out = Vec::new();
        let mut body = c.body;
        while let Some(chunk) = body.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        out
    }

    async fn allow_guests(&self) {
        self.s
            .tenants
            .update(
                &self.o(),
                None,
                Some(TenantPolicyChange {
                    guests_create_resources: Some(true),
                    ..TenantPolicyChange::default()
                }),
            )
            .await
            .unwrap();
    }

    /// A tenant template folder in `parent` with these files (path → bytes).
    async fn tenant_template(&self, parent: NodeId, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let o = self.o();
        let root = self
            .s
            .nodes
            .create(&o, folder(parent, name, Some(super::super::NODE_TYPE)))
            .await
            .unwrap()
            .value
            .id;
        let mut dirs: HashMap<String, NodeId> = HashMap::new();
        for (path, data) in files {
            let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
            let mut at = root;
            let mut sofar = String::new();
            for seg in dir.split('/').filter(|x| !x.is_empty()) {
                sofar = format!("{sofar}/{seg}");
                at = match dirs.get(&sofar) {
                    Some(id) => *id,
                    None => {
                        let id = self
                            .s
                            .nodes
                            .create(&o, folder(at, seg, None))
                            .await
                            .unwrap()
                            .value
                            .id;
                        dirs.insert(sofar.clone(), id);
                        id
                    }
                };
            }
            write_file(&self.s, &o, at, file, Bytes::copy_from_slice(data), None)
                .await
                .unwrap();
        }
        root
    }
}

/// [`instantiate`] with the public origin of the tests.
async fn instantiate_t(
    s: &Services,
    c: &Context,
    template: &str,
    req: InstantiateTemplate,
) -> Result<TemplateSetup> {
    instantiate(s, c, template, req, "https://ruum.test").await
}

fn code<T: std::fmt::Debug>(r: Result<T>) -> (u16, String) {
    match r {
        Err(Error::Api(e)) => (
            e.code.http_status(),
            format!("{} | {}", e.message, e.hint.unwrap_or_default()),
        ),
        other => panic!("expected an API error, got {other:?}"),
    }
}

fn site_archive(title: &str) -> Vec<u8> {
    pack_tar_gz(&[
        ("app.yaml".to_string(), false, &b"runtime: static\n"[..]),
        (
            "index.html".to_string(),
            false,
            format!("<!doctype html><h1>{title}</h1>\n").as_bytes(),
        ),
    ])
    .unwrap()
}

fn states(s: &TemplateSetup) -> Vec<(StepKind, StepState)> {
    s.steps.iter().map(|x| (x.kind, x.state)).collect()
}

// ---------------------------------------------------------------------------- gallery

#[tokio::test]
async fn the_static_site_template_reaches_a_ready_preview() {
    let w = world().await;
    let m = w.m();
    let setup = w.run(&m, "gallery:static-site", w.req("Brochure")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    assert_eq!(
        states(&setup),
        vec![
            (StepKind::File, StepState::Done),
            (StepKind::App, StepState::Done),
            (StepKind::Preview, StepState::Done),
            (StepKind::Grants, StepState::Done),
        ]
    );
    assert_eq!(setup.template_id, "gallery:static-site");
    assert_eq!(setup.template_version, "1.0.0");
    let project = setup.project_id;
    // project.yaml names the template; the archive is copied; its source folder and the
    // template's own manifest are not.
    let py = w.child(project, PROJECT_FILE).await.unwrap();
    let text = String::from_utf8(w.content(py.id).await).unwrap();
    assert!(
        text.contains("\"template_id\": \"gallery:static-site\""),
        "{text}"
    );
    assert!(text.contains("\"version\": \"1.0.0\""), "{text}");
    assert!(w.child(project, "app.tar.gz").await.is_some());
    assert!(w.child(project, "AGENTS.md").await.is_some());
    assert!(
        w.child(project, "app").await.is_none(),
        "the archive's source folder"
    );
    assert!(w.child(project, MANIFEST_FILE).await.is_none());
    // The app has a ready preview made by the caller (the deployer).
    let app = w.child(project, "site").await.unwrap();
    let a = w.s.apps.get(&m, app.id).await.unwrap();
    assert_eq!(a.previews.len(), 1);
    assert_eq!(
        a.previews[0].state,
        crate::apps::store::DeploymentState::Ready
    );
    assert_eq!(a.previews[0].created_by, m.actor);
    // The preview deployed the exact version that the file step copied.
    let archive = w.child(project, "app.tar.gz").await.unwrap();
    assert_eq!(a.previews[0].source.version_id, archive.head_version);
    // `template.instantiated` on the project, at the end.
    let entries =
        w.s.journal
            .node_entries(
                &m,
                project,
                i64::MAX,
                &[EventType::TemplateInstantiated],
                10,
            )
            .await
            .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["setup_id"], json!(setup.id));
    assert_eq!(entries[0].data["open_placeholders"], json!(0));
    assert!(entries[0].data["nodes_created"].as_u64().unwrap() >= 4);
}

#[tokio::test]
async fn the_internal_tool_template_reaches_a_ready_preview() {
    let w = world().await;
    let setup = w
        .run(&w.m(), "gallery:internal-tool", w.req("Files viewer"))
        .await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    assert_eq!(
        states(&setup),
        vec![
            (StepKind::File, StepState::Done),
            (StepKind::Folder, StepState::Done),
            (StepKind::App, StepState::Done),
            (StepKind::Preview, StepState::Done),
            (StepKind::Grants, StepState::Done),
        ]
    );
    let files = w.child(setup.project_id, "Files").await.unwrap();
    assert_eq!(setup.steps[1].node_id, Some(files.id));
}

/// The gallery's "web app + Postgres + sign-in": a database with its migration and the sample
/// data, an app with a preview, an `Issues` folder with issue templates, an open placeholder.
/// The preview declares `app.yaml` migrations, which card W-2d makes possible: with W-2d on
/// `main` the preview must be ready (made strict at the integration of run 25).
#[tokio::test]
async fn the_web_app_postgres_template_makes_a_database_an_app_and_issue_templates() {
    let Some(engine) = pg_engine().await else {
        return;
    };
    let w = world_with(Some(engine)).await;
    let m = w.m();
    let setup = w.run(&m, "gallery:web-app-postgres", w.req("Notes")).await;
    let project = setup.project_id;
    assert_eq!(setup.open_placeholders, vec!["client".to_string()]);
    let kinds: Vec<StepKind> = setup.steps.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec![
            StepKind::File,
            StepKind::Folder,
            StepKind::Database,
            StepKind::App,
            StepKind::Preview,
            StepKind::IssueTemplate,
            StepKind::Grants,
        ]
    );
    for i in [0, 1, 2, 3] {
        assert_eq!(setup.steps[i].state, StepState::Done, "{setup:?}");
    }
    // The database: the migration and the sample data ran, as the caller.
    let db = setup.steps[2].node_id.unwrap();
    let d = w.s.databases.get(&m, db).await.unwrap();
    assert_eq!(d.branch_data, None, "an empty database, not a copy");
    let names: Vec<String> =
        w.s.databases
            .list_migrations(&m, db, PageRequest::default())
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|x| {
                assert_eq!(x.by, m.actor);
                x.name
            })
            .collect();
    assert!(names.contains(&"0001_init".to_string()), "{names:?}");
    assert!(
        names.contains(&SAMPLE_DATA_MIGRATION.to_string()),
        "{names:?}"
    );
    // The preview: ready (W-2d runs its migrations on the database branch).
    let preview = &setup.steps[4];
    assert_eq!(preview.state, StepState::Done, "{setup:?}");
    assert_eq!(setup.state, SetupState::Done);
    assert_eq!(setup.steps[5].state, StepState::Done);
    assert_eq!(setup.steps[6].state, StepState::Done);
    let issues = w.child(project, "Issues").await.unwrap();
    for f in ["bug.yaml", "feature.yaml", "question.yaml"] {
        let n = w.child(issues.id, f).await.unwrap();
        assert_eq!(n.node_type.as_deref(), Some("issue_template"));
    }
}

/// The issue templates step on its own (independent of W-2d): a tenant template with an
/// `issues` folder and a static app.
#[tokio::test]
async fn an_issues_folder_gets_the_gallery_issue_templates() {
    let w = world().await;
    let archive = site_archive("Kit");
    let kit = w
        .tenant_template(
            w.projects,
            "kit",
            &[
                (
                    "template.yaml",
                    b"kind: project\nname: Kit\nversion: \"0\"\nsetup:\n  - folder:\n      path: Issues\n      type: issues\n  - app:\n      name: site\n      archive: site.tar.gz\n",
                ),
                ("site.tar.gz", &archive),
                // Not copied: a report attachment in the issues folder. The template's own
                // project.yaml is the base of the project's (its template_ref is replaced).
                ("Issues/screenshot.png", b"\x89PNG private"),
                ("project.yaml", b"{\"template_ref\": {\"template_id\": \"x\", \"version\": \"0\"}}"),
            ],
        )
        .await;
    let setup = w.run(&w.m(), &kit.to_string(), w.req("From kit")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    // The copied (untyped) Issues folder gets the type its step declares.
    let issues = w.child(setup.project_id, "Issues").await.unwrap();
    assert_eq!(issues.node_type.as_deref(), Some("issues"));
    assert!(
        w.child(issues.id, "screenshot.png").await.is_none(),
        "no attachment"
    );
    let py = w.child(setup.project_id, PROJECT_FILE).await.unwrap();
    let text = String::from_utf8(w.content(py.id).await).unwrap();
    assert!(
        text.contains(&kit.to_string()),
        "the setup's own project.yaml: {text}"
    );
    // A template folder inside an issues folder is refused before anything is written.
    let inbox =
        w.s.nodes
            .create(&w.o(), folder(w.projects, "Inbox", Some("issues")))
            .await
            .unwrap()
            .value
            .id;
    let hidden = w
        .tenant_template(
            inbox,
            "kit",
            &[("template.yaml", b"kind: project\nname: H\nversion: \"0\"\n")],
        )
        .await;
    let (status, msg) =
        code(instantiate_t(&w.s, &w.m(), &hidden.to_string(), w.req("hidden")).await);
    assert_eq!(status, 422, "{msg}");
    assert!(w.child(w.projects, "hidden").await.is_none());
    let bug = w.child(issues.id, "bug.yaml").await.unwrap();
    let text = String::from_utf8(w.content(bug.id).await).unwrap();
    assert!(text.contains("gallery:issue-bug"), "{text}");
    assert!(w.child(issues.id, "error.yaml").await.is_none());
    // The template's version is the head version of its template.yaml.
    let t =
        w.s.templates
            .get(&w.s, &w.m(), &kit.to_string())
            .await
            .unwrap();
    assert_eq!(setup.template_version, t.version);
}

// ---------------------------------------------------------------------------- access

#[tokio::test]
async fn a_template_of_another_tenant_is_a_missing_template() {
    let w = world().await;
    let other =
        w.s.tenants
            .create_team(&Actor::user(w.owner), "Other club".into())
            .await
            .unwrap();
    let oc = ctx(other.id, w.owner);
    let theirs = {
        let root =
            w.s.nodes
                .create(&oc, folder(other.root_node_id, "kit", Some("template")))
                .await
                .unwrap()
                .value
                .id;
        write_file(
            &w.s,
            &oc,
            root,
            MANIFEST_FILE,
            Bytes::from_static(b"kind: project\nname: K\nversion: \"0\"\n"),
            None,
        )
        .await
        .unwrap();
        root
    };
    // The owner of both tenants, in this tenant, with the other tenant's template: 404.
    let (status, _) = code(instantiate_t(&w.s, &w.o(), &theirs.to_string(), w.req("x")).await);
    assert_eq!(status, 404);
    assert!(
        w.child(w.projects, "x").await.is_none(),
        "nothing is written"
    );
    // Control: in its own tenant it works.
    let setup = instantiate_t(
        &w.s,
        &oc,
        &theirs.to_string(),
        InstantiateTemplate {
            parent_id: other.root_node_id,
            ..w.req("x")
        },
    )
    .await
    .unwrap();
    // And a setup of the other tenant is a missing setup here.
    let (status, _) = code(get(&w.s, &w.o(), setup.id, Duration::ZERO).await);
    assert_eq!(status, 404);
    // An unknown gallery slug and an issue template.
    let (status, _) = code(instantiate_t(&w.s, &w.m(), "gallery:nope", w.req("y")).await);
    assert_eq!(status, 404);
    let (status, msg) = code(instantiate_t(&w.s, &w.m(), "gallery:issue-bug", w.req("y")).await);
    assert_eq!(status, 422, "{msg}");
}

#[tokio::test]
async fn a_guest_needs_the_policy_and_a_share_link_is_refused() {
    let w = world().await;
    let (status, msg) = code(instantiate_t(&w.s, &w.g(), "gallery:static-site", w.req("g")).await);
    assert_eq!(status, 403);
    assert!(msg.contains("guests_create_resources"), "{msg}");
    assert!(w.child(w.projects, "g").await.is_none());
    // Its agent too.
    let ga = w.agent(w.guest, None, Role::Manage).await;
    let (status, _) = code(instantiate_t(&w.s, &ga, "gallery:static-site", w.req("g")).await);
    assert_eq!(status, 403);
    // Control: with the policy, the guest (edit on Projects) makes the project.
    w.allow_guests().await;
    let setup = w.run(&w.g(), "gallery:static-site", w.req("g")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    // A share-link bearer calls neither operation.
    let mut link = w.m();
    link.actor.actor.kind = PrincipalKind::ShareLink;
    let (status, _) = code(instantiate_t(&w.s, &link, "gallery:static-site", w.req("l")).await);
    assert_eq!(status, 403);
    let (status, _) = code(get(&w.s, &link, setup.id, Duration::ZERO).await);
    assert_eq!(status, 403);
}

#[tokio::test]
async fn an_agent_works_within_its_scope_only() {
    let w = world().await;
    let private =
        w.s.nodes
            .create(&w.o(), folder(w.team.root_node_id, "Private", None))
            .await
            .unwrap()
            .value
            .id;
    // Scope Projects, max_role edit: the agent benchmark's first step.
    let a = w.agent(w.member, Some(w.projects), Role::Edit).await;
    let setup = w.run(&a, "gallery:static-site", w.req("by agent")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    assert_eq!(setup.created_by, a.actor);
    // Its user reads the setup; an agent of another scope does not.
    get(&w.s, &w.m(), setup.id, Duration::ZERO).await.unwrap();
    let out = w.agent(w.member, Some(private), Role::Manage).await;
    let (status, _) = code(get(&w.s, &out, setup.id, Duration::ZERO).await);
    assert_eq!(status, 404);
    // A template with a database needs manage: refused before anything is written.
    let (status, msg) =
        code(instantiate_t(&w.s, &a, "gallery:web-app-postgres", w.req("db by agent")).await);
    assert_eq!(status, 403, "{msg}");
    assert!(w.child(w.projects, "db by agent").await.is_none());
    // Outside its scope: refused, nothing written.
    let (status, _) = code(instantiate_t(&w.s, &out, "gallery:static-site", w.req("out")).await);
    assert_eq!(status, 404);
    // Scope view: refused (403: it sees Projects).
    let v = w.agent(w.member, Some(w.projects), Role::View).await;
    let (status, _) = code(instantiate_t(&w.s, &v, "gallery:static-site", w.req("view")).await);
    assert_eq!(status, 403);
    assert!(w.child(w.projects, "out").await.is_none());
    assert!(w.child(w.projects, "view").await.is_none());
}

#[tokio::test]
async fn placeholders_give_only_grants_the_caller_may_give() {
    let w = world().await;
    w.allow_guests().await;
    let archive = site_archive("P");
    let manifest = b"kind: project\nname: P\nversion: \"0\"\nsetup:\n  - app:\n      name: site\n      archive: site.tar.gz\nplaceholders:\n  client:\n    description: The client\n    role: comment\n  boss:\n    description: Runs it\n    role: manage\n  approver:\n    description: Approves\n    app_role: approver\n    on: site\n";
    let kit = w
        .tenant_template(
            w.projects,
            "pkit",
            &[("template.yaml", manifest), ("site.tar.gz", &archive)],
        )
        .await
        .to_string();
    let member = Grantee::User { id: w.member };
    let with = |name: &str, fill: &[(&str, Grantee)]| InstantiateTemplate {
        placeholders: fill
            .iter()
            .map(|(k, g)| (k.to_string(), vec![g.clone()]))
            .collect(),
        ..w.req(name)
    };
    // An unknown placeholder and an app role placeholder with grantees: 422, nothing written.
    let (status, msg) =
        code(instantiate_t(&w.s, &w.g(), &kit, with("a", &[("nope", member.clone())])).await);
    assert_eq!(status, 422, "{msg}");
    let (status, msg) = code(
        instantiate_t(
            &w.s,
            &w.g(),
            &kit,
            with("a", &[("approver", member.clone())]),
        )
        .await,
    );
    assert_eq!(status, 422, "{msg}");
    assert!(w.child(w.projects, "a").await.is_none());
    // The guest (edit) cannot give manage: the grants step fails, no grant exists.
    let setup = w
        .run(&w.g(), &kit, with("b", &[("boss", member.clone())]))
        .await;
    assert_eq!(setup.state, SetupState::Failed, "{setup:?}");
    let last = setup.steps.last().unwrap();
    assert_eq!(
        (last.kind, last.state),
        (StepKind::Grants, StepState::Failed)
    );
    let grants =
        w.s.sharing
            .list_grants(&w.o(), setup.project_id, PageRequest::default())
            .await
            .unwrap();
    assert!(
        !grants
            .items
            .iter()
            .any(|g| g.inherited_from.is_none() && g.role == Role::Manage),
        "no manage grant"
    );
    // Control: comment is within the guest's right; the other placeholders stay open.
    let setup = w
        .run(&w.g(), &kit, with("c", &[("client", member.clone())]))
        .await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    assert_eq!(
        setup.open_placeholders,
        vec!["approver".to_string(), "boss".to_string()]
    );
    let grants =
        w.s.sharing
            .list_grants(&w.o(), setup.project_id, PageRequest::default())
            .await
            .unwrap();
    assert!(
        grants
            .items
            .iter()
            .any(|g| g.inherited_from.is_none() && g.role == Role::Comment && g.grantee == member)
    );
}

// ---------------------------------------------------------------------------- rules

/// Mutation "sample data copied as full": a database in a tenant template folder is never
/// copied (its data would be full); databases come only from `database` steps, made empty.
#[tokio::test]
async fn the_copy_never_takes_a_database_of_the_template() {
    let w = world().await;
    let archive = site_archive("D");
    let kit = w
        .tenant_template(
            w.projects,
            "dkit",
            &[
                (
                    "template.yaml",
                    b"kind: project\nname: D\nversion: \"0\"\nsetup:\n  - database:\n      name: fresh-db\n      manifest: db/manifest.yaml\n",
                ),
                ("db/manifest.yaml", b"engine: sqlite\nversion: \"3\"\nplan: shared-small\n"),
                ("notes.txt", b"kept"),
                ("site.tar.gz", &archive),
            ],
        )
        .await;
    // A database with data inside the template folder.
    let full =
        w.s.databases
            .create(
                &w.o(),
                CreateDatabase {
                    parent_id: kit,
                    name: "real-data".into(),
                    manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap();
    assert_eq!(full.value.node.kind, NodeKind::Typed);
    let setup = w.run(&w.m(), &kit.to_string(), w.req("copied")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    assert!(w.child(setup.project_id, "notes.txt").await.is_some());
    assert!(
        w.child(setup.project_id, "real-data").await.is_none(),
        "never copied"
    );
    let fresh = w.child(setup.project_id, "fresh-db").await.unwrap();
    let d = w.s.databases.get(&w.m(), fresh.id).await.unwrap();
    assert_eq!(d.branch_data, None);
    assert_eq!(d.branch_of, None);
}

/// Mutation "the app step skips the deployer check": the preview goes through
/// `createAppDeployment` as the caller, so a binding to a database the caller cannot edit is
/// refused (`binding_not_allowed`), and nothing deploys.
#[tokio::test]
async fn the_preview_keeps_the_deployer_check() {
    let w = world().await;
    w.allow_guests().await;
    let pg = json!({ "engine": "postgres", "version": "17", "plan": "shared-small" });
    // A database outside Projects that the guest cannot see, and one in Projects that the
    // guest (edit on Projects) may bind.
    let secret =
        w.s.nodes
            .create(&w.o(), folder(w.team.root_node_id, "Secret", None))
            .await
            .unwrap()
            .value
            .id;
    for (parent, name) in [(secret, "ledger"), (w.projects, "open-ledger")] {
        let db =
            w.s.databases
                .create(
                    &w.o(),
                    CreateDatabase {
                        parent_id: parent,
                        name: name.into(),
                        manifest: pg.clone(),
                        source: None,
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await
                .unwrap()
                .value
                .node
                .id;
        // Ready before a binding resolves to it.
        for _ in 0..200 {
            if w.s.databases.get(&w.o(), db).await.unwrap().status.state
                == crate::providers::ProviderState::Ready
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    // The app is `Projects/<project>/site`: `..` is the project folder.
    let kit = |name: &'static str, target: &'static str| {
        let w = &w;
        async move {
            let app_yaml = format!(
                "runtime: node22\nstart: node server.js\nbindings:\n  db:\n    node: {target}\n    role: edit\n"
            );
            let archive = pack_tar_gz(&[
                ("app.yaml".to_string(), false, app_yaml.as_bytes()),
                (
                    "server.js".to_string(),
                    false,
                    &b"require('http').createServer((q, s) => s.end('hi')).listen(process.env.PORT)\n"[..],
                ),
            ])
            .unwrap();
            w.tenant_template(
                w.projects,
                name,
                &[
                    (
                        "template.yaml",
                        b"kind: project\nname: B\nversion: \"0\"\nsetup:\n  - app:\n      name: site\n      archive: site.tar.gz\n",
                    ),
                    ("site.tar.gz", &archive),
                ],
            )
            .await
            .to_string()
        }
    };
    let hidden = kit("hidden kit", "../../../Secret/ledger").await;
    let preview_of = |setup: &TemplateSetup| {
        setup
            .steps
            .iter()
            .find(|s| s.kind == StepKind::Preview)
            .cloned()
            .unwrap()
    };
    let setup = w.run(&w.g(), &hidden, w.req("bound")).await;
    assert_eq!(setup.state, SetupState::Failed, "{setup:?}");
    let preview = preview_of(&setup);
    assert_eq!(preview.state, StepState::Failed);
    assert!(
        preview
            .message
            .clone()
            .unwrap_or_default()
            .contains("binding_not_allowed"),
        "{preview:?}"
    );
    let app = w.child(setup.project_id, "site").await.unwrap();
    let a = w.s.apps.get(&w.o(), app.id).await.unwrap();
    assert!(
        a.previews.is_empty(),
        "nothing deployed: {:?}",
        preview.message
    );
    // Control: the same guest with a database of the new project (its own database step)
    // gets past both binding checks. A binding outside the project (`../../open-ledger`, a
    // database the guest may edit) is refused by the template's binding check since review
    // L-2 change 1: `a_template_app_binds_only_nodes_of_its_project`.
    let app_yaml = "runtime: node22\nstart: node server.js\nbindings:\n  db:\n    node: ../own-db\n    role: edit\n";
    let archive = pack_tar_gz(&[
        ("app.yaml".to_string(), false, app_yaml.as_bytes()),
        (
            "server.js".to_string(),
            false,
            &b"require('http').createServer((q, s) => s.end('hi')).listen(process.env.PORT)\n"[..],
        ),
    ])
    .unwrap();
    let open = w
        .tenant_template(
            w.projects,
            "open kit",
            &[
                (
                    "template.yaml",
                    b"kind: project\nname: B\nversion: \"0\"\nsetup:\n  - database:\n      name: own-db\n      manifest: db/manifest.yaml\n  - app:\n      name: site\n      archive: site.tar.gz\n",
                ),
                (
                    "db/manifest.yaml",
                    b"engine: postgres\nversion: \"17\"\nplan: shared-small\n",
                ),
                ("site.tar.gz", &archive),
            ],
        )
        .await
        .to_string();
    let setup = w.run(&w.g(), &open, w.req("bound open")).await;
    let preview = preview_of(&setup);
    assert!(
        !preview
            .message
            .clone()
            .unwrap_or_default()
            .contains("binding_not_allowed"),
        "{preview:?}"
    );
    assert_ne!(preview.state, StepState::Skipped, "{setup:?}");
}

#[tokio::test]
async fn a_failed_step_keeps_what_the_earlier_steps_made() {
    let w = world().await;
    let kit = w
        .tenant_template(
            w.projects,
            "fkit",
            &[(
                "template.yaml",
                b"kind: project\nname: F\nversion: \"0\"\nsetup:\n  - folder:\n      path: Docs/Notes\n  - app:\n      name: site\n      archive: missing.tar.gz\n  - folder:\n      path: Later\n",
            )],
        )
        .await;
    let setup = w.run(&w.m(), &kit.to_string(), w.req("half")).await;
    assert_eq!(setup.state, SetupState::Failed);
    assert_eq!(
        states(&setup),
        vec![
            (StepKind::File, StepState::Done),
            (StepKind::Folder, StepState::Done),
            (StepKind::App, StepState::Done),
            (StepKind::Preview, StepState::Failed),
            (StepKind::Folder, StepState::Skipped),
            (StepKind::Grants, StepState::Skipped),
        ]
    );
    assert!(
        setup.steps[3]
            .message
            .as_deref()
            .unwrap()
            .contains("missing.tar.gz")
    );
    let docs = w.child(setup.project_id, "Docs").await.unwrap();
    assert!(w.child(docs.id, "Notes").await.is_some(), "no rollback");
    assert!(w.child(setup.project_id, "Later").await.is_none());
}

#[tokio::test]
async fn the_body_is_checked_before_anything_is_written() {
    let w = world().await;
    let m = w.m();
    let (status, _) = code(
        instantiate_t(
            &w.s,
            &m,
            "gallery:static-site",
            InstantiateTemplate {
                version: Some("9.9.9".into()),
                ..w.req("v")
            },
        )
        .await,
    );
    assert_eq!(status, 422);
    let (status, _) = code(instantiate_t(&w.s, &m, "gallery:static-site", w.req("a/b")).await);
    assert_eq!(status, 422);
    assert!(w.child(w.projects, "v").await.is_none());
    // A name clash: 409.
    w.run(&m, "gallery:static-site", w.req("same")).await;
    let (status, _) = code(instantiate_t(&w.s, &m, "gallery:static-site", w.req("same")).await);
    assert_eq!(status, 409);
    // The newest version given explicitly works.
    let s = instantiate_t(
        &w.s,
        &m,
        "gallery:static-site",
        InstantiateTemplate {
            version: Some("1.0.0".into()),
            ..w.req("v")
        },
    )
    .await
    .unwrap();
    w.finish(&m, s.id).await;
}

// ---------------------------------------------------------------------------- wait, restart

#[tokio::test]
async fn wait_returns_early_on_a_step_change() {
    let w = world().await;
    let m = w.m();
    let first = instantiate_t(&w.s, &m, "gallery:static-site", w.req("waiting"))
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    let next = get(&w.s, &m, first.id, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the hold ends at the change"
    );
    assert!(next.steps != first.steps || next.state != first.state);
    // A finished setup answers at once.
    let done = w.finish(&m, first.id).await;
    let started = tokio::time::Instant::now();
    let again = get(&w.s, &m, first.id, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(again, done);
}

/// A restarted server does not continue a setup: the sweeper fails a setup that is still
/// running long after its start, and leaves a young one alone.
#[tokio::test]
async fn the_sweeper_fails_setups_without_a_runner() {
    let journal = Arc::new(crate::journal::memory::MemoryJournal::default());
    let store = MemorySetupStore::new(Some(journal));
    let t = TenantId::new();
    let row = |id: Uuid| SetupRow {
        tenant_id: t,
        id,
        template_id: "gallery:static-site".into(),
        template_version: "1.0.0".into(),
        project_node_id: NodeId::new(),
        state: SetupState::Running,
        steps: vec![
            Step {
                state: StepState::Done,
                ..step("template files", StepKind::File)
            },
            Step {
                state: StepState::Running,
                ..step("site", StepKind::App)
            },
            step("site preview", StepKind::Preview),
        ],
        open_placeholders: vec![],
        created_by: Actor::user(UserId::new()),
        created_at: crate::now(),
        finished_at: None,
    };
    let (old, young) = (Uuid::now_v7(), Uuid::now_v7());
    store.insert(&row(old)).await.unwrap();
    store.insert(&row(young)).await.unwrap();
    store.backdate(t, old, crate::now() - time::Duration::hours(1));
    assert_eq!(sweep_stale(&store).await.unwrap(), 1);
    let o = store.get(t, old).await.unwrap().unwrap();
    assert_eq!(o.state, SetupState::Failed);
    assert_eq!(
        o.steps.iter().map(|s| s.state).collect::<Vec<_>>(),
        vec![StepState::Done, StepState::Failed, StepState::Skipped]
    );
    assert_eq!(o.steps[1].message.as_deref(), Some(STALE_MESSAGE));
    assert!(o.finished_at.is_some());
    assert_eq!(
        store.get(t, young).await.unwrap().unwrap().state,
        SetupState::Running
    );
    // A late save of the old runner changes nothing.
    let c = ctx(t, UserId::new());
    assert!(!store.save(&c, old, &[], None).await.unwrap());
    assert_eq!(store.get(t, old).await.unwrap().unwrap().steps, o.steps);
}

#[test]
fn the_plan_follows_the_manifest() {
    let m = json!({
        "kind": "project", "name": "x", "version": "1",
        "setup": [
            { "folder": { "path": "Issues", "type": "issues" } },
            { "folder": { "path": "Saved", "type": "smart_folder" } },
            { "app": { "name": "a", "archive": "a.tar.gz", "preview": false } },
            { "app": { "name": "b", "archive": "src/b.tar.gz" } }
        ]
    });
    let (actions, steps, folders) = plan_steps(&m);
    assert_eq!(actions.len(), steps.len());
    assert_eq!(
        steps.iter().map(|s| s.kind).collect::<Vec<_>>(),
        vec![
            StepKind::File,
            StepKind::Folder,
            StepKind::SmartFolder,
            StepKind::App,
            StepKind::App,
            StepKind::Preview,
            StepKind::IssueTemplate,
            StepKind::Grants,
        ]
    );
    assert_eq!(folders, vec!["a".to_string(), "src/b".to_string()]);
}

#[test]
fn a_memory_gallery_template_plans_too() {
    // The memory source carries no files; the plan comes from the manifest alone.
    let t = MemoryTemplateSource::new(vec![crate::templates::GalleryTemplate {
        slug: "tiny".into(),
        manifest: json!({ "kind": "project", "name": "Tiny", "version": "1.0.0" }),
        files: BTreeMap::new(),
    }])
    .unwrap();
    let g = crate::templates::TemplateSource::get(&t, "tiny").unwrap();
    let (_, steps, _) = plan_steps(&g.manifest);
    assert_eq!(
        steps.iter().map(|s| s.kind).collect::<Vec<_>>(),
        vec![StepKind::File, StepKind::Grants]
    );
}

// ---------------------------------------------------------------------------- postgres

/// A tenant with its root folder and one project folder (as the system).
async fn seed_pg_tenant(pool: &sqlx::PgPool) -> (TenantId, NodeId) {
    let (t, u, root, project) = (TenantId::new(), UserId::new(), NodeId::new(), NodeId::new());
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
    for (id, parent) in [(root, None), (project, Some(root))] {
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
             created_by, updated_kind, updated_by) \
             values ($1, $2, $3, $4, 'folder', $5, 'user', $5, 'user', $5)",
        )
        .bind(id)
        .bind(t)
        .bind(parent)
        .bind(id.to_string())
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    (t, project)
}

/// The Postgres store: insert, read (tenant filter), save with the journal entry at the end, no
/// change after the end, and the sweep of every tenant.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_setup_store(pool: sqlx::PgPool) {
    let (t, node) = seed_pg_tenant(&pool).await;
    let (t2, node2) = seed_pg_tenant(&pool).await;
    let store = PgSetupStore::new(pool.clone());
    let user = UserId::new();
    let row = |tenant: TenantId, project: NodeId| SetupRow {
        tenant_id: tenant,
        id: Uuid::now_v7(),
        template_id: "gallery:web-app-postgres".into(),
        template_version: "1.0.0".into(),
        project_node_id: project,
        state: SetupState::Running,
        steps: vec![
            Step {
                state: StepState::Running,
                ..step("template files", StepKind::File)
            },
            step("app-db", StepKind::Database),
        ],
        open_placeholders: vec!["client".into()],
        created_by: Actor {
            actor: PrincipalRef::user(user),
            on_behalf_of: None,
        },
        created_at: crate::now(),
        finished_at: None,
    };
    let a = row(t, node);
    store.insert(&a).await.unwrap();
    let back = store.get(t, a.id).await.unwrap().unwrap();
    assert_eq!(back.steps, a.steps);
    assert_eq!(back.open_placeholders, a.open_placeholders);
    assert_eq!(back.created_by, a.created_by);
    assert_eq!(back.state, SetupState::Running);
    // Another tenant does not see it.
    assert!(store.get(t2, a.id).await.unwrap().is_none());
    // A step change, then the end with the journal entry.
    let c = ctx(t, user);
    let mut steps = a.steps.clone();
    steps[0].state = StepState::Done;
    steps[1].state = StepState::Running;
    assert!(store.save(&c, a.id, &steps, None).await.unwrap());
    assert_eq!(store.get(t, a.id).await.unwrap().unwrap().steps, steps);
    steps[1].state = StepState::Done;
    steps[1].node_id = Some(NodeId::new());
    let end = SetupEnd {
        state: SetupState::Done,
        entry: Some(json!({
            "setup_id": a.id, "template_id": a.template_id, "template_version": "1.0.0",
            "nodes_created": 3, "open_placeholders": 1
        })),
    };
    assert!(store.save(&c, a.id, &steps, Some(end)).await.unwrap());
    let done = store.get(t, a.id).await.unwrap().unwrap();
    assert_eq!(done.state, SetupState::Done);
    assert!(done.finished_at.is_some());
    let entries = crate::journal::postgres::PgJournal::new(pool.clone())
        .node_entries(&c, node, i64::MAX, &[EventType::TemplateInstantiated], 10)
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    // Nothing changes after the end.
    assert!(!store.save(&c, a.id, &a.steps, None).await.unwrap());
    // The sweep: an old running setup of another tenant fails; a young one stays.
    let old = row(t2, node2);
    let young = row(t2, node2);
    store.insert(&old).await.unwrap();
    store.insert(&young).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("update template_setups set created_at = now() - interval '2 hours' where id = $1")
        .bind(old.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(sweep_stale(&store).await.unwrap(), 1);
    let o = store.get(t2, old.id).await.unwrap().unwrap();
    assert_eq!(o.state, SetupState::Failed);
    assert_eq!(o.steps[0].state, StepState::Failed);
    assert_eq!(o.steps[0].message.as_deref(), Some(STALE_MESSAGE));
    assert_eq!(o.steps[1].state, StepState::Skipped);
    assert_eq!(
        store.get(t2, young.id).await.unwrap().unwrap().state,
        SetupState::Running
    );
    assert_eq!(
        store.get(t, a.id).await.unwrap().unwrap().state,
        SetupState::Done
    );
    // The cap (review L-2 change 3): the count is per tenant, the capped write refuses at the
    // cap and writes nothing.
    assert_eq!(store.count_running(t2).await.unwrap(), 1);
    assert_eq!(store.count_running(t).await.unwrap(), 0);
    assert!(store.insert_within(&row(t2, node2), 2).await.unwrap());
    let over = row(t2, node2);
    assert!(!store.insert_within(&over, 2).await.unwrap());
    assert!(store.get(t2, over.id).await.unwrap().is_none());
    assert_eq!(store.count_running(t2).await.unwrap(), 2);
    assert!(store.insert_within(&row(t, node), 1).await.unwrap());
}

/// Kimi round 2: a `folder` step with `from` copies by the template copy's rules, never by the
/// generic copy (which copies a database with its data): a database that is in the `from`
/// folder of the project by the time the step runs stays where it is.
#[tokio::test]
async fn a_folder_from_step_never_copies_a_database() {
    let w = world().await;
    let o = w.o();
    let project =
        w.s.nodes
            .create(&o, folder(w.projects, "P", None))
            .await
            .unwrap()
            .value
            .id;
    let source =
        w.s.nodes
            .create(&o, folder(project, "Source", None))
            .await
            .unwrap()
            .value
            .id;
    write_file(
        &w.s,
        &o,
        source,
        "notes.txt",
        Bytes::from_static(b"kept"),
        None,
    )
    .await
    .unwrap();
    w.s.databases
        .create(
            &o,
            CreateDatabase {
                parent_id: source,
                name: "production".into(),
                manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
                source: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap();
    let path = w.s.nodes.path_of(&o, project).await.unwrap();
    let (dest, _) = ensure_folder(&w.s, &o, project, &path, "Dest", None, Some("Source"))
        .await
        .unwrap();
    assert!(w.child(dest, "notes.txt").await.is_some());
    assert!(w.child(dest, "production").await.is_none(), "never copied");
}

/// Kimi round 2: a template folder that is itself named `.agents` is refused, like one inside.
#[tokio::test]
async fn a_template_named_agents_is_refused() {
    let w = world().await;
    let kit = w
        .tenant_template(
            w.projects,
            ".agents",
            &[
                ("template.yaml", b"kind: project\nname: A\nversion: \"0\"\n"),
                ("memory.md", b"private agent memory"),
            ],
        )
        .await;
    let (status, msg) =
        code(instantiate_t(&w.s, &w.m(), &kit.to_string(), w.req("from agents")).await);
    assert_eq!(status, 422, "{msg}");
    assert!(w.child(w.projects, "from agents").await.is_none());
}

/// Kimi round 3: grantees are checked before anything is written; a migration inside an
/// excluded folder of a tenant template is never read; the archive's source folder and the
/// declared folder types match paths without case.
#[tokio::test]
async fn round_three_rules() {
    let w = world().await;
    // A bad email address: 422 and nothing written.
    let req = InstantiateTemplate {
        placeholders: [(
            "client".to_string(),
            vec![Grantee::Email {
                email: "not an address".into(),
            }],
        )]
        .into_iter()
        .collect(),
        ..w.req("bad email")
    };
    let (status, msg) = code(instantiate_t(&w.s, &w.m(), "gallery:web-app-postgres", req).await);
    assert_eq!(status, 422, "{msg}");
    assert!(w.child(w.projects, "bad email").await.is_none());
    // A migration folder inside `.agents` of a tenant template: the database step refuses it.
    let kit = w
        .tenant_template(
            w.projects,
            "akit",
            &[
                (
                    "template.yaml",
                    b"kind: project\nname: A\nversion: \"0\"\nsetup:\n  - database:\n      name: data\n      manifest: db/manifest.yaml\n      migrations: .agents/sql\n",
                ),
                ("db/manifest.yaml", b"engine: sqlite\nversion: \"3\"\nplan: shared-small\n"),
                (".agents/sql/0001_x.sql", b"create table x (id integer);\n"),
            ],
        )
        .await;
    let setup = w.run(&w.m(), &kit.to_string(), w.req("agents sql")).await;
    assert_eq!(setup.state, SetupState::Failed, "{setup:?}");
    let db = setup
        .steps
        .iter()
        .find(|s| s.kind == StepKind::Database)
        .unwrap();
    assert!(
        db.message.as_deref().unwrap().contains("never used"),
        "{db:?}"
    );
    // Case: a source folder `App` of the archive `app.tar.gz` is not copied.
    let archive = site_archive("Case");
    let kit = w
        .tenant_template(
            w.projects,
            "ckit",
            &[
                (
                    "template.yaml",
                    b"kind: project\nname: C\nversion: \"0\"\nsetup:\n  - app:\n      name: site\n      archive: app.tar.gz\n",
                ),
                ("app.tar.gz", &archive),
                ("App/.env", b"SECRET=1"),
            ],
        )
        .await;
    let setup = w.run(&w.m(), &kit.to_string(), w.req("case")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    assert!(w.child(setup.project_id, "App").await.is_none());
}

/// Kimi round 4: a `folder` step never copies `from` a folder whose files are never copied.
#[tokio::test]
async fn a_folder_from_step_never_copies_an_excluded_folder() {
    let w = world().await;
    let o = w.o();
    let project =
        w.s.nodes
            .create(&o, folder(w.projects, "P", None))
            .await
            .unwrap()
            .value
            .id;
    let inbox =
        w.s.nodes
            .create(&o, folder(project, "Inbox", Some("issues")))
            .await
            .unwrap()
            .value
            .id;
    write_file(
        &w.s,
        &o,
        inbox,
        "report.png",
        Bytes::from_static(b"private"),
        None,
    )
    .await
    .unwrap();
    let path = w.s.nodes.path_of(&o, project).await.unwrap();
    let r = ensure_folder(&w.s, &o, project, &path, "Copy", None, Some("Inbox")).await;
    assert!(r.is_err(), "{r:?}");
    assert!(w.child(project, "Copy").await.is_none());
}

// ---------------------------------------------------------------------------- review L-2

/// A runner of `template` for a project folder `project_name` in `parent`, built by hand, so a
/// test can act between two steps (`run_action`).
async fn hand_runner(
    w: &World,
    c: &Context,
    template: &str,
    parent: NodeId,
    project_name: &str,
) -> (Runner, String) {
    let (origin, manifest, version) = match TemplateRef::parse(template).unwrap() {
        TemplateRef::Gallery(slug) => {
            let t = w.s.templates.source().get(&slug).unwrap();
            let v = t.version().to_string();
            let m = t.manifest.clone();
            (Origin::Gallery(t), m, v)
        }
        TemplateRef::Node(node) => {
            let folder = super::super::template_folder(&w.s, c, node).await.unwrap();
            let path = w.s.nodes.path_of(c, folder.id).await.unwrap();
            let (m, v) = super::super::read_manifest(&w.s, c, &folder, Some(&path))
                .await
                .unwrap()
                .ok()
                .unwrap();
            (
                Origin::Tenant {
                    folder: Box::new(folder),
                    path,
                },
                m,
                v.to_string(),
            )
        }
    };
    let (actions, steps, archive_folders) = plan_steps(&manifest);
    let project =
        w.s.nodes
            .create(c, folder(parent, project_name, None))
            .await
            .unwrap()
            .value;
    let project_path = w.s.nodes.path_of(c, project.id).await.unwrap();
    let n = steps.len();
    let runner = Runner {
        s: w.s.clone(),
        ctx: c.clone(),
        id: Uuid::now_v7(),
        project,
        steps,
        made: vec![None; n],
        nodes_created: 1,
        open: 0,
        current: 0,
        public_url: "https://ruum.test".into(),
        archives: HashMap::new(),
        plan: Plan {
            origin,
            actions,
            filled: Vec::new(),
            template_id: template.to_string(),
            template_version: version,
            archive_folders,
        },
    };
    (runner, project_path)
}

/// An archive of a node22 app whose `app.yaml` has this `bindings:` block.
fn bound_archive(bindings: &str) -> Vec<u8> {
    let app_yaml = format!("runtime: node22\nstart: node server.js\nbindings:\n{bindings}");
    pack_tar_gz(&[
        ("app.yaml".to_string(), false, app_yaml.as_bytes()),
        (
            "server.js".to_string(),
            false,
            &b"require('http').createServer((q, s) => s.end('hi')).listen(process.env.PORT)\n"[..],
        ),
    ])
    .unwrap()
}

#[test]
fn a_binding_inside_the_project_is_a_relative_path_that_never_leaves_it() {
    for ok in ["../app-db", "../Files", "../a/../b", "./../x", "../x/./y"] {
        assert!(
            binding_inside_project(&json!({ "node": ok, "role": "view" })),
            "{ok}"
        );
    }
    for bad in [
        "/Projects/x",
        "node:0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
        "../../x",
        "../../brochure/x",
        "..",
        "../..",
        "../a/../../x",
        "",
    ] {
        assert!(
            !binding_inside_project(&json!({ "node": bad, "role": "view" })),
            "{bad}"
        );
    }
    // An API binding, and a binding without a node.
    assert!(!binding_inside_project(
        &json!({ "node": "../app", "api": "orders", "scopes": ["orders.read"] })
    ));
    assert!(!binding_inside_project(&json!({ "role": "view" })));
}

/// Review L-2 change 1 (confused deputy): a template's app binds only nodes of the new project.
/// An absolute path, `node:<uuid>`, a `..` path that leaves the project and an API binding each
/// fail the preview with nothing deployed, even where the caller has the right on the target.
#[tokio::test]
async fn a_template_app_binds_only_nodes_of_its_project() {
    let w = world().await;
    let m = w.m();
    // A folder the member may read: the deployer check alone would let it through.
    let ledger =
        w.s.nodes
            .create(&w.o(), folder(w.projects, "ledger", None))
            .await
            .unwrap()
            .value
            .id;
    let cases = [
        (
            "absolute",
            "  f:\n    node: /Projects/ledger\n    role: view\n".to_string(),
        ),
        (
            "by id",
            format!("  f:\n    node: node:{ledger}\n    role: view\n"),
        ),
        (
            "up",
            "  f:\n    node: ../../ledger\n    role: view\n".to_string(),
        ),
        (
            "api",
            "  f:\n    node: ../site\n    api: orders\n    scopes: [orders.read]\n".to_string(),
        ),
    ];
    for (label, bindings) in cases {
        let archive = bound_archive(&bindings);
        let kit = w
            .tenant_template(
                w.projects,
                &format!("kit {label}"),
                &[
                    (
                        "template.yaml",
                        b"kind: project\nname: B\nversion: \"0\"\nsetup:\n  - app:\n      name: site\n      archive: site.tar.gz\n",
                    ),
                    ("site.tar.gz", &archive),
                ],
            )
            .await;
        let setup = w
            .run(&m, &kit.to_string(), w.req(&format!("p {label}")))
            .await;
        assert_eq!(setup.state, SetupState::Failed, "{label}: {setup:?}");
        let preview = setup
            .steps
            .iter()
            .find(|s| s.kind == StepKind::Preview)
            .unwrap();
        assert_eq!(preview.state, StepState::Failed, "{label}");
        let msg = preview.message.clone().unwrap_or_default();
        assert!(msg.contains("outside the new project"), "{label}: {msg}");
        let app = w.child(setup.project_id, "site").await.unwrap();
        assert!(
            w.s.apps
                .get(&w.o(), app.id)
                .await
                .unwrap()
                .previews
                .is_empty(),
            "{label}: nothing deployed"
        );
    }
    // Control: a binding to a folder of the new project deploys (the gallery's internal tool
    // binds `../Files`).
    let setup = w.run(&m, "gallery:internal-tool", w.req("tool")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
}

/// Kimi review L-2, 1: the preview deploys the exact archive version that the file step copied,
/// so an editor who replaces the archive between the copy and the preview changes nothing.
#[tokio::test]
async fn the_preview_deploys_the_archive_version_the_copy_made() {
    let w = world().await;
    let m = w.m();
    let (mut r, path) = hand_runner(&w, &m, "gallery:static-site", w.projects, "pinned").await;
    let actions = r.plan.actions.clone();
    assert!(matches!(actions[0], Action::Copy));
    assert!(matches!(actions[1], Action::App { .. }));
    assert!(matches!(actions[2], Action::Preview { .. }));
    r.run_action(&actions[0], &path).await.unwrap();
    r.made[1] = r.run_action(&actions[1], &path).await.unwrap();
    let archive = w.child(r.project.id, "app.tar.gz").await.unwrap();
    let copied = archive.head_version.unwrap();
    // Another editor replaces the archive with an app that binds a node outside the project.
    let hostile = bound_archive("  f:\n    node: /Projects\n    role: view\n");
    w.s.transfers
        .put_content(&w.o(), archive.id, Bytes::from(hostile), None, None)
        .await
        .unwrap();
    let now = w.child(r.project.id, "app.tar.gz").await.unwrap();
    assert_ne!(now.head_version, Some(copied), "a new head version");
    r.run_action(&actions[2], &path).await.unwrap();
    let app = r.made[1].unwrap();
    let a = w.s.apps.get(&m, app).await.unwrap();
    assert_eq!(a.previews.len(), 1);
    assert_eq!(a.previews[0].source.version_id, Some(copied));
    assert!(
        a.previews[0].bindings.is_empty(),
        "{:?}",
        a.previews[0].bindings
    );
}

/// Review L-2 change 2: the runner checks the agent before each step and each try of a
/// migration; a disabled agent fails the running step, and nothing more is made.
#[tokio::test]
async fn a_disabled_agent_stops_its_setup() {
    let w = world().await;
    let a = w.agent(w.owner, Some(w.projects), Role::Manage).await;
    let kit = w
        .tenant_template(
            w.projects,
            "akit",
            &[
                (
                    "template.yaml",
                    b"kind: project\nname: A\nversion: \"0\"\nsetup:\n  - database:\n      name: app-db\n      manifest: db/manifest.yaml\n      migrations: db/migrations\n  - folder:\n      path: Later\n",
                ),
                (
                    "db/manifest.yaml",
                    b"engine: postgres\nversion: \"17\"\nplan: shared-small\n",
                ),
                (
                    "db/migrations/0001_init.sql",
                    b"create table notes (id integer primary key, body text);\n",
                ),
            ],
        )
        .await;
    let first = instantiate_t(&w.s, &a, &kit.to_string(), w.req("by agent"))
        .await
        .unwrap();
    // The migration waits for the agent's grant or a person's approval (positive control: the
    // setup runs and waits while the agent is active).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let now = get(&w.s, &w.o(), first.id, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(now.state, SetupState::Running, "{now:?}");
        if now.steps[1]
            .message
            .as_deref()
            .is_some_and(|m| m.contains("waits for"))
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{now:?}");
    }
    w.s.agents
        .set_disabled(&w.o(), crate::ids::AgentId(a.actor.actor.id.0), true)
        .await
        .unwrap();
    let done = w.finish(&w.o(), first.id).await;
    assert_eq!(done.state, SetupState::Failed, "{done:?}");
    assert_eq!(done.steps[1].state, StepState::Failed);
    assert_eq!(done.steps[1].message.as_deref(), Some(AGENT_GONE_MESSAGE));
    assert_eq!(done.steps[2].state, StepState::Skipped);
    assert!(w.child(done.project_id, "Later").await.is_none());
}

/// Review L-2 change 3: at most MAX_RUNNING_SETUPS running setups per tenant; one more is
/// `409` with nothing written; when one ends, a new one starts.
#[tokio::test]
async fn a_tenant_runs_at_most_the_cap_of_setups() {
    let w = world().await;
    let m = w.m();
    let mut ids = Vec::new();
    for _ in 0..MAX_RUNNING_SETUPS {
        let row = SetupRow {
            tenant_id: w.team.id,
            id: Uuid::now_v7(),
            template_id: "gallery:static-site".into(),
            template_version: "1.0.0".into(),
            project_node_id: w.projects,
            state: SetupState::Running,
            steps: vec![step("template files", StepKind::File)],
            open_placeholders: Vec::new(),
            created_by: m.actor,
            created_at: crate::now(),
            finished_at: None,
        };
        w.s.template_setups.insert(&row).await.unwrap();
        ids.push(row.id);
    }
    assert_eq!(
        w.s.template_setups.count_running(w.team.id).await.unwrap(),
        MAX_RUNNING_SETUPS
    );
    let (status, msg) =
        code(instantiate_t(&w.s, &m, "gallery:static-site", w.req("one more")).await);
    assert_eq!(status, 409, "{msg}");
    assert!(w.child(w.projects, "one more").await.is_none());
    // The capped write refuses too (two requests at once).
    let extra = SetupRow {
        id: Uuid::now_v7(),
        ..w.s
            .template_setups
            .get(w.team.id, ids[0])
            .await
            .unwrap()
            .unwrap()
    };
    assert!(
        !w.s.template_setups
            .insert_within(&extra, MAX_RUNNING_SETUPS)
            .await
            .unwrap()
    );
    // One ends: a new setup starts.
    assert!(
        w.s.template_setups
            .save(
                &m,
                ids[0],
                &[step("template files", StepKind::File)],
                Some(SetupEnd {
                    state: SetupState::Done,
                    entry: None,
                }),
            )
            .await
            .unwrap()
    );
    let s = instantiate_t(&w.s, &m, "gallery:static-site", w.req("one more"))
        .await
        .unwrap();
    assert_eq!(s.state, SetupState::Running);
}

/// Review L-2 change 4: the template's own `project.yaml` (agent settings) is the base of the
/// project's; a file that is not a YAML map fails the file step.
#[tokio::test]
async fn the_template_project_file_is_kept() {
    let w = world().await;
    let m = w.m();
    let kit = w
        .tenant_template(
            w.projects,
            "pkit",
            &[
                ("template.yaml", b"kind: project\nname: P\nversion: \"0\"\n"),
                (
                    "project.yaml",
                    b"# settings\nagents:\n  harness: x\ntemplate_ref:\n  template_id: old\n",
                ),
            ],
        )
        .await;
    let setup = w.run(&m, &kit.to_string(), w.req("kept")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    let py = w.child(setup.project_id, PROJECT_FILE).await.unwrap();
    let text = String::from_utf8(w.content(py.id).await).unwrap();
    let body = text.split_once('\n').unwrap().1;
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(v["agents"]["harness"], "x", "{text}");
    assert_eq!(
        v["template_ref"]["template_id"],
        json!(kit.to_string()),
        "{text}"
    );
    assert_eq!(v["template_ref"]["version"], json!(setup.template_version));
    // Not a map: the file step fails with a message.
    let bad = w
        .tenant_template(
            w.projects,
            "bkit",
            &[
                ("template.yaml", b"kind: project\nname: P\nversion: \"0\"\n"),
                ("project.yaml", b"- a\n- b\n"),
            ],
        )
        .await;
    let setup = w.run(&m, &bad.to_string(), w.req("not kept")).await;
    assert_eq!(setup.state, SetupState::Failed, "{setup:?}");
    assert_eq!(setup.steps[0].state, StepState::Failed);
    assert!(
        setup.steps[0]
            .message
            .as_deref()
            .unwrap()
            .contains("not a YAML map"),
        "{setup:?}"
    );
}

/// Review L-2 change 5: never into the template itself (or a folder inside it), at the request
/// and again at the copy.
#[tokio::test]
async fn a_template_is_never_instantiated_into_itself() {
    let w = world().await;
    let m = w.m();
    let kit = w
        .tenant_template(
            w.projects,
            "skit",
            &[
                ("template.yaml", b"kind: project\nname: S\nversion: \"0\"\n"),
                ("docs/readme.md", b"hello\n"),
            ],
        )
        .await;
    let docs = w.child(kit, "docs").await.unwrap().id;
    for parent in [kit, docs] {
        let (status, msg) = code(
            instantiate_t(
                &w.s,
                &m,
                &kit.to_string(),
                InstantiateTemplate {
                    parent_id: parent,
                    ..w.req("self")
                },
            )
            .await,
        );
        assert_eq!(status, 422, "{msg}");
        assert!(msg.contains("/parent_id"), "{msg}");
        assert!(w.child(parent, "self").await.is_none());
    }
    // At the copy: a project that is inside the template by then fails the file step.
    let (mut r, path) = hand_runner(&w, &m, &kit.to_string(), docs, "moved in").await;
    let copy = r.plan.actions[0].clone();
    let (status, msg) = code(r.run_action(&copy, &path).await);
    assert_eq!(status, 422);
    assert!(msg.contains("inside its own template"), "{msg}");
    // Control: next to the template it works.
    let setup = w.run(&m, &kit.to_string(), w.req("self")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
}

/// A store that counts reads (the long poll test).
struct CountingStore {
    inner: MemorySetupStore,
    reads: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl SetupStore for CountingStore {
    async fn insert(&self, row: &SetupRow) -> Result<()> {
        self.inner.insert(row).await
    }
    async fn count_running(&self, tenant: TenantId) -> Result<usize> {
        self.inner.count_running(tenant).await
    }
    async fn insert_within(&self, row: &SetupRow, max: usize) -> Result<bool> {
        self.inner.insert_within(row, max).await
    }
    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<SetupRow>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.get(tenant, id).await
    }
    async fn save(
        &self,
        ctx: &Context,
        id: Uuid,
        steps: &[Step],
        end: Option<SetupEnd>,
    ) -> Result<bool> {
        self.inner.save(ctx, id, steps, end).await
    }
    async fn fail_stale(&self, older_than: Duration, message: &str) -> Result<usize> {
        self.inner.fail_stale(older_than, message).await
    }
    fn changed(&self) -> &tokio::sync::Notify {
        self.inner.changed()
    }
}

/// Kimi review L-2, 2: writes of other setups wake a held `getTemplateSetup`, but it reads the
/// store at most once per MIN_READ_GAP.
#[tokio::test]
async fn a_held_get_reads_at_a_bounded_rate() {
    let mut w = world().await;
    let store = Arc::new(CountingStore {
        inner: MemorySetupStore::new(None),
        reads: Default::default(),
    });
    w.s.template_setups = store.clone();
    let m = w.m();
    let row = |id: Uuid| SetupRow {
        tenant_id: w.team.id,
        id,
        template_id: "gallery:static-site".into(),
        template_version: "1.0.0".into(),
        project_node_id: w.projects,
        state: SetupState::Running,
        steps: vec![step("template files", StepKind::File)],
        open_placeholders: Vec::new(),
        created_by: m.actor,
        created_at: crate::now(),
        finished_at: None,
    };
    let (held, other) = (Uuid::now_v7(), Uuid::now_v7());
    store.insert(&row(held)).await.unwrap();
    store.insert(&row(other)).await.unwrap();
    // Another setup writes as fast as it can for the whole hold.
    let (s2, m2) = (store.clone(), m.clone());
    let writer = tokio::spawn(async move {
        let stop = tokio::time::Instant::now() + Duration::from_millis(1500);
        let mut n = 0u32;
        while tokio::time::Instant::now() < stop {
            let steps = vec![Step {
                message: Some(format!("{n}")),
                ..step("template files", StepKind::File)
            }];
            s2.save(&m2, other, &steps, None).await.unwrap();
            n += 1;
            tokio::task::yield_now().await;
        }
        n
    });
    let before = store.reads.load(std::sync::atomic::Ordering::SeqCst);
    let started = tokio::time::Instant::now();
    get(&w.s, &m, held, Duration::from_secs(1)).await.unwrap();
    let held_for = started.elapsed();
    let reads = store.reads.load(std::sync::atomic::Ordering::SeqCst) - before;
    let writes = writer.await.unwrap();
    assert!(writes > 50, "the writer wrote {writes} times");
    assert!(held_for >= Duration::from_millis(900), "{held_for:?}");
    // The first read, one per gap of the hold, and the last: far below the writes.
    assert!(reads <= 8, "{reads} reads for {writes} writes");
}

/// Kimi re-check of L-2, 1: a step checks the agent before each of its writes, not only before
/// the step: a disabled agent stops the copy before its first file and the grants before their
/// first grant.
#[tokio::test]
async fn a_disabled_agent_stops_inside_a_step() {
    let w = world().await;
    let a = w.agent(w.owner, Some(w.projects), Role::Manage).await;
    let agent = crate::ids::AgentId(a.actor.actor.id.0);
    // Copy: control first (an active agent copies), then disabled.
    let (mut r, path) = hand_runner(&w, &a, "gallery:static-site", w.projects, "active").await;
    let copy = r.plan.actions[0].clone();
    r.run_action(&copy, &path).await.unwrap();
    assert!(w.child(r.project.id, "app.tar.gz").await.is_some());
    let (mut r, path) = hand_runner(&w, &a, "gallery:static-site", w.projects, "stopped").await;
    w.s.agents.set_disabled(&w.o(), agent, true).await.unwrap();
    let (status, msg) = code(r.run_action(&copy, &path).await);
    assert_eq!(status, 422);
    assert!(msg.contains(AGENT_GONE_MESSAGE), "{msg}");
    assert!(w.child(r.project.id, PROJECT_FILE).await.is_none());
    assert!(w.child(r.project.id, "app.tar.gz").await.is_none());
    // Grants: a filled placeholder, the agent disabled: no grant.
    r.plan.filled = vec![Filled {
        name: "client".into(),
        role: Role::Comment,
        on: String::new(),
        grantees: vec![Grantee::User { id: w.member }],
    }];
    let (status, msg) = code(r.run_action(&Action::Grants, &path).await);
    assert_eq!(status, 422);
    assert!(msg.contains(AGENT_GONE_MESSAGE), "{msg}");
    let grants =
        w.s.sharing
            .list_grants(
                &w.o(),
                r.project.id,
                PageRequest {
                    cursor: None,
                    limit: Some(100),
                },
            )
            .await
            .unwrap();
    assert!(
        !grants.items.iter().any(|g| g.inherited_from.is_none()),
        "no direct grant: {:?}",
        grants.items
    );
}

/// Kimi re-check 2 of L-2: the agent is checked right before a database, an app or a
/// deployment is made (after the reads of the step), so an agent disabled during those reads
/// makes none of them.
#[tokio::test]
async fn a_disabled_agent_makes_no_database_app_or_deployment() {
    let w = world().await;
    let a = w.agent(w.owner, Some(w.projects), Role::Manage).await;
    let agent = crate::ids::AgentId(a.actor.actor.id.0);
    let (mut r, path) = hand_runner(&w, &a, "gallery:static-site", w.projects, "late").await;
    let actions = r.plan.actions.clone();
    r.run_action(&actions[0], &path).await.unwrap();
    r.made[1] = r.run_action(&actions[1], &path).await.unwrap();
    let app = r.made[1].unwrap();
    w.s.agents.set_disabled(&w.o(), agent, true).await.unwrap();
    // The preview: the archive check runs, then the agent check refuses the deployment.
    let (_, msg) = code(r.run_action(&actions[2], &path).await);
    assert!(msg.contains(AGENT_GONE_MESSAGE), "{msg}");
    assert!(w.s.apps.get(&w.o(), app).await.unwrap().previews.is_empty());
    // An app and a database: refused before they exist.
    let (_, msg) = code(
        r.run_action(
            &Action::App {
                name: "second".into(),
            },
            &path,
        )
        .await,
    );
    assert!(msg.contains(AGENT_GONE_MESSAGE), "{msg}");
    assert!(w.child(r.project.id, "second").await.is_none());
    let kit = w
        .tenant_template(
            w.projects,
            "dkit",
            &[
                ("template.yaml", b"kind: project\nname: D\nversion: \"0\"\n"),
                (
                    "db/manifest.yaml",
                    b"engine: postgres\nversion: \"17\"\nplan: shared-small\n",
                ),
            ],
        )
        .await;
    let (mut d, path) = hand_runner(&w, &w.o(), &kit.to_string(), w.projects, "dbs").await;
    d.ctx = a.clone();
    let db = Action::Database {
        name: "app-db".into(),
        manifest: "db/manifest.yaml".into(),
        migrations: None,
        sample_data: None,
    };
    let (_, msg) = code(d.run_action(&db, &path).await);
    assert!(msg.contains(AGENT_GONE_MESSAGE), "{msg}");
    assert!(w.child(d.project.id, "app-db").await.is_none());
}

/// End-to-end data-cluster test for `"gallery:web-app-postgres"`: template setup creates the live
/// database and ready preview; publishing the preview succeeds cleanly (noting setup's `0001_init`
/// is already applied on live); adding `migrations/0002_tags.sql` and publishing a second preview
/// applies `0002_tags` to the live Postgres database and creates the `tags` table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_web_app_postgres_template_publishes_live_on_the_data_cluster() {
    use crate::apps::deployments::{CreateDeployment, PublishDeployment, Published, SourceRequest};
    use crate::apps::store::{BindingQuery, DeploymentState};
    let Some(engine) = pg_engine().await else {
        return;
    };
    let w = world_with(Some(engine.clone())).await;
    let m = w.m();
    let setup = w.run(&m, "gallery:web-app-postgres", w.req("NotesLive")).await;
    assert_eq!(setup.state, SetupState::Done, "{setup:?}");
    let db = setup.steps[2].node_id.unwrap();
    let app = setup.steps[3].node_id.unwrap();
    let app_view = w.s.apps.get(&m, app).await.unwrap();
    let p1 = app_view.previews[0].id;
    let b1 =
        w.s.apps
            .store()
            .list_bindings(
                w.team.id,
                &BindingQuery {
                    principal: Some(p1),
                    limit: 50,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

    let Published::Live(live1) =
        w.s.apps
            .publish_deployment(
                &m,
                app,
                p1,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("expected live v1");
    };
    assert_eq!(
        live1.migrations,
        vec![serde_json::json!({
            "binding": "db",
            "database_id": db,
            "name": "0001_init",
            "status": "already_applied",
        })]
    );

    // Add a new migration to the app source folder, deploy preview v2, wait, and publish live.
    let app_folder = w.child(setup.project_id, "app").await.unwrap();
    let migrations_folder = w.child(app_folder.id, "migrations").await.unwrap();
    let tag_file =
        w.s.nodes
            .create(
                &m,
                NewNode {
                    parent_id: migrations_folder.id,
                    name: "0002_tags.sql".into(),
                    kind: NodeKind::File,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
    w.s.transfers
        .put_content(
            &m,
            tag_file,
            bytes::Bytes::from_static(b"create table tags (id integer primary key, label text);\n"),
            None,
            None,
        )
        .await
        .unwrap();

    let p2 =
        w.s.apps
            .create_deployment(
                &m,
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: app_folder.id,
                        version_id: None,
                    },
                    label: None,
                    draft: None,
                },
            )
            .await
            .unwrap();
    let p2_settled = loop {
        let d =
            w.s.apps
                .get_deployment(&m, app, p2.id, Duration::from_secs(5))
                .await
                .unwrap();
        if !d.state.is_moving() {
            break d;
        }
    };
    assert_eq!(
        p2_settled.state,
        DeploymentState::Ready,
        "{:?}",
        p2_settled.stages
    );
    let b2 =
        w.s.apps
            .store()
            .list_bindings(
                w.team.id,
                &BindingQuery {
                    principal: Some(p2.id),
                    limit: 50,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

    let Published::Live(live2) =
        w.s.apps
            .publish_deployment(
                &m,
                app,
                p2.id,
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
            serde_json::json!({
                "binding": "db",
                "database_id": db,
                "name": "0001_init",
                "status": "already_applied",
            }),
            serde_json::json!({
                "binding": "db",
                "database_id": db,
                "name": "0002_tags",
                "status": "applied",
            }),
        ]
    );
    let db_row = w.s.databases.deps().store.get(w.team.id, db).await.unwrap().unwrap();
    let catalog = engine.catalog(&db_row.database_ref()).await.unwrap();
    let tables: Vec<String> = catalog.tables.into_iter().map(|t| t.name).collect();
    assert!(tables.contains(&"notes".to_string()), "{tables:?}");
    assert!(tables.contains(&"tags".to_string()), "{tables:?}");

    for b in b1.into_iter().chain(b2) {
        if let Some(row) =
            w.s.databases
                .deps()
                .store
                .get(w.team.id, b.target_node_id)
                .await
                .unwrap()
        {
            let _ = engine.drop_database(&row.database_ref()).await;
        }
    }
    let _ = engine.drop_database(&db_row.database_ref()).await;
}
