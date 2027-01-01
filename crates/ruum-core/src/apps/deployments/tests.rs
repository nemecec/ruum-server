//! The deployment operations on the in-memory services (card W-2s): a static preview end to
//! end (archive in, index written, files readable through `static_site`), the sweeper and the
//! draft supersession, publish and rollback with the live hooks, the agent's publish and
//! restore, and the fail-closed refusals.

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::CreateApp;
use crate::identity::VerifiedLogin;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::tenants::{MemberRole, Tenant};
use crate::{Services, UserId};
use std::sync::Mutex;
use std::time::Duration;

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    member: UserId,
    folder: NodeId,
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

async fn world() -> World {
    let s = Services::in_memory();
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let member = s
        .identity
        .upsert_from_login(&login("member"))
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
        .invite(&o, member.email.clone(), MemberRole::Member, None)
        .await
        .unwrap();
    s.tenants
        .accept_invitation(&Actor::user(member.id), &token)
        .await
        .unwrap();
    let folder = s
        .nodes
        .create(
            &o,
            NewNode {
                parent_id: team.root_node_id,
                name: "Projects".into(),
                kind: NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    World {
        s,
        team,
        owner: owner.id,
        member: member.id,
        folder,
    }
}

impl World {
    /// Another team on the same services (its owner is also the member).
    async fn other_team(&self) -> World {
        let s = self.s.clone();
        let owner = s.identity.upsert_from_login(&login("other")).await.unwrap();
        let team = s
            .tenants
            .create_team(&Actor::user(owner.id), "Other Club".into())
            .await
            .unwrap();
        let folder = s
            .nodes
            .create(
                &ctx(team.id, owner.id),
                NewNode {
                    parent_id: team.root_node_id,
                    name: "Projects".into(),
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
        World {
            s,
            team,
            owner: owner.id,
            member: owner.id,
            folder,
        }
    }

    fn m(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    async fn app(&self, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.m(),
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: self.folder,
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

    async fn folder(&self, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let c = self.m();
        let folder = self
            .s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: self.folder,
                    name: name.into(),
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
        let mut dirs: std::collections::HashMap<String, NodeId> = Default::default();
        for (path, data) in files {
            let mut parent = folder;
            let parts: Vec<&str> = path.split('/').collect();
            let mut at = String::new();
            for dir in &parts[..parts.len() - 1] {
                at.push_str(dir);
                at.push('/');
                parent = match dirs.get(&at) {
                    Some(id) => *id,
                    None => {
                        let id = self
                            .s
                            .nodes
                            .create(
                                &c,
                                NewNode {
                                    parent_id: parent,
                                    name: (*dir).into(),
                                    kind: NodeKind::Folder,
                                    node_type: None,
                                    link: None,
                                    on_conflict: OnConflict::Fail,
                                },
                            )
                            .await
                            .unwrap()
                            .value
                            .id;
                        dirs.insert(at.clone(), id);
                        id
                    }
                };
            }
            self.file(parent, parts[parts.len() - 1], data).await;
        }
        folder
    }

    async fn file(&self, parent: NodeId, name: &str, data: &[u8]) -> NodeId {
        let c = self.m();
        let node = self
            .s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: parent,
                    name: name.into(),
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
        self.s
            .transfers
            .put_content(&c, node, bytes::Bytes::copy_from_slice(data), None, None)
            .await
            .unwrap();
        node
    }

    async fn agent(&self, max_role: Role) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &self.m(),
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
            tenant: self.team.id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(self.member),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    async fn deploy(
        &self,
        c: &Context,
        app: NodeId,
        folder: NodeId,
        draft: Option<&str>,
    ) -> Result<AppDeployment> {
        self.s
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
                    draft: draft.map(str::to_string),
                },
            )
            .await
    }

    /// Waits until the deployment leaves `pending` and `running`.
    async fn settled(&self, app: NodeId, id: Uuid) -> AppDeployment {
        for _ in 0..200 {
            let d = self
                .s
                .apps
                .get_deployment(&self.m(), app, id, Duration::from_millis(200))
                .await
                .unwrap();
            if !d.state.is_moving() {
                return d;
            }
        }
        panic!("deployment {id} did not settle");
    }

    async fn preview(&self, app: NodeId, folder: NodeId, draft: Option<&str>) -> AppDeployment {
        let d = self.deploy(&self.m(), app, folder, draft).await.unwrap();
        let d = self.settled(app, d.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        d
    }

    async fn publish(&self, c: &Context, app: NodeId, id: Uuid) -> Result<Published> {
        self.s
            .apps
            .publish_deployment(
                c,
                app,
                id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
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

const MANIFEST: &[u8] = b"runtime: static\n";
const INDEX: &[u8] = b"<!doctype html><h1>Plants</h1>\n";

fn stage<'a>(d: &'a AppDeployment, name: &str) -> &'a Value {
    d.stages
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no stage {name}"))
}

#[tokio::test]
async fn a_static_preview_end_to_end() {
    let w = world().await;
    let app = w.app("Plant list").await;
    let site = w
        .folder(
            "site",
            &[
                ("app.yaml", b"runtime: static\nstatic:\n  root: dist\n"),
                ("dist/index.html", INDEX),
                ("dist/assets/app.js", b"console.log(1)"),
                ("notes.txt", b"not served"),
            ],
        )
        .await;
    let started = w.deploy(&w.m(), app, site, None).await.unwrap();
    assert_eq!(started.environment, Environment::Preview);
    assert_eq!(started.source.kind, "folder");
    let d = w.settled(app, started.id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    for (name, state) in [
        ("unpack", "done"),
        ("validate", "done"),
        ("build", "skipped"),
        ("test", "skipped"),
        ("bindings", "skipped"),
        ("image", "done"),
        ("start", "done"),
        ("check", "done"),
    ] {
        assert_eq!(stage(&d, name)["state"], state, "{name}");
    }
    let files = d.source.files.clone().unwrap();
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "app.yaml",
            "dist/assets/app.js",
            "dist/index.html",
            "notes.txt"
        ]
    );
    assert!(d.url.as_deref().unwrap().contains("--"));
    assert_eq!(d.check.as_ref().unwrap()["passed"], true);
    // The site: only the files under static.root, paths relative to it.
    let sites = w.s.apps.sites();
    let index = sites.read_index(w.team.id, d.id).await.unwrap().unwrap();
    let names: Vec<&String> = index.files.keys().collect();
    assert_eq!(names, ["assets/app.js", "index.html"]);
    let (_, e) = index.resolve("", false).unwrap();
    let body = sites.read_file(w.team.id, e, 1 << 20).await.unwrap();
    assert_eq!(&body[..], INDEX);
    // A tar.gz file source deploys too, at the version it names.
    let tar =
        archive::pack_tar(&[("app.yaml".into(), MANIFEST), ("index.html".into(), INDEX)]).unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &tar).unwrap();
    let file = w.file(w.folder, "site.tar.gz", &gz.finish().unwrap()).await;
    let d =
        w.s.apps
            .create_deployment(
                &w.m(),
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "file".into(),
                        node_id: file,
                        version_id: None,
                    },
                    label: Some("from a file".into()),
                    draft: None,
                },
            )
            .await
            .unwrap();
    let d = w.settled(app, d.id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    assert_eq!(d.source.node_id, Some(file));
    assert!(d.source.version_id.is_some());
}

/// Card GATEWAY-3: a file whose address needs an encoding is served and passes the check, and a
/// name that no address can reach fails with a message instead of silently.
#[tokio::test]
async fn static_names_that_need_an_encoding() {
    let w = world().await;
    let app = w.app("Pildirakendus").await;
    let site = w
        .folder(
            "pildid",
            &[
                (
                    "app.yaml",
                    b"runtime: static\ncheck:\n  routes: [/k%C3%B6%C3%B6k%20ja%20aed.html?x=1]\n",
                ),
                ("index.html", INDEX),
                ("köök ja aed.html", INDEX),
            ],
        )
        .await;
    let d = w.deploy(&w.m(), app, site, None).await.unwrap();
    let d = w.settled(app, d.id).await;
    assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    let site = w
        .folder(
            "protsent",
            &[
                ("app.yaml", b"runtime: static\n"),
                ("index.html", INDEX),
                ("100% puuvill.html", INDEX),
            ],
        )
        .await;
    let d = w.deploy(&w.m(), app, site, None).await.unwrap();
    let d = w.settled(app, d.id).await;
    assert_eq!(d.state, DeploymentState::Failed);
    let e = &stage(&d, "image")["error"];
    assert_eq!(e["code"], "validation_failed", "{e}");
    assert_eq!(e["hint"], "static_name_percent");
    assert_eq!(e["details"]["file"], "100% puuvill.html");
}

#[tokio::test]
async fn a_failed_check_records_the_result_and_the_stage() {
    let w = world().await;
    let app = w.app("Broken").await;
    let site = w
        .folder(
            "broken site",
            &[
                (
                    "app.yaml",
                    b"runtime: static\ncheck:\n  routes: [/missing.html]\n",
                ),
                ("index.html", INDEX),
            ],
        )
        .await;
    let d = w.deploy(&w.m(), app, site, None).await.unwrap();
    let d = w.settled(app, d.id).await;
    assert_eq!(d.state, DeploymentState::Failed);
    assert_eq!(stage(&d, "check")["state"], "failed");
    assert!(stage(&d, "check")["message"].is_string());
    assert_eq!(stage(&d, "check")["error"]["hint"], "/check/routes");
    let check = d.check.clone().unwrap();
    assert_eq!(check["passed"], false);
    assert_eq!(check["failed_requests"], 1);
    // A site without index.html fails its check too.
    let bare = w
        .folder("bare site", &[("app.yaml", MANIFEST), ("page.html", INDEX)])
        .await;
    let d = w.deploy(&w.m(), app, bare, None).await.unwrap();
    assert_eq!(w.settled(app, d.id).await.state, DeploymentState::Failed);
}

#[tokio::test]
async fn refusals_come_before_the_answer_and_leave_nothing() {
    let w = world().await;
    let app = w.app("Refused").await;
    for (manifest, code, hint) in [
        (&b"runtime: cobol\n"[..], 422, "/runtime"),
        (
            b"runtime: node22\nstart: node s.js\n",
            409,
            "runtime_not_ready",
        ),
        // App secrets are built (card W-4); a key pair generator is not.
        (
            b"runtime: static\nsecrets:\n  SIGNING_KEY:\n    generate: ed25519-keypair\n",
            409,
            "secrets_not_ready",
        ),
        // Migrations run on a preview's branch (card W-2d): a key that names no database
        // binding with role edit is a direct 422 at its pointer.
        (
            b"runtime: static\nmigrations:\n  db: migrations\n",
            422,
            "/migrations/db",
        ),
        // A binding whose target does not resolve (card B-1; a resolved node binding is
        // granted now, see `apps::bindings::tests`).
        (
            b"runtime: static\nbindings:\n  docs:\n    node: /Nowhere\n    role: view\n",
            403,
            "binding_not_allowed",
        ),
        (b"runtime: [static\n", 422, ""),
    ] {
        let site = w
            .folder(
                &format!("site {}", Uuid::now_v7().simple()),
                &[("app.yaml", manifest), ("index.html", INDEX)],
            )
            .await;
        let e = w.deploy(&w.m(), app, site, None).await.unwrap_err();
        let api = e.to_api();
        assert_eq!(e.http_status(), code, "{api:?}");
        assert_eq!(api.hint.as_deref(), Some(hint), "{api:?}");
    }
    let page =
        w.s.apps
            .list_deployments(&w.m(), app, None, PageRequest::default())
            .await
            .unwrap();
    assert!(page.items.is_empty());
    // A folder with a version_id, a bad draft, an unknown kind: 422 before any read.
    let site = w
        .folder("ok", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    for req in [
        CreateDeployment {
            source: SourceRequest {
                kind: "folder".into(),
                node_id: site,
                version_id: Some(VersionId::new()),
            },
            label: None,
            draft: None,
        },
        CreateDeployment {
            source: SourceRequest {
                kind: "build".into(),
                node_id: site,
                version_id: None,
            },
            label: None,
            draft: None,
        },
        CreateDeployment {
            source: SourceRequest {
                kind: "folder".into(),
                node_id: site,
                version_id: None,
            },
            label: None,
            draft: Some("Draft_1".into()),
        },
    ] {
        let e =
            w.s.apps
                .create_deployment(&w.m(), app, req)
                .await
                .unwrap_err();
        assert_eq!(e.http_status(), 422);
    }
    // A missing source and a random one look the same.
    let e1 = w
        .deploy(&w.m(), app, NodeId::new(), None)
        .await
        .unwrap_err();
    assert_eq!(e1.to_api(), source::source_not_found().to_api());
}

/// Card FILES-SAFE, FILES-4 (backlog S-47): a deployment marks every chunk of its archive, so a garbage
/// collection at the same time leaves the chunks that it reuses.
#[tokio::test]
async fn a_deployment_marks_the_chunks_of_its_archive() {
    let mut w = world().await;
    let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
    let mut parts = crate::apps::AppParts::memory(None);
    parts.store = store.clone();
    crate::apps::install(&mut w.s, parts).unwrap();
    let app = w.app("Marks").await;
    let site = w
        .folder("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let d = w.preview(app, site, None).await;
    let row = crate::apps::store::AppStore::get_deployment(&*store, w.team.id, app, d.id)
        .await
        .unwrap();
    let archive = crate::blobs::Manifest::decode(
        crate::blobs::ManifestFormat::ChunksV1,
        &row.unwrap().archive.chunks,
    )
    .unwrap();
    assert!(!archive.chunks.is_empty());
    let marked = store.marked_chunks();
    for c in &archive.chunks {
        assert!(marked.contains(&c.hash), "{marked:?}");
    }
}

#[tokio::test]
async fn drafts_supersede_and_the_sweeper_ends_expired_previews() {
    let w = world().await;
    let app = w.app("Drafts").await;
    let site = w
        .folder("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let first = w.preview(app, site, Some("sortable")).await;
    let other = w.preview(app, site, Some("colours")).await;
    let second = w.preview(app, site, Some("sortable")).await;
    let wr = &w;
    let state = |id| async move {
        wr.s.apps
            .get_deployment(&wr.m(), app, id, Duration::ZERO)
            .await
            .unwrap()
            .state
    };
    assert_eq!(state(first.id).await, DeploymentState::Superseded);
    assert_eq!(state(other.id).await, DeploymentState::Ready);
    assert_eq!(state(second.id).await, DeploymentState::Ready);
    // A preview whose expiry passed ends, its index goes; the files stay (shared).
    let mut d =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, other.id)
            .await
            .unwrap()
            .unwrap();
    d.expires_at = Some(crate::now() - time::Duration::seconds(1));
    let expired = NewDeployment {
        image_digest: None,
        id: Uuid::now_v7(),
        app_node_id: app,
        environment: Environment::Preview,
        state: DeploymentState::Ready,
        short_id: crate::apps::slugs::short_id(),
        label: None,
        draft: None,
        source: d.source.clone(),
        archive: d.archive.clone(),
        manifest: d.manifest.clone(),
        stages: d.stages.clone(),
        migrations: d.migrations.clone(),
        published_from: None,
        new_chunks: Vec::new(),
        expires_at: d.expires_at,
    };
    let row =
        w.s.apps
            .store()
            .insert_deployment(&w.m(), expired)
            .await
            .unwrap();
    w.s.apps
        .sites()
        .copy_site(w.team.id, other.id, row.id)
        .await
        .unwrap();
    assert!(w.s.apps.sweep_previews().await.unwrap() >= 1);
    assert_eq!(state(row.id).await, DeploymentState::Expired);
    assert!(
        w.s.apps
            .sites()
            .read_index(w.team.id, row.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        w.s.apps
            .sites()
            .read_index(w.team.id, other.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(state(other.id).await, DeploymentState::Ready);
}

/// Counts the live changes; fails while `fail` is set.
#[derive(Default)]
struct Hook {
    calls: Mutex<Vec<(Option<Value>, Value)>>,
    fail: Mutex<bool>,
}

#[async_trait]
impl LiveReleaseHook for Hook {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        before: Option<&Value>,
        after: &Value,
        actor: &Actor,
    ) -> Result<()> {
        assert_eq!(actor.actor.kind, PrincipalKind::User);
        if *self.fail.lock().unwrap() {
            return Err(Error::Internal("the hook refuses".into()));
        }
        self.calls
            .lock()
            .unwrap()
            .push((before.cloned(), after.clone()));
        Ok(())
    }
}

#[tokio::test]
async fn publish_and_rollback_call_the_hook_once_per_live_change() {
    let w = world().await;
    let hook = Arc::new(Hook::default());
    w.s.apps.add_live_hook(hook.clone());
    let app = w.app("Releases").await;
    let s1 = w
        .folder("v1", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let s2 = w
        .folder(
            "v2",
            &[
                ("app.yaml", b"runtime: static\nenv:\n  RELEASE: two\n"),
                ("index.html", INDEX),
            ],
        )
        .await;
    let p1 = w.preview(app, s1, None).await;
    let Published::Live(l1) = w.publish(&w.m(), app, p1.id).await.unwrap() else {
        panic!("a person's publish is live");
    };
    assert_eq!(l1.state, DeploymentState::Live);
    assert!(l1.version_id.is_some() && l1.published_at.is_some());
    assert_eq!(w.live(app).await, Some(l1.id));
    assert_eq!(hook.calls.lock().unwrap().len(), 1);
    // Publishing the live one again changes nothing and calls no hook.
    w.publish(&w.m(), app, l1.id).await.unwrap();
    assert_eq!(hook.calls.lock().unwrap().len(), 1);
    // The live site serves the files of the preview.
    let index =
        w.s.apps
            .sites()
            .read_index(w.team.id, l1.id)
            .await
            .unwrap()
            .unwrap();
    assert!(index.files.contains_key("index.html"));
    let p2 = w.preview(app, s2, None).await;
    // A failing hook leaves the old live deployment and records nothing.
    *hook.fail.lock().unwrap() = true;
    let before =
        w.s.apps
            .list_versions(
                &w.m(),
                app,
                VersionFilter::default(),
                PageRequest::default(),
            )
            .await
            .unwrap()
            .items
            .len();
    assert!(w.publish(&w.m(), app, p2.id).await.is_err());
    assert_eq!(w.live(app).await, Some(l1.id));
    let after =
        w.s.apps
            .list_versions(
                &w.m(),
                app,
                VersionFilter::default(),
                PageRequest::default(),
            )
            .await
            .unwrap()
            .items
            .len();
    assert_eq!(before, after);
    *hook.fail.lock().unwrap() = false;
    let Published::Live(l2) = w.publish(&w.m(), app, p2.id).await.unwrap() else {
        panic!("live");
    };
    assert_eq!(hook.calls.lock().unwrap().len(), 2);
    assert_eq!(
        hook.calls.lock().unwrap()[1].0.as_ref(),
        l1.manifest.as_ref()
    );
    // A rollback: publishing the superseded first release makes a new deployment with its
    // manifest live, writes a version, and calls the hook once.
    let old =
        w.s.apps
            .get_deployment(&w.m(), app, l1.id, Duration::ZERO)
            .await
            .unwrap();
    assert_eq!(old.state, DeploymentState::Superseded);
    let Published::Live(back) = w.publish(&w.m(), app, l1.id).await.unwrap() else {
        panic!("live");
    };
    assert_ne!(back.id, l2.id);
    assert_eq!(back.manifest, l1.manifest);
    assert_eq!(w.live(app).await, Some(back.id));
    assert_eq!(hook.calls.lock().unwrap().len(), 3);
    // The rollback is the same as restoreVersion of the first release: its version records
    // where it came from, and the journal has version.restored (review W-2s, 5).
    let newest =
        w.s.apps
            .list_versions(
                &w.m(),
                app,
                VersionFilter::default(),
                PageRequest::default(),
            )
            .await
            .unwrap()
            .items
            .remove(0);
    assert_eq!(Some(newest.id), back.version_id);
    assert_eq!(newest.restored_from, l1.version_id);
    let entries = w.s.journal.read(&w.m(), None, 1000).await.unwrap().items;
    assert!(
        entries
            .iter()
            .any(|e| e.event == crate::journal::EventType::VersionRestored
                && e.data["version_id"] == json!(newest.id)),
        "no version.restored for the rollback"
    );
    // restoreVersion of the second release by a person rolls back again.
    let v2 = l2.version_id.unwrap();
    let restored = w.s.apps.restore_version(&w.m(), app, v2).await.unwrap();
    assert_eq!(restored.value.restored_from, Some(v2));
    assert_eq!(hook.calls.lock().unwrap().len(), 4);
    let live = w.live(app).await.unwrap();
    let live =
        w.s.apps
            .get_deployment(&w.m(), app, live, Duration::ZERO)
            .await
            .unwrap();
    assert_eq!(live.manifest, l2.manifest);
    let versions =
        w.s.apps
            .list_versions(
                &w.o(),
                app,
                VersionFilter::default(),
                PageRequest::default(),
            )
            .await
            .unwrap();
    assert_eq!(versions.items.len(), 4);
    // restoreVersion of the release that is live now changes nothing (review W-2s, 6).
    let rolled_back = |entries: &[crate::journal::JournalEntry]| {
        entries
            .iter()
            .filter(|e| e.event == crate::journal::EventType::AppRolledBack)
            .count()
    };
    let before = rolled_back(&w.s.journal.read(&w.m(), None, 1000).await.unwrap().items);
    let current = live.version_id.unwrap();
    let same =
        w.s.apps
            .restore_version(&w.m(), app, current)
            .await
            .unwrap();
    assert_eq!(same.value.id, current);
    assert_eq!(same.change.seq, None);
    assert_eq!(w.live(app).await, Some(live.id));
    assert_eq!(hook.calls.lock().unwrap().len(), 4);
    let after = rolled_back(&w.s.journal.read(&w.m(), None, 1000).await.unwrap().items);
    assert_eq!(before, after);
    assert_eq!(
        w.s.apps
            .list_versions(
                &w.o(),
                app,
                VersionFilter::default(),
                PageRequest::default(),
            )
            .await
            .unwrap()
            .items
            .len(),
        4
    );
}

/// Only a person goes live at once: an app principal (or any kind that is neither a person nor
/// an agent) is refused by publish and restore, and nothing goes live (review W-2s, 4).
#[tokio::test]
async fn only_a_person_goes_live_at_once() {
    let w = world().await;
    let app = w.app("Principals").await;
    let site = w
        .folder("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let p = w.preview(app, site, None).await;
    let as_app = Context {
        tenant: w.team.id,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: crate::ids::PrincipalId(Uuid::now_v7()),
            },
            on_behalf_of: Some(w.member),
        },
        scope: None,
        idempotency_key: None,
    };
    let e = w.publish(&as_app, app, p.id).await.unwrap_err();
    assert_eq!(e.http_status(), 403, "{e:?}");
    assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    assert_eq!(w.live(app).await, None);
    let Published::Live(l) = w.publish(&w.m(), app, p.id).await.unwrap() else {
        panic!("live");
    };
    let p2 = w.preview(app, site, None).await;
    let Published::Live(l2) = w.publish(&w.m(), app, p2.id).await.unwrap() else {
        panic!("live");
    };
    let e =
        w.s.apps
            .restore_version(&as_app, app, l.version_id.unwrap())
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 403, "{e:?}");
    assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    assert_eq!(w.live(app).await, Some(l2.id));
    let e = w.publish(&as_app, app, l.id).await.unwrap_err();
    assert_eq!(e.http_status(), 403, "{e:?}");
    assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    assert_eq!(w.live(app).await, Some(l2.id));
}

/// The site leaves out the telemetry privacy file and the files of `telemetry.source_maps`,
/// which are never served (review W-2s, Kimi 3).
#[tokio::test]
async fn source_maps_and_the_privacy_file_are_not_served() {
    let w = world().await;
    let app = w.app("Maps").await;
    let site = w
        .folder(
            "site",
            &[
                (
                    "app.yaml",
                    b"runtime: static
telemetry:
  source_maps: '*.map'
",
                ),
                ("index.html", INDEX),
                ("app.js", b"console.log(1)"),
                ("app.js.map", b"{\"sourcesContent\":[\"secret\"]}"),
                ("assets/vendor.js.map", b"{}"),
                ("telemetry-privacy.yaml", b"fields: []\n"),
            ],
        )
        .await;
    let d = w.preview(app, site, None).await;
    let index =
        w.s.apps
            .sites()
            .read_index(w.team.id, d.id)
            .await
            .unwrap()
            .unwrap();
    let names: Vec<&String> = index.files.keys().collect();
    assert_eq!(names, ["app.js", "index.html"]);
}

/// `source_maps: '**/*.map'` also keeps the maps at the root of the site private (Kimi W-2s
/// run 10b, 6: `**/` needed a folder, so `app.js.map` was served).
#[tokio::test]
async fn a_double_star_source_map_glob_hides_root_maps() {
    let w = world().await;
    let app = w.app("Root maps").await;
    let site = w
        .folder(
            "site",
            &[
                (
                    "app.yaml",
                    b"runtime: static
telemetry:
  source_maps: '**/*.map'
",
                ),
                ("index.html", INDEX),
                ("app.js", b"console.log(1)"),
                ("app.js.map", b"{\"sourcesContent\":[\"secret\"]}"),
                ("assets/vendor.js.map", b"{}"),
            ],
        )
        .await;
    let d = w.preview(app, site, None).await;
    let index =
        w.s.apps
            .sites()
            .read_index(w.team.id, d.id)
            .await
            .unwrap()
            .unwrap();
    let names: Vec<&String> = index.files.keys().collect();
    assert_eq!(names, ["app.js", "index.html"]);
}

#[test]
fn archive_globs_match() {
    for (glob, name, want) in [
        ("*.map", "app.js.map", true),
        ("*.map", "assets/deep/app.js.map", true),
        ("*.map", "app.js", false),
        ("*.map", "map", false),
        ("maps/*", "maps/a.map", true),
        ("maps/*", "other/a.map", false),
        ("./maps//", "maps/x/y.map", true),
        ("maps/", "maps", false),
        ("dist/app.js.map", "dist/app.js.map", true),
        ("dist/app.js.map", "dist/app.js.map2", false),
        ("a*b*b", "ab", false),
        ("a*b*b", "abb", true),
        ("*ab*b", "ab", false),
        ("**/*.map", "x/y.map", true),
        // `**/` is zero or more folders: a map at the root matches too (Kimi W-2s run 10b, 6).
        ("**/*.map", "app.js.map", true),
        ("**/*.map", "a/b/c/app.js.map", true),
        ("**/*.map", "app.js", false),
        ("./**/*.map", "app.js.map", true),
        ("**/**/*.map", "app.js.map", true),
        ("src/**/*.map", "src/app.js.map", true),
        ("src/**/*.map", "src/deep/app.js.map", true),
        ("src/**/*.map", "other/app.js.map", false),
        ("**/maps/x.map", "maps/x.map", true),
        (".", "anything/at/all", true),
    ] {
        assert_eq!(Glob::new(glob).matches(name), want, "{glob:?} {name:?}");
    }
    // Linear in the name, also for many stars.
    let glob = Glob::new(&format!("{}b", "*a".repeat(90)));
    let name = "a".repeat(1024);
    let t = std::time::Instant::now();
    for _ in 0..1000 {
        assert!(!glob.matches(&name));
    }
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn an_agent_publishes_through_a_person_and_cannot_restore() {
    let w = world().await;
    let app = w.app("Asked").await;
    let site = w
        .folder("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(Role::Edit).await;
    let d = w.deploy(&agent, app, site, None).await.unwrap();
    let p = w.settled(app, d.id).await;
    assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
    let Published::ApprovalRequired(v) = w.publish(&agent, app, p.id).await.unwrap() else {
        panic!("an agent's publish waits for a person");
    };
    let a = &v["approval"];
    assert_eq!(a["status"], "pending");
    assert_eq!(a["deployment_id"], json!(p.id));
    assert_eq!(a["app_id"], json!(app));
    assert!(
        a["review_url"]
            .as_str()
            .unwrap()
            .starts_with("https://ruum.test/")
    );
    assert_eq!(w.live(app).await, None);
    // An approval ID that does not exist is `approval_stale` (card W-3b), and nothing goes live.
    let e =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                p.id,
                PublishDeployment {
                    approval_id: Some(Uuid::now_v7()),
                    ..Default::default()
                },
                "https://ruum.test",
            )
            .await
            .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("approval_stale"));
    assert_eq!(w.live(app).await, None);
    // A person publishes; the agent's restore of that version is refused with the deployment.
    let Published::Live(l) = w.publish(&w.m(), app, p.id).await.unwrap() else {
        panic!("live");
    };
    let e =
        w.s.apps
            .restore_version(&agent, app, l.version_id.unwrap())
            .await
            .unwrap_err();
    let api = e.to_api();
    assert_eq!(e.http_status(), 403);
    assert_eq!(api.hint.as_deref(), Some("publishAppDeployment"));
    assert_eq!(api.details.unwrap()["deployment_id"], json!(l.id));
    // A viewer neither deploys nor publishes.
    let viewer = w.agent(Role::View).await;
    assert_eq!(
        w.deploy(&viewer, app, site, None)
            .await
            .unwrap_err()
            .http_status(),
        403
    );
    assert_eq!(
        w.publish(&viewer, app, p.id)
            .await
            .unwrap_err()
            .http_status(),
        403
    );
}

/// Blocks the first live change until released; records whether two hook calls overlapped.
#[derive(Default)]
struct Gate {
    in_hook: std::sync::atomic::AtomicUsize,
    overlapped: std::sync::atomic::AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl LiveReleaseHook for Gate {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.in_hook.fetch_add(1, SeqCst) > 0 {
            self.overlapped.store(true, SeqCst);
        }
        if self.calls.fetch_add(1, SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.in_hook.fetch_sub(1, SeqCst);
        Ok(())
    }
}

/// Two publishes of one app never run their live-release hooks at the same time: the second
/// waits for the live switch of the first, sees that the live deployment changed and runs no
/// hook (Kimi W-2s run 10b, 1: a failed switch's repair could write stale role flags after a
/// concurrent switch).
#[tokio::test]
async fn publishes_of_one_app_take_turns_in_the_live_switch() {
    use std::sync::atomic::Ordering::SeqCst;
    let w = world().await;
    let gate = Arc::new(Gate::default());
    w.s.apps.add_live_hook(gate.clone());
    let app = w.app("Turns").await;
    let s1 = w
        .folder("t1", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let s2 = w
        .folder(
            "t2",
            &[
                ("app.yaml", b"runtime: static\nenv:\n  RELEASE: two\n"),
                ("index.html", INDEX),
            ],
        )
        .await;
    let p1 = w.preview(app, s1, None).await;
    let p2 = w.preview(app, s2, None).await;
    let m = w.m();
    let first = w.publish(&m, app, p1.id);
    let second = async {
        // The first publish waits inside its hook now.
        gate.entered.notified().await;
        let second = w.publish(&m, app, p2.id);
        let release = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            gate.release.notify_one();
        };
        let (r, ()) = tokio::join!(second, release);
        r
    };
    let (a, b) = tokio::join!(first, second);
    assert!(
        !gate.overlapped.load(SeqCst),
        "the hooks of two publishes overlapped"
    );
    let Published::Live(l1) = a.unwrap() else {
        panic!("a person's publish is live");
    };
    let err = b.expect_err("the second publish saw a changed live deployment");
    assert!(
        matches!(&err, Error::Api(e) if e.code == ErrorCode::Conflict),
        "{err:?}"
    );
    assert_eq!(
        gate.calls.load(SeqCst),
        1,
        "no hook for a switch that would fail"
    );
    assert_eq!(w.live(app).await, Some(l1.id));
    // The lock is free again: the second preview goes live now.
    let Published::Live(l2) = w.publish(&m, app, p2.id).await.unwrap() else {
        panic!("a person's publish is live");
    };
    assert_eq!(w.live(app).await, Some(l2.id));
}

#[tokio::test]
async fn deploy_slots_bound_each_tenant_and_the_process() {
    let slots = DeploySlots::new(2, 3, Duration::from_millis(100));
    let (a, b) = (TenantId::new(), TenantId::new());
    let a1 = slots.take(a).await.unwrap();
    let a2 = slots.take(a).await.unwrap();
    let busy = slots
        .take(a)
        .await
        .err()
        .expect("a third deployment of one tenant waits, then is refused");
    match busy {
        Error::Api(e) => {
            assert_eq!(e.code, ErrorCode::Conflict);
            assert!(e.retry_after.is_some());
        }
        other => panic!("{other:?}"),
    }
    let b1 = slots.take(b).await.unwrap();
    // Three run in all: another tenant waits too.
    assert!(slots.take(TenantId::new()).await.is_err());
    // A freed slot goes to the one that waits.
    let (a3, ()) = tokio::join!(slots.take(a), async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(a1);
    });
    let a3 = a3.unwrap();
    drop((a2, a3, b1));
    assert_eq!(slots.busy_tenants(), 0);
    assert_eq!(slots.global.available_permits(), 3);
}

/// Server runtimes hold at most all slots but one (review I6-13, 1): one more is refused at
/// once, and its freed slot goes to another deployment.
#[tokio::test]
async fn server_deploys_leave_a_slot_for_the_others() {
    let slots = DeploySlots::new(2, GLOBAL_DEPLOYS, Duration::from_millis(100));
    let mut held = Vec::new();
    for _ in 0..SERVER_DEPLOYS {
        let mut slot = slots.take(TenantId::new()).await.unwrap();
        slots.take_server(&mut slot).unwrap();
        // Marking twice takes nothing more.
        slots.take_server(&mut slot).unwrap();
        held.push(slot);
    }
    let mut extra = slots.take(TenantId::new()).await.unwrap();
    match slots.take_server(&mut extra) {
        Err(Error::Api(e)) => {
            assert_eq!(e.code, ErrorCode::Conflict);
            assert!(e.retry_after.is_some());
        }
        other => panic!("{other:?}"),
    }
    drop(extra);
    // A static deployment of another tenant gets the slot left over.
    let other = slots.take(TenantId::new()).await.unwrap();
    drop(other);
    // A freed server slot goes to the next server deployment.
    drop(held.pop());
    let mut next = slots.take(TenantId::new()).await.unwrap();
    slots.take_server(&mut next).unwrap();
}

/// A cancelled request does not free its slot while its unpacking still runs: the slot is in
/// the blocking task (Kimi W-2s run 11, 4).
#[tokio::test]
async fn a_cancelled_deployment_keeps_its_slot_until_the_unpacking_ends() {
    let slots = DeploySlots::new(1, 1, Duration::from_millis(50));
    let t = TenantId::new();
    let slot = slots.take(t).await.unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let request = tokio::spawn(blocking_with_slot(slot, move || {
        started_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        // Runs as the closure ends, before the slot (moved into the closure) drops.
        let _ = done_tx.send(());
        Ok(())
    }));
    tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
        .await
        .unwrap();
    // The request is cancelled while the unpacking runs.
    request.abort();
    assert!(matches!(request.await, Err(e) if e.is_cancelled()));
    assert_eq!(slots.global.available_permits(), 0);
    assert!(
        slots.take(t).await.is_err(),
        "the slot was freed while the unpacking runs"
    );
    go_tx.send(()).unwrap();
    done_rx.await.unwrap();
    // The blocking task ends and frees the slot.
    let mut freed = false;
    for _ in 0..100 {
        if slots.global.available_permits() == 1 {
            freed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(freed, "the slot was not freed when the unpacking ended");
    assert!(slots.take(t).await.is_ok());
}

/// A deployment waits for a slot of its tenant before it reads its source; it frees the slot
/// once its image stage has stored the files (Kimi W-2s run 10b, 2).
#[tokio::test]
async fn a_tenant_runs_a_bounded_number_of_deployments() {
    let w = world().await;
    let app = w.app("Bounded").await;
    let site = w
        .folder("b", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let mut held = Vec::new();
    for _ in 0..TENANT_DEPLOYS {
        held.push(w.s.apps.deploy_slots.take(w.team.id).await.unwrap());
    }
    let started = std::time::Instant::now();
    let waited = Duration::from_millis(300);
    let m = w.m();
    let deploy = async {
        let d = w.deploy(&m, app, site, None).await;
        (d, started.elapsed())
    };
    let release = async move {
        tokio::time::sleep(waited).await;
        drop(held);
    };
    let ((d, took), ()) = tokio::join!(deploy, release);
    assert!(took >= waited, "the deployment did not wait for a slot");
    let d = d.unwrap();
    w.settled(app, d.id).await;
    // More deployments than slots, one after the other: each frees its slot.
    for _ in 0..=TENANT_DEPLOYS {
        let d = w.deploy(&w.m(), app, site, None).await.unwrap();
        w.settled(app, d.id).await;
    }
    for _ in 0..100 {
        if w.s.apps.deploy_slots.busy_tenants() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(w.s.apps.deploy_slots.busy_tenants(), 0);
}

/// Folder deployments bound every visited subfolder and item (not only packed files), return
/// 422 with a plain-words hint, leave room for 10,000 files and a normal number of subfolders,
/// and fail over the walk bounds without holding a global deploy slot.
#[tokio::test]
async fn folder_source_bounds_subfolders_and_visited_items() {
    let plan = AppPlanLimits::of(crate::tenants::Plan::Free);
    let limits = Limits::of(&plan);
    let defaults = source::FolderWalkLimits::for_archive(&limits);
    assert!(
        defaults.max_folders >= 1_000,
        "default folder bound should fit a normal number of subfolders"
    );
    assert!(
        defaults.max_items >= (limits.max_files as usize) + defaults.max_folders,
        "default item bound should fit max_files plus max_folders"
    );

    let w = world().await;
    let c = w.m();
    let app = w.app("BoundedFolder").await;

    // 1. One subfolder over the bound: 422 with a plain hint.
    let root = w.folder("many-subfolders", &[]).await;
    for i in 0..=source::MAX_VISITED_FOLDERS {
        let new = NewNode {
            parent_id: root,
            name: format!("s-{i}"),
            kind: NodeKind::Folder,
            node_type: None,
            link: None,
            on_conflict: OnConflict::Fail,
        };
        w.s.nodes.create(&c, new).await.unwrap();
    }
    let err = w.deploy(&c, app, root, None).await.unwrap_err();
    match err {
        Error::Api(a) => {
            assert_eq!(a.code, ErrorCode::ValidationFailed);
            assert!(
                a.hint.as_deref().is_some_and(|h| h.contains("subfolders")),
                "expected plain hint naming subfolders: {a:?}"
            );
        }
        other => panic!("expected 422 validation_failed, got {other:?}"),
    }

    // 2. Non-packed items (empty files without head_version) count toward visited items and fail
    //    with 422 and a plain hint when over max_items.
    let empties = w.folder("many-empty-files", &[]).await;
    for i in 0..26 {
        w.s.nodes
            .create(
                &c,
                NewNode {
                    parent_id: empties,
                    name: format!("empty-{i}"),
                    kind: NodeKind::File,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap();
    }
    let empties_node = w.s.nodes.get(&c, empties).await.unwrap();
    let small_walk = source::FolderWalkLimits {
        max_folders: 10,
        max_items: 25,
        ..defaults
    };
    let err = source::scan_folder(&*w.s.nodes, &c, &empties_node, &limits, small_walk)
        .await
        .err()
        .expect("empty files over max_items must fail");
    match err {
        Error::Api(a) => {
            assert_eq!(a.code, ErrorCode::ValidationFailed);
            assert!(
                a.hint.as_deref().is_some_and(|h| h.contains("items")),
                "expected plain hint naming items: {a:?}"
            );
        }
        other => panic!("expected 422 validation_failed, got {other:?}"),
    }

    // 3. A folder over the walk bounds fails fast even when all global deploy slots are held by
    //    other spaces, because walking runs before the global deploy slot.
    let mut held_global = Vec::new();
    for _ in 0..GLOBAL_DEPLOYS {
        held_global.push(w.s.apps.deploy_slots.take(TenantId::new()).await.unwrap());
    }
    let err = w.deploy(&c, app, root, None).await.unwrap_err();
    assert!(
        matches!(err, Error::Api(ref a) if a.code == ErrorCode::ValidationFailed),
        "expected 422 while global slots are full, got {err:?}"
    );
    drop(held_global);

    // 4. A folder that takes too long to read ends with a clear answer and a time to try again.
    let slow = source::FolderWalkLimits {
        max_time: Duration::ZERO,
        ..defaults
    };
    let err = source::scan_folder(&*w.s.nodes, &c, &empties_node, &limits, slow)
        .await
        .err()
        .expect("no time is left for the folder");
    assert!(
        matches!(err, Error::Api(ref a) if a.code == ErrorCode::Unavailable && a.retry_after.is_some()),
        "{err:?}"
    );
}

/// The places for reading source folders: a number of their own, with `409` and `Retry-After`
/// when all are taken, and one wait for all places of a request.
#[tokio::test(start_paused = true)]
async fn reading_source_folders_has_places_of_its_own() {
    let slots = DeploySlots::new(2, 1, Duration::from_secs(30));
    // A deployment that holds the only slot of the process does not stop a folder from being read.
    let running = slots.take(TenantId::new()).await.unwrap();
    let mut held = Vec::new();
    for _ in 0..GLOBAL_FOLDER_SCANS {
        let mut slot = slots.take_tenant(TenantId::new()).await.unwrap();
        held.push(slots.take_folder_scan(&mut slot).await.unwrap());
    }
    let mut late = slots.take_tenant(TenantId::new()).await.unwrap();
    let busy = slots.take_folder_scan(&mut late).await.unwrap_err();
    assert!(
        matches!(busy, Error::Api(ref e) if e.code == ErrorCode::Conflict && e.retry_after.is_some()),
        "{busy:?}"
    );
    // 20 seconds of waiting for a place leave 10 for the slot of the process.
    let mut waiting = slots.take_tenant(TenantId::new()).await.unwrap();
    let free = async {
        tokio::time::sleep(Duration::from_secs(20)).await;
        held.pop();
    };
    let (place, ()) = tokio::join!(slots.take_folder_scan(&mut waiting), free);
    drop(place.unwrap());
    let started = tokio::time::Instant::now();
    assert!(slots.take_global(waiting).await.is_err());
    let waited = started.elapsed();
    assert!(
        (Duration::from_secs(9)..Duration::from_secs(11)).contains(&waited),
        "{waited:?}"
    );
    drop(running);
}

// ------------------------------------------------- quota and collection of static sites (W2S-1)

/// True when the tenant stores a file object with `data`.
async fn stores(w: &World, data: &[u8]) -> bool {
    let contents = [(crate::blobs::Hash::of(data), data.len() as u64)];
    w.s.apps
        .sites()
        .missing_bytes(w.team.id, &contents)
        .await
        .unwrap()
        == 0
}

/// The page `/` of a deployment's site.
async fn page(w: &World, id: Uuid) -> Option<bytes::Bytes> {
    let sites = w.s.apps.sites();
    let index = sites.read_index(w.team.id, id).await.unwrap()?;
    let (_, e) = index.resolve("", false)?;
    Some(sites.read_file(w.team.id, e, 1 << 20).await.unwrap())
}

async fn collect(w: &World) -> crate::apps::static_site::SiteGcReport {
    w.s.apps
        .collect_static(w.team.id, time::Duration::ZERO, Duration::from_secs(5))
        .await
        .unwrap()
}

async fn end(w: &World, id: Uuid) {
    assert!(
        w.s.apps
            .store()
            .set_deployment_state(w.team.id, id, DeploymentState::Expired)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn static_objects_count_against_the_storage_quota() {
    let w = world().await;
    let app = w.app("Quota").await;
    let first = w
        .folder("first", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    w.preview(app, first, None).await;
    let stored = w.s.apps.sites().stored_bytes(w.team.id).await.unwrap();
    assert!(stored > INDEX.len() as u64, "{stored}");
    // The space has 4 bytes left: a site with 22 new file bytes (and its index) is refused
    // before the 202, and no deployment row is left.
    w.s.apps.set_storage_limit(Some(stored as i64 + 4));
    assert_eq!(w.s.apps.static_free_bytes(w.team.id).await.unwrap(), 4);
    let bigger = w
        .folder(
            "bigger",
            &[
                ("app.yaml", MANIFEST),
                ("index.html", b"<h1>A larger page</h1>"),
            ],
        )
        .await;
    let count = || async {
        w.s.apps
            .store()
            .list_deployments(w.team.id, app, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .len()
    };
    let before = count().await;
    let err = w.deploy(&w.m(), app, bigger, None).await.unwrap_err();
    match &err {
        Error::Api(a) => {
            assert_eq!(a.code, ErrorCode::QuotaExceeded, "{a:?}");
            // Only what the site needs: the tenant's free storage is not shown (a guest with
            // `edit` reads the stage errors, not the tenant's usage).
            let details = a.details.as_deref().unwrap();
            let needed = details["needed_bytes"].as_u64().unwrap();
            assert!(needed > 22, "{details}");
            assert_eq!(details.as_object().unwrap().len(), 1, "{details}");
            assert!(!a.message.contains("free"), "{}", a.message);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(count().await, before);
    assert!(!stores(&w, b"<h1>A larger page</h1>").await);
    // The same site again needs no new file storage, only the bytes of a new index: refused
    // at the limit, deployed with room for the index.
    w.s.apps.set_storage_limit(None);
    let first_index = {
        let p = w.preview(app, first, None).await;
        let index =
            w.s.apps
                .sites()
                .read_index(w.team.id, p.id)
                .await
                .unwrap()
                .unwrap();
        serde_json::to_vec(&index).unwrap().len() as i64
    };
    let stored = w.s.apps.sites().stored_bytes(w.team.id).await.unwrap() as i64;
    w.s.apps.set_storage_limit(Some(stored + first_index - 1));
    let err = w.deploy(&w.m(), app, first, None).await.unwrap_err();
    assert!(
        matches!(&err, Error::Api(a) if a.code == ErrorCode::QuotaExceeded),
        "{err:?}"
    );
    w.s.apps.set_storage_limit(Some(stored + first_index));
    let again = w.preview(app, first, None).await;
    assert_eq!(page(&w, again.id).await.unwrap(), INDEX);
    // A publish copies the index: refused when the copy does not fit, nothing goes live.
    let stored = w.s.apps.sites().stored_bytes(w.team.id).await.unwrap() as i64;
    w.s.apps.set_storage_limit(Some(stored + first_index - 1));
    let err = w.publish(&w.m(), app, again.id).await.unwrap_err();
    assert!(
        matches!(&err, Error::Api(a) if a.code == ErrorCode::QuotaExceeded),
        "{err:?}"
    );
    assert_eq!(w.live(app).await, None);
    assert_eq!(
        w.s.apps.sites().stored_bytes(w.team.id).await.unwrap() as i64,
        stored
    );
    w.s.apps.set_storage_limit(Some(stored + first_index));
    let Published::Live(live) = w.publish(&w.m(), app, again.id).await.unwrap() else {
        panic!("not live")
    };
    assert_eq!(page(&w, live.id).await.unwrap(), INDEX);
    // With room, the bigger site deploys.
    w.s.apps.set_storage_limit(None);
    w.preview(app, bigger, None).await;
    assert!(stores(&w, b"<h1>A larger page</h1>").await);
}

#[tokio::test]
async fn static_gc_keeps_the_live_and_rollback_releases() {
    let w = world().await;
    let app = w.app("Releases").await;
    let site = |name: &'static str, body: &'static [u8]| {
        let w = &w;
        async move {
            w.folder(name, &[("app.yaml", MANIFEST), ("index.html", body)])
                .await
        }
    };
    let (v1, v2, v3) = (
        site("v1", b"<h1>One</h1>").await,
        site("v2", b"<h1>Two</h1>").await,
        site("v3", b"<h1>Three</h1>").await,
    );
    let p1 = w.preview(app, v1, None).await;
    let Published::Live(l1) = w.publish(&w.m(), app, p1.id).await.unwrap() else {
        panic!("not live")
    };
    let p2 = w.preview(app, v2, None).await;
    let Published::Live(l2) = w.publish(&w.m(), app, p2.id).await.unwrap() else {
        panic!("not live")
    };
    let p3 = w.preview(app, v3, None).await;
    let running = w.preview(app, v2, Some("draft")).await;
    // Every preview but one ends: only the releases hold the files of v1 and v2, nothing
    // holds the file of v3.
    for id in [p1.id, p2.id, p3.id] {
        end(&w, id).await;
    }
    let r = collect(&w).await;
    assert_eq!((r.indexes_deleted, r.files_deleted), (3, 1), "{r:?}");
    // The live release and the earlier one (a rollback) still serve; the open preview too.
    assert_eq!(w.live(app).await, Some(l2.id));
    assert_eq!(&page(&w, l2.id).await.unwrap()[..], b"<h1>Two</h1>");
    assert_eq!(&page(&w, l1.id).await.unwrap()[..], b"<h1>One</h1>");
    assert_eq!(&page(&w, running.id).await.unwrap()[..], b"<h1>Two</h1>");
    for ended in [p1.id, p2.id, p3.id] {
        assert!(page(&w, ended).await.is_none());
    }
    assert!(!stores(&w, b"<h1>Three</h1>").await);
    // A second run frees nothing more.
    assert_eq!(collect(&w).await.files_deleted, 0);
    // The rollback after the collection deploys the old files again.
    let Published::Live(back) = w.publish(&w.m(), app, l1.id).await.unwrap() else {
        panic!("not live")
    };
    assert_eq!(w.live(app).await, Some(back.id));
    assert_eq!(&page(&w, back.id).await.unwrap()[..], b"<h1>One</h1>");
    collect(&w).await;
    assert_eq!(&page(&w, l2.id).await.unwrap()[..], b"<h1>Two</h1>");
}

#[tokio::test]
async fn static_gc_after_purge_deletes_the_apps_objects() {
    let w = world().await;
    let gone = w.app("Gone").await;
    let kept = w.app("Kept").await;
    const SHARED: &[u8] = b"<h1>Shared</h1>";
    const ONLY: &[u8] = b"only()";
    let gone_site = w
        .folder(
            "gone site",
            &[
                ("app.yaml", MANIFEST),
                ("index.html", SHARED),
                ("only.js", ONLY),
            ],
        )
        .await;
    let kept_site = w
        .folder(
            "kept site",
            &[("app.yaml", MANIFEST), ("index.html", SHARED)],
        )
        .await;
    let pg = w.preview(gone, gone_site, None).await;
    let Published::Live(lg) = w.publish(&w.m(), gone, pg.id).await.unwrap() else {
        panic!("not live")
    };
    let pk = w.preview(kept, kept_site, None).await;
    w.s.nodes.trash(&w.o(), gone, None).await.unwrap();
    // In the trash the app keeps its objects (it can be restored).
    collect(&w).await;
    assert!(page(&w, lg.id).await.is_some());
    assert!(stores(&w, ONLY).await);
    w.s.nodes.purge(&w.o(), gone).await.unwrap();
    crate::providers::deliveries::DeliveryWorker::new(
        w.s.typed_nodes.clone(),
        w.s.providers.clone(),
        crate::providers::deliveries::Backoff::default(),
    )
    .run_once(100)
    .await
    .unwrap();
    assert!(
        w.s.apps
            .store()
            .get_app(w.team.id, gone)
            .await
            .unwrap()
            .is_none()
    );
    // The purge deleted the app's indexes at once; its young files wait for the grace period.
    assert!(page(&w, pg.id).await.is_none());
    assert!(page(&w, lg.id).await.is_none());
    assert!(stores(&w, ONLY).await);
    // The next collection frees the files only the purged app used.
    let r = collect(&w).await;
    assert_eq!(r.files_deleted, 1, "{r:?}");
    assert!(!stores(&w, ONLY).await);
    assert!(stores(&w, SHARED).await);
    assert_eq!(&page(&w, pk.id).await.unwrap()[..], SHARED);
}

#[tokio::test]
async fn static_gc_waits_for_a_site_writer() {
    let w = world().await;
    let held =
        w.s.apps
            .lock_sites(w.team.id, false, Duration::from_secs(1))
            .await
            .unwrap();
    // Another writer shares the lock; the collection does not get it.
    let other =
        w.s.apps
            .lock_sites(w.team.id, false, Duration::from_secs(1))
            .await
            .unwrap();
    let busy =
        w.s.apps
            .collect_static(w.team.id, time::Duration::ZERO, Duration::from_millis(100))
            .await
            .unwrap_err();
    assert!(
        matches!(&busy, Error::Api(a) if a.code == ErrorCode::Conflict),
        "{busy:?}"
    );
    drop((held, other));
    collect(&w).await;
}

/// Kimi run 12, W2S-1 finding 1: during a rolling upgrade a server of the previous release
/// writes sites without the site lock, after the collection has read the rows. A new server
/// does not collect at its start: its first run waits for the end of the rollout.
#[tokio::test]
async fn static_gc_does_not_run_at_the_start_of_a_server() {
    use crate::apps::static_gc::{STATIC_GC_EVERY, STATIC_GC_FIRST_DELAY};
    let w = world().await;
    let app = w.app("Start").await;
    let site = w
        .folder(
            "start site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let ended = w.preview(app, site, Some("ended")).await;
    end(&w, ended.id).await;
    let has_index = || async {
        w.s.apps
            .sites()
            .read_index(w.team.id, ended.id)
            .await
            .unwrap()
            .is_some()
    };
    assert!(has_index().await);
    // The server's collection task: nothing is collected right after the start.
    let task = tokio::spawn(w.s.apps.clone().run_static_gc());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        has_index().await,
        "the first collection ran at the start of the server"
    );
    task.abort();
    assert!(STATIC_GC_FIRST_DELAY >= STATIC_GC_EVERY);
    // After the delay the run collects (the index of the ended preview goes).
    let task = tokio::spawn(w.s.apps.clone().run_static_gc_after(Duration::ZERO));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while has_index().await {
        assert!(tokio::time::Instant::now() < deadline, "no collection ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    task.abort();
}

/// An object store whose deletes take `delay` each, one after the other, and are counted (the
/// purge tests: a slow object store). Its listings take `list_delay` for each object and are
/// counted too. With `bulk`, a delete request takes up to `DELETE_BATCH` keys, takes `delay`
/// for each of them, and answers for none of them before all are done (S3 `DeleteObjects`).
#[derive(Debug)]
struct SlowDeletes {
    inner: Arc<dyn object_store::ObjectStore>,
    delay: Duration,
    bulk: bool,
    deletes: Arc<std::sync::atomic::AtomicUsize>,
    list_delay: Duration,
    lists: Arc<std::sync::atomic::AtomicUsize>,
}

impl std::fmt::Display for SlowDeletes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SlowDeletes({})", self.inner)
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for SlowDeletes {
    async fn put_opts(
        &self,
        location: &object_store::path::Path,
        payload: object_store::PutPayload,
        opts: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &object_store::path::Path,
        opts: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &object_store::path::Path,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: futures::stream::BoxStream<
            'static,
            object_store::Result<object_store::path::Path>,
        >,
    ) -> futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>> {
        use futures::StreamExt;
        let (inner, delay, deletes) = (self.inner.clone(), self.delay, self.deletes.clone());
        if self.bulk {
            return locations
                .ready_chunks(crate::apps::static_site::DELETE_BATCH)
                .then(move |batch| {
                    let (inner, deletes) = (inner.clone(), deletes.clone());
                    async move {
                        tokio::time::sleep(delay * batch.len() as u32).await;
                        let mut out = Vec::with_capacity(batch.len());
                        for location in batch {
                            let r = async {
                                let location = location?;
                                deletes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                let mut one = inner.delete_stream(
                                    futures::stream::iter([Ok(location.clone())]).boxed(),
                                );
                                while let Some(r) = one.next().await {
                                    r?;
                                }
                                Ok(location)
                            }
                            .await;
                            out.push(r);
                        }
                        futures::stream::iter(out)
                    }
                })
                .flatten()
                .boxed();
        }
        locations
            .then(move |location| {
                let (inner, deletes) = (inner.clone(), deletes.clone());
                async move {
                    let location = location?;
                    tokio::time::sleep(delay).await;
                    deletes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut one =
                        inner.delete_stream(futures::stream::iter([Ok(location.clone())]).boxed());
                    while let Some(r) = one.next().await {
                        r?;
                    }
                    Ok(location)
                }
            })
            .boxed()
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
        use futures::StreamExt;
        self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let delay = self.list_delay;
        self.inner
            .list(prefix)
            .then(move |meta| async move {
                tokio::time::sleep(delay).await;
                meta
            })
            .boxed()
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &object_store::path::Path,
        to: &object_store::path::Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// A collection that lost its lease in the middle of a listing does not read the rest of it, also when
/// nothing is to be deleted: it holds the tenant's site lock (card IMAGE-LIFE).
#[tokio::test]
async fn a_stopped_static_gc_leaves_the_rest_of_a_listing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const OBJECTS: u32 = 40;
    let each = Duration::from_millis(100);
    let w = world().await;
    let (svc, deletes, lists) = slow_store(&w, Duration::ZERO, each);
    let t = w.team.id;
    for i in 0..OBJECTS {
        let page = bytes::Bytes::from(format!("<h1>{i}</h1>"));
        let files = [("index.html".to_owned(), page)];
        svc.sites()
            .write_site(t, Uuid::now_v7(), &files, None)
            .await
            .unwrap();
    }
    let keep = |_| crate::apps::static_site::IndexFate::Keep;
    let none = std::collections::HashSet::new();
    // From here the time is exact.
    tokio::time::pause();
    // The first listing is of the indexes, the second of the files.
    for listing in [1, 2] {
        lists.store(0, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let sweep = crate::apps::sweep_lease::with_stop(stop.clone(), async {
            let report = svc.sites().collect(t, &keep, &none, crate::now()).await;
            (report, tokio::time::Instant::now())
        });
        let lose = async {
            while lists.load(Ordering::SeqCst) < listing {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            stop.store(true, Ordering::SeqCst);
            tokio::time::Instant::now()
        };
        let ((report, ended), lost) = tokio::join!(sweep, lose);
        report.unwrap();
        assert!(ended - lost <= each * 2, "listing {listing}");
    }
    assert_eq!(deletes.load(Ordering::SeqCst), 0);
}

/// The world's app service over the same stores, with deletes of site objects that take
/// `delay` each.
fn slow_deletes(
    w: &World,
    delay: Duration,
) -> (Arc<AppService>, Arc<std::sync::atomic::AtomicUsize>) {
    let (svc, deletes, _) = slow_store(w, delay, Duration::ZERO);
    (svc, deletes)
}

/// The world's app service over the same stores, with bulk deletes of site objects that take
/// `delay` per key and answer only when the whole request is done.
fn bulk_deletes(
    w: &World,
    delay: Duration,
) -> (Arc<AppService>, Arc<std::sync::atomic::AtomicUsize>) {
    let deletes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut deps = w.s.apps.deps().clone();
    deps.sites = crate::apps::static_site::StaticSites::new(Arc::new(SlowDeletes {
        inner: w.s.apps.sites().object_store(),
        delay,
        bulk: true,
        deletes: deletes.clone(),
        list_delay: Duration::ZERO,
        lists: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    }));
    (Arc::new(AppService::new(deps)), deletes)
}

/// [`slow_deletes`] whose listings also take `list_delay` per object; also answers the count
/// of listings.
fn slow_store(
    w: &World,
    delay: Duration,
    list_delay: Duration,
) -> (
    Arc<AppService>,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let deletes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let lists = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut deps = w.s.apps.deps().clone();
    deps.sites = crate::apps::static_site::StaticSites::new(Arc::new(SlowDeletes {
        inner: w.s.apps.sites().object_store(),
        delay,
        bulk: false,
        deletes: deletes.clone(),
        list_delay,
        lists: lists.clone(),
    }));
    (Arc::new(AppService::new(deps)), deletes, lists)
}

/// Delivers the purge hook of `svc` for `app` up to `tries` times, each cut after `cut` (the
/// delivery timeout); the number of deliveries until one answered success, or `None`.
async fn deliver_purge(
    svc: &Arc<AppService>,
    tenant: crate::ids::TenantId,
    app: NodeId,
    cut: Duration,
    tries: usize,
) -> Option<usize> {
    use crate::apps::provider::PurgeHook;
    let hook = svc.static_purge();
    for n in 1..=tries {
        match tokio::time::timeout(cut, hook.app_purged(tenant, app)).await {
            Ok(Ok(())) => return Some(n),
            Ok(Err(e)) if e.http_status() == 503 => {}
            Ok(Err(e)) => panic!("{e:?}"),
            Err(_) => {}
        }
    }
    None
}

/// Previews of `app` under distinct drafts, each with its own index.
async fn previews(w: &World, app: NodeId, name: &str, n: usize) -> Vec<Uuid> {
    let site = w
        .folder(name, &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let mut ids = Vec::new();
    for i in 0..n {
        ids.push(w.preview(app, site, Some(&format!("d{i}"))).await.id);
    }
    for id in &ids {
        assert!(page(w, *id).await.is_some());
    }
    ids
}

/// Kimi run 12, W2S-1 finding 2: the purge hook of an app with many deployments on a slow
/// object store. Each delivery is cut at a timeout shorter than one full pass; every
/// delivery must make progress, so the purge ends after a few deliveries.
#[tokio::test]
async fn a_purge_of_many_sites_makes_progress_on_every_delivery() {
    use crate::apps::provider::PurgeHook;
    let w = world().await;
    let app = w.app("Many").await;
    let ids = previews(&w, app, "many site", 40).await;
    // 40 deletes of 10 ms: one pass takes 400 ms, a delivery is cut after 250 ms.
    let (svc, deletes) = slow_deletes(&w, Duration::from_millis(10));
    let hook = svc.static_purge();
    let mut finished = false;
    for _ in 0..6 {
        match tokio::time::timeout(Duration::from_millis(250), hook.app_purged(w.team.id, app))
            .await
        {
            Ok(Ok(())) => {
                finished = true;
                break;
            }
            Ok(Err(e)) => panic!("{e:?}"),
            Err(_) => {}
        }
    }
    assert!(
        finished,
        "the purge never ended ({} deletes sent)",
        deletes.load(std::sync::atomic::Ordering::SeqCst)
    );
    for id in ids {
        assert!(page(&w, id).await.is_none());
    }
    // No index deleted twice: one request per index.
    assert_eq!(deletes.load(std::sync::atomic::Ordering::SeqCst), 40);
}

/// The purge of static sites stops at its budget with `503 unavailable` (the platform delivers
/// the hook again), and the next call deletes only what is left.
#[tokio::test]
async fn a_purge_stops_at_its_budget_and_goes_on_at_the_next_call() {
    let w = world().await;
    let app = w.app("Budget").await;
    let other = w.app("Other").await;
    let ids = previews(&w, app, "budget site", 20).await;
    let kept = previews(&w, other, "other site", 1).await;
    let (svc, deletes) = slow_deletes(&w, Duration::from_millis(20));
    let err = svc
        .delete_app_sites_within(w.team.id, app, Duration::from_millis(150))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Api(a) if a.code == ErrorCode::Unavailable),
        "{err:?}"
    );
    assert_eq!(err.http_status(), 503);
    let first = deletes.load(std::sync::atomic::Ordering::SeqCst);
    assert!(first > 0 && first < 20, "{first}");
    let n = svc
        .delete_app_sites_within(w.team.id, app, Duration::from_secs(10))
        .await
        .unwrap();
    assert!(n >= (20 - first) as u64, "{n} after {first}");
    for id in ids {
        assert!(page(&w, id).await.is_none());
    }
    assert!(page(&w, kept[0]).await.is_some());
    // Nothing is left: a call after the end sends no delete.
    let before = deletes.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        svc.delete_app_sites_within(w.team.id, app, Duration::from_secs(10))
            .await
            .unwrap(),
        0
    );
    assert_eq!(deletes.load(std::sync::atomic::Ordering::SeqCst), before);
}

/// Backlog W2S-4 (Kimi re-check of the W2S-1 fix, finding 2): the indexes of other apps sort
/// before the purged app's (UUIDv7: they are older) and fill the first listing window. A purge
/// that lists the tenant's indexes and starts again at the first one on every delivery never
/// reaches the app's; the purge deletes by key, lists nothing and ends.
#[tokio::test]
async fn a_purge_ends_when_other_apps_fill_the_first_listing_window() {
    let w = world().await;
    let other = w.app("Older").await;
    let app = w.app("Newer").await;
    let kept = previews(&w, other, "older site", 12).await;
    let ids = previews(&w, app, "newer site", 3).await;
    // A listing takes 50 ms per object: a delivery cut after 250 ms sees at most 5 indexes,
    // all of the other app.
    let (svc, deletes, lists) =
        slow_store(&w, Duration::from_millis(10), Duration::from_millis(50));
    let n = deliver_purge(&svc, w.team.id, app, Duration::from_millis(250), 6).await;
    assert!(
        n.is_some(),
        "the purge never ended ({} deletes sent)",
        deletes.load(std::sync::atomic::Ordering::SeqCst)
    );
    for id in ids {
        assert!(page(&w, id).await.is_none());
    }
    for id in kept {
        assert!(page(&w, id).await.is_some());
    }
    assert_eq!(deletes.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert_eq!(
        lists.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the purge listed the tenant's objects"
    );
}

/// Kimi review of W2S-4, finding 1: a bulk delete answers only when all its keys are done
/// (S3 `DeleteObjects`). One request of the whole page (40 keys of 10 ms: 400 ms) outlasts
/// every delivery (cut after 250 ms), so a purge that sends a page in one request never moves
/// its cursor. The purge's requests start at one key and double, so each delivery stores the
/// requests that finished, and the purge ends. The page has the production size.
#[tokio::test]
async fn a_purge_ends_when_one_bulk_delete_of_a_page_outlasts_a_delivery() {
    let w = world().await;
    let app = w.app("Bulk").await;
    let other = w.app("Bulk neighbour").await;
    let ids = previews(&w, app, "bulk site", 40).await;
    let kept = previews(&w, other, "bulk neighbour site", 1).await;
    let (svc, deletes) = bulk_deletes(&w, Duration::from_millis(10));
    let n = deliver_purge(&svc, w.team.id, app, Duration::from_millis(250), 8).await;
    let n = n.unwrap_or_else(|| {
        panic!(
            "the purge never ended ({} deletes done)",
            deletes.load(std::sync::atomic::Ordering::SeqCst)
        )
    });
    assert!(
        n > 1,
        "the purge ended in one delivery: the test does not cut it"
    );
    for id in ids {
        assert!(page(&w, id).await.is_none());
    }
    assert!(page(&w, kept[0]).await.is_some());
    // A cut request deleted nothing in this store, and no finished request is sent again.
    assert_eq!(deletes.load(std::sync::atomic::Ordering::SeqCst), 40);
}

/// Backlog W2S-4 (Kimi re-check of the W2S-1 fix, finding 1): an app with a long deployment
/// history in a tenant with more rows. Each row read costs 10 ms and a delivery is cut after
/// 250 ms, so reading the tenant's 40 rows (400 ms) on every delivery never reaches a delete,
/// and even the app's own 30 rows (300 ms) do not fit into one delivery. The purge reads pages
/// of its app's rows after its stored cursor, so each delivery goes on where the last one
/// stopped.
#[tokio::test]
async fn a_purge_of_a_long_history_goes_on_from_its_stored_cursor() {
    use crate::apps::store::conformance::{app as new_app, ctx as store_ctx, deployment};
    use crate::apps::store::{AppStore, DeploymentState, Environment, memory::MemoryAppStore};
    let w = world().await;
    let t = w.team.id;
    let store = Arc::new(MemoryAppStore::new(None));
    let mut deps = w.s.apps.deps().clone();
    deps.store = store.clone();
    let svc = Arc::new(AppService::new(deps));
    svc.set_purge_page(Some(4));
    let c = store_ctx(t, w.owner);
    let (app, other) = (NodeId::new(), NodeId::new());
    store
        .insert_app(&c, new_app(app, "history"))
        .await
        .unwrap()
        .unwrap();
    store
        .insert_app(&c, new_app(other, "neighbour"))
        .await
        .unwrap()
        .unwrap();
    let files = [
        ("app.yaml".to_string(), bytes::Bytes::from_static(MANIFEST)),
        ("index.html".to_string(), bytes::Bytes::from_static(INDEX)),
    ];
    let (mut ids, mut kept) = (Vec::new(), Vec::new());
    for i in 0..40 {
        let node = if i % 4 == 3 { other } else { app };
        let d = store
            .insert_deployment(
                &c,
                deployment(node, Environment::Preview, DeploymentState::Ready),
            )
            .await
            .unwrap();
        svc.sites().write_site(t, d.id, &files, None).await.unwrap();
        if node == app {
            ids.push(d.id)
        } else {
            kept.push(d.id)
        }
    }
    assert_eq!((ids.len(), kept.len()), (30, 10));
    store.set_row_read_delay(Duration::from_millis(10));
    let n = deliver_purge(&svc, t, app, Duration::from_millis(250), 10).await;
    let n = n.expect("the purge never ended");
    assert!(
        n > 1,
        "the purge ended in one delivery: the test does not cut it"
    );
    for id in ids {
        assert!(page(&w, id).await.is_none());
    }
    for id in kept {
        assert!(page(&w, id).await.is_some());
    }
    // The cursor goes with the app's rows.
    store.remove_app(t, app).await.unwrap();
    assert_eq!(store.static_purge_cursor(t, app).await.unwrap(), None);
}

#[tokio::test]
async fn the_static_quota_counts_files_members_and_static_objects() {
    use crate::apps::store::StorageUsage;
    let w = world().await;
    let t = w.team.id;
    // A service over a memory store whose file usage the test sets.
    let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
    let mut deps = w.s.apps.deps().clone();
    deps.store = store.clone();
    let apps = AppService::new(deps);
    let limit = |members| crate::tenants::limits::tenant_limits(w.team.plan, members).storage_bytes;
    store.set_storage_usage(
        t,
        StorageUsage {
            file_bytes: limit(2) - 10_000,
            members: 2,
        },
    );
    assert_eq!(apps.static_free_bytes(t).await.unwrap(), 10_000);
    // Static objects take from the same storage.
    let page = vec![("index.html".to_string(), bytes::Bytes::from_static(INDEX))];
    apps.sites()
        .write_site(t, Uuid::now_v7(), &page, None)
        .await
        .unwrap();
    let stored = apps.sites().stored_bytes(t).await.unwrap();
    assert_eq!(apps.static_free_bytes(t).await.unwrap(), 10_000 - stored);
    // A new byte does not fit when the files fill the storage; content stored already does.
    store.set_storage_usage(
        t,
        StorageUsage {
            file_bytes: limit(2),
            members: 2,
        },
    );
    assert_eq!(apps.static_free_bytes(t).await.unwrap(), 0);
    let new = crate::apps::static_site::SiteNeed {
        contents: vec![(crate::blobs::Hash::of(b"x"), 1)],
        index_bytes: 0,
    };
    let err = apps.check_static_quota(t, &new).await.unwrap_err();
    assert!(
        matches!(&err, Error::Api(a) if a.code == ErrorCode::QuotaExceeded),
        "{err:?}"
    );
    // The stored content costs nothing; its new index does.
    let mut same = crate::apps::static_site::SiteNeed::of(&page, None).unwrap();
    assert!(apps.check_static_quota(t, &same).await.is_err());
    same.index_bytes = 0;
    apps.check_static_quota(t, &same).await.unwrap();
    // A team's storage grows with its members.
    store.set_storage_usage(
        t,
        StorageUsage {
            file_bytes: limit(2),
            members: 3,
        },
    );
    apps.check_static_quota(t, &new).await.unwrap();
}

// ---------------------------------------------------------------------------- node22 (I6-13)

#[path = "image_tests.rs"]
mod image_tests;

// Card PREV-START: a fresh preview through the pipeline with the run tokens on.
#[path = "run_token_tests.rs"]
mod run_token_tests;

mod node22_pipeline {
    use super::*;
    use crate::apps::deployments::node22::{self as n22, Node22, Node22Settings};
    use crate::runtime::{
        EnvValue, ImageRef, InstanceState, MemoryBuilder, MemoryDriver, MemoryRegistry,
        MemoryUsage, Route, RuntimeDriver, WorkloadKind,
    };

    const SERVER: &[u8] = b"runtime: node22\nstart: node server.js\nenv:\n  GREETING: hello\n";
    const SERVER_JS: &[u8] =
        b"require('http').createServer((q, s) => s.end('hi')).listen(process.env.PORT)\n";

    /// The memory driver, with the instances that were started and stopped. With `stall`,
    /// an instance never leaves `starting`.
    struct Counting {
        inner: MemoryDriver,
        started: Mutex<Vec<crate::runtime::InstanceId>>,
        stopped: Mutex<Vec<crate::runtime::InstanceId>>,
        stall: std::sync::atomic::AtomicBool,
        /// Every instance shows as ended by the platform.
        killed: std::sync::atomic::AtomicBool,
        /// What [`RuntimeDriver::narrows_egress`] answers.
        narrows: std::sync::atomic::AtomicBool,
        /// A start takes this long before it reaches the memory driver.
        start_delay: Mutex<Duration>,
        /// A status request takes this long.
        status_delay: Mutex<Duration>,
    }

    impl Counting {
        fn stalled(
            &self,
            mut st: crate::runtime::InstanceStatus,
        ) -> crate::runtime::InstanceStatus {
            if self.stall.load(std::sync::atomic::Ordering::SeqCst) {
                st.state = InstanceState::Starting;
                st.health = crate::runtime::Health::Unknown;
            }
            if self.killed.load(std::sync::atomic::Ordering::SeqCst) {
                st.state = InstanceState::Exited(crate::runtime::ExitStatus::of(
                    crate::runtime::ExitReason::Killed,
                ));
            }
            st
        }
    }

    /// The memory builder behind a gate: a build waits until the gate opens.
    struct Gated {
        inner: MemoryBuilder,
        waiting: std::sync::atomic::AtomicUsize,
        open: tokio::sync::watch::Receiver<bool>,
    }

    #[async_trait::async_trait]
    impl crate::runtime::Builder for Gated {
        fn name(&self) -> &str {
            "gated"
        }
        async fn build(
            &self,
            input: crate::runtime::BuildInput,
        ) -> std::result::Result<crate::runtime::BuildOutput, crate::runtime::RuntimeError>
        {
            self.waiting
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut open = self.open.clone();
            let _ = open.wait_for(|o| *o).await;
            self.inner.build(input).await
        }
    }

    #[async_trait::async_trait]
    impl RuntimeDriver for Counting {
        fn name(&self) -> &str {
            "counting"
        }
        fn narrows_egress(&self) -> bool {
            self.narrows.load(std::sync::atomic::Ordering::SeqCst)
        }
        async fn start(
            &self,
            spec: crate::runtime::WorkloadSpec,
        ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError>
        {
            let delay = *self.start_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
            let st = self.inner.start(spec).await?;
            self.started.lock().unwrap().push(st.id);
            Ok(self.stalled(st))
        }
        async fn status(
            &self,
            t: TenantId,
            i: crate::runtime::InstanceId,
        ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError>
        {
            let delay = *self.status_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
            Ok(self.stalled(self.inner.status(t, i).await?))
        }
        async fn stop(
            &self,
            t: TenantId,
            i: crate::runtime::InstanceId,
        ) -> std::result::Result<(), crate::runtime::RuntimeError> {
            self.stopped.lock().unwrap().push(i);
            self.inner.stop(t, i).await
        }
        async fn touch(
            &self,
            t: TenantId,
            i: crate::runtime::InstanceId,
        ) -> std::result::Result<(), crate::runtime::RuntimeError> {
            self.inner.touch(t, i).await
        }
        async fn wake(
            &self,
            t: TenantId,
            i: crate::runtime::InstanceId,
        ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError>
        {
            self.inner.wake(t, i).await
        }
        async fn logs(
            &self,
            t: TenantId,
            i: crate::runtime::InstanceId,
            after: Option<u64>,
            limit: usize,
        ) -> std::result::Result<Vec<crate::runtime::LogLine>, crate::runtime::RuntimeError>
        {
            self.inner.logs(t, i, after, limit).await
        }
        async fn rotate_token(
            &self,
            t: TenantId,
            i: crate::runtime::InstanceId,
            token: crate::runtime::SecretValue,
        ) -> std::result::Result<(), crate::runtime::RuntimeError> {
            self.inner.rotate_token(t, i, token).await
        }
    }

    impl Counting {
        /// The started instances that were not stopped.
        fn left_running(&self) -> Vec<crate::runtime::InstanceId> {
            let stopped = self.stopped.lock().unwrap().clone();
            self.started
                .lock()
                .unwrap()
                .iter()
                .filter(|i| !stopped.contains(i))
                .copied()
                .collect()
        }
    }

    /// A world whose apps area runs node22 over one in-memory registry: the memory builder
    /// pushes there and the memory driver starts only what is there.
    async fn node22_world() -> (World, Arc<Counting>) {
        let (w, driver, _) = node22_world_with(
            None,
            Node22Settings {
                start_wait: Duration::from_secs(5),
                ..Node22Settings::default()
            },
        )
        .await;
        (w, driver)
    }

    /// [`node22_world`] with these settings; with `gate`, every build waits until the gate
    /// opens (the builder is returned too).
    async fn node22_world_with(
        gate: Option<tokio::sync::watch::Receiver<bool>>,
        settings: Node22Settings,
    ) -> (World, Arc<Counting>, Option<Arc<Gated>>) {
        node22_world_limited(
            gate,
            settings,
            crate::apps::limits::WorkspaceLimits::default(),
        )
        .await
    }

    /// [`node22_world_with`] with these workspace limits (card LIM-1).
    async fn node22_world_limited(
        gate: Option<tokio::sync::watch::Receiver<bool>>,
        settings: Node22Settings,
        limits: crate::apps::limits::WorkspaceLimits,
    ) -> (World, Arc<Counting>, Option<Arc<Gated>>) {
        let mut w = world().await;
        let registry = MemoryRegistry::new();
        let usage = Arc::new(MemoryUsage::new());
        let driver = Arc::new(Counting {
            inner: MemoryDriver::new(registry.clone(), usage.clone()),
            started: Mutex::default(),
            stopped: Mutex::default(),
            stall: std::sync::atomic::AtomicBool::new(false),
            killed: std::sync::atomic::AtomicBool::new(false),
            narrows: std::sync::atomic::AtomicBool::new(false),
            start_delay: Mutex::new(Duration::ZERO),
            status_delay: Mutex::new(Duration::ZERO),
        });
        let mut parts = crate::apps::AppParts::memory(None);
        parts.runtime = driver.clone();
        parts.config.limits = limits;
        crate::apps::install(&mut w.s, parts).unwrap();
        let memory = MemoryBuilder::new(registry, usage);
        let (builder, gated): (Arc<dyn crate::runtime::Builder>, _) = match gate {
            Some(open) => {
                let g = Arc::new(Gated {
                    inner: memory,
                    waiting: std::sync::atomic::AtomicUsize::new(0),
                    open,
                });
                (g.clone(), Some(g))
            }
            None => (Arc::new(memory), None),
        };
        w.s.apps.set_node22(Node22 {
            builder,
            settings,
            tokens: None,
        });
        (w, driver, gated)
    }

    async fn row(w: &World, app: NodeId, id: Uuid) -> DeploymentRow {
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
    }

    /// The staging app of the first sandbox (deploy/staging/testapps/node22-secret, as in the
    /// repository) uploaded as a folder: its preview keeps `secrets` in the stored manifest, and
    /// `listAppSecrets` lists SBX1_TEST_SECRET without a value before the first publish, so the
    /// person can enter the value and then publish (the W-4 flow). The bug report of 2026-12-04
    /// (a preview manifest without `secrets`) came from an upload of the older app.yaml of
    /// card SBX-1, which had no `secrets` line.
    #[tokio::test]
    async fn the_staging_secret_app_lists_its_secret_from_a_preview() {
        const DIR: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/staging/testapps/node22-secret"
        );
        let files: Vec<(&str, Vec<u8>)> = ["app.yaml", "server.js", "package.json"]
            .into_iter()
            .map(|f| (f, std::fs::read(format!("{DIR}/{f}")).unwrap()))
            .collect();
        assert!(
            String::from_utf8_lossy(&files[0].1).contains("\nsecrets: [SBX1_TEST_SECRET]"),
            "the test app declares its secret"
        );
        let (w, _driver) = node22_world().await;
        let app = w.app("node22-secret").await;
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (*n, d.as_slice())).collect();
        let src = w.folder("node22-secret src", &refs).await;
        let d = w.preview(app, src, None).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        assert_eq!(
            d.manifest.as_ref().unwrap()["secrets"],
            serde_json::json!(["SBX1_TEST_SECRET"])
        );
        // The stored row holds it too (the manifest a later read or the sweeper sees).
        assert_eq!(
            row(&w, app, d.id).await.manifest.unwrap()["secrets"],
            serde_json::json!(["SBX1_TEST_SECRET"])
        );
        let list = w.s.apps.list_app_secrets(&w.m(), app).await.unwrap();
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0].name, "SBX1_TEST_SECRET");
        assert_eq!(list[0].kind, crate::apps::secrets::SecretKind::Entered);
        assert!(!list[0].set && !list[0].preview);
        // Without the value the publish is refused, naming the secret.
        let e =
            w.s.apps
                .publish_deployment(
                    &w.m(),
                    app,
                    d.id,
                    PublishDeployment::default(),
                    "https://ruum.test",
                )
                .await
                .unwrap_err();
        assert_eq!(e.to_api().details.unwrap()["secret"], "SBX1_TEST_SECRET");
    }

    #[tokio::test]
    async fn a_node22_preview_builds_records_its_image_and_starts() {
        let (w, driver) = node22_world().await;
        let app = w.app("Greeter").await;
        let src = w
            .folder(
                "greeter src",
                &[("app.yaml", SERVER), ("server.js", SERVER_JS)],
            )
            .await;
        let d = w.deploy(&w.m(), app, src, None).await.unwrap();
        assert_eq!(stage(&d, "build")["state"], "pending");
        let d = w.settled(app, d.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        for s in ["build", "image", "start", "check"] {
            assert_eq!(stage(&d, s)["state"], "done", "{s}: {:?}", d.stages);
        }
        assert_eq!(stage(&d, "test")["state"], "skipped");
        assert_eq!(d.check.as_ref().unwrap()["passed"], true);
        // The image is the build's digest, stored once; no site index exists.
        let r = row(&w, app, d.id).await;
        let digest = r.image_digest.clone().expect("an image digest");
        assert!(
            digest.starts_with("sha256:") && digest.len() == 71,
            "{digest}"
        );
        assert!(
            w.s.apps
                .deps()
                .sites
                .read_index(w.team.id, d.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !w.s.apps
                .store()
                .set_image_digest(w.team.id, d.id, &digest)
                .await
                .unwrap(),
            "a ready deployment takes no second image"
        );
        // The start check left no running instance: the first request starts it.
        assert_eq!(driver.started.lock().unwrap().len(), 1);
        assert!(driver.left_running().is_empty());
        // The spec maker of the sandbox directory: the image by digest, PORT and the plain
        // env, the egress proxy only, a service with its health check and scale to zero.
        let spec = w.s.apps.server_spec(&r).await.unwrap().expect("a spec");
        assert_eq!(spec.identity.deployment, d.id);
        assert_eq!(spec.identity.tenant, w.team.id);
        assert!(matches!(&spec.image, ImageRef::Oci(x) if x.as_str() == digest));
        assert!(spec.command.is_empty());
        let env: Vec<(String, String)> = spec
            .env
            .iter()
            .map(|e| match &e.value {
                EnvValue::Plain(v) => (e.name.clone(), v.clone()),
                EnvValue::Secret(_) => (e.name.clone(), "<secret>".into()),
            })
            .collect();
        assert_eq!(
            env,
            vec![
                ("PORT".to_owned(), "8080".to_owned()),
                ("GREETING".to_owned(), "hello".to_owned())
            ]
        );
        assert_eq!(spec.routes, vec![Route::EgressProxy]);
        let WorkloadKind::Service(svc) = &spec.kind else {
            panic!("not a service");
        };
        assert_eq!(svc.port, n22::PORT);
        assert_eq!(svc.health.as_ref().unwrap().path, "/");
        assert!(svc.idle_timeout.is_some());
        assert_eq!(spec.limits.memory_bytes, 256 * 1024 * 1024);
        spec.validate().unwrap();
        // The directory's start of that spec runs (the memory driver finds the image).
        let st = driver.start(spec).await.unwrap();
        assert_ne!(st.state, InstanceState::Stopped);
        driver.stop(w.team.id, st.id).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_build_fails_the_stage_build_with_its_reason() {
        let (w, _) = node22_world().await;
        let app = w.app("Broken").await;
        let src = w
            .folder(
                "broken src",
                &[
                    ("app.yaml", SERVER),
                    ("server.js", b"// ruum-memory-builder:fail\n"),
                ],
            )
            .await;
        let d = w.deploy(&w.m(), app, src, None).await.unwrap();
        let d = w.settled(app, d.id).await;
        assert_eq!(d.state, DeploymentState::Failed);
        let b = stage(&d, "build");
        assert_eq!(b["state"], "failed");
        assert!(
            b["message"]
                .as_str()
                .unwrap()
                .contains("exited with code 1"),
            "{b}"
        );
        for s in ["image", "start", "check"] {
            assert_eq!(stage(&d, s)["state"], "skipped", "{s}");
        }
        assert!(row(&w, app, d.id).await.image_digest.is_none());
    }

    #[tokio::test]
    async fn a_publish_copies_the_image_and_a_rollback_keeps_it() {
        let (w, _) = node22_world().await;
        let app = w.app("Greeter live").await;
        let v1 = w
            .folder("v1", &[("app.yaml", SERVER), ("server.js", SERVER_JS)])
            .await;
        let p1 = w.preview(app, v1, None).await;
        let Published::Live(l1) = w.publish(&w.m(), app, p1.id).await.unwrap() else {
            panic!("not live");
        };
        assert_eq!(stage(&l1, "build")["state"], "done");
        let d1 = row(&w, app, p1.id).await.image_digest;
        assert!(d1.is_some());
        assert_eq!(row(&w, app, l1.id).await.image_digest, d1);
        let v2 = w
            .folder(
                "v2",
                &[("app.yaml", SERVER), ("server.js", b"// version two\n")],
            )
            .await;
        let p2 = w.preview(app, v2, None).await;
        let Published::Live(l2) = w.publish(&w.m(), app, p2.id).await.unwrap() else {
            panic!("not live");
        };
        let d2 = row(&w, app, l2.id).await.image_digest;
        assert_ne!(d1, d2);
        // A rollback to the first release runs its image again.
        let Published::Live(back) = w.publish(&w.m(), app, l1.id).await.unwrap() else {
            panic!("not live");
        };
        assert_eq!(row(&w, app, back.id).await.image_digest, d1);
        assert_eq!(w.live(app).await, Some(back.id));
        // The live spec names the live environment.
        let spec =
            w.s.apps
                .server_spec(&row(&w, app, back.id).await)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(spec.identity.environment, crate::runtime::Environment::Live);
    }

    /// A node22 app and its source folder.
    async fn server_app(w: &World, name: &str) -> (NodeId, NodeId) {
        let app = w.app(name).await;
        let src = w
            .folder(
                &format!("{name} src"),
                &[("app.yaml", SERVER), ("server.js", SERVER_JS)],
            )
            .await;
        (app, src)
    }

    /// An app whose app.yaml asks for `resources`.
    async fn sized_app(w: &World, name: &str, resources: &str) -> (NodeId, NodeId) {
        let app = w.app(name).await;
        let src = sized_source(w, &format!("{name} src"), resources).await;
        (app, src)
    }

    async fn sized_source(w: &World, name: &str, resources: &str) -> NodeId {
        let yaml = format!(
            "{}resources: {resources}\n",
            std::str::from_utf8(SERVER).unwrap()
        );
        w.folder(
            name,
            &[("app.yaml", yaml.as_bytes()), ("server.js", SERVER_JS)],
        )
        .await
    }

    async fn status(w: &World, app: NodeId) -> (crate::providers::ProviderState, Option<String>) {
        let s = w.s.apps.get(&w.m(), app).await.unwrap().status;
        assert_eq!(s.reason.is_some(), s.message.is_some(), "{s:?}");
        (s.state, s.reason)
    }

    fn pointer(e: Error) -> (ErrorCode, String) {
        let e = e.to_api();
        assert_eq!(e.hint.as_deref(), Some("runtime_not_ready"));
        let pointer = e.details.unwrap()["pointer"].as_str().unwrap().to_owned();
        (e.code, pointer)
    }

    /// Card LR-5b: with the setting off, an author gets the same answer as before. What deploys without
    /// it goes on to deploy.
    #[tokio::test]
    async fn without_a_keeper_an_app_cannot_ask_to_be_always_on() {
        let (w, _) = node22_world().await;
        let want = (ErrorCode::Conflict, "/resources/min_instances".to_owned());
        for (n, ask) in ["1", "1.0", "2"].into_iter().enumerate() {
            let resources = format!("{{ min_instances: {ask}, max_instances: 3 }}");
            let (app, src) = sized_app(&w, &format!("Awake {n}"), &resources).await;
            let e = w.deploy(&w.m(), app, src, None).await.unwrap_err();
            assert_eq!(pointer(e), want, "{ask}");
        }
        let (app, src) = sized_app(&w, "Two at most", "{ max_instances: 2 }").await;
        let p = w.preview(app, src, None).await;
        w.publish_live(&w.m(), app, p.id).await;
        // A static site has no instance: the number says nothing about it.
        let site = w
            .folder(
                "site src",
                &[
                    (
                        "app.yaml",
                        b"runtime: static\nresources: { min_instances: 1 }\n",
                    ),
                    ("index.html", INDEX),
                ],
            )
            .await;
        let app = w.app("Site").await;
        let p = w.preview(app, site, None).await;
        w.publish_live(&w.m(), app, p.id).await;
        assert_eq!(
            status(&w, app).await,
            (crate::providers::ProviderState::Ready, None)
        );
    }

    /// Card LR-5b: one always-on app of a space goes live; the author reads why the others do not.
    #[tokio::test]
    async fn one_app_of_a_space_goes_live_always_on() {
        use crate::providers::ProviderState::Ready;
        let waiting = (Ready, Some("always_on_waiting".to_owned()));
        let (w, _) = node22_world().await;
        w.s.apps.set_always_on(true);
        let ask = "{ min_instances: 1, max_instances: 2 }";
        let (two, src) = sized_app(&w, "Two", "{ min_instances: 2, max_instances: 2 }").await;
        let e = w.deploy(&w.m(), two, src, None).await.unwrap_err();
        assert_eq!(
            pointer(e),
            (ErrorCode::Conflict, "/resources/min_instances".to_owned())
        );

        let (first, src) = sized_app(&w, "First app", ask).await;
        let (second, src2) = sized_app(&w, "Second app", ask).await;
        let p = w.preview(first, src, None).await;
        assert_eq!(stage(&p, "start")["message"], super::stages::PREVIEW_SLEEPS);
        let p2 = w.preview(second, src2, None).await;
        w.publish_live(&w.m(), first, p.id).await;
        // Nothing keeps it in this test, so it is down.
        assert_eq!(status(&w, first).await, waiting);

        let e = w.publish(&w.m(), second, p2.id).await.unwrap_err();
        let agent = w.agent(Role::Edit).await;
        let by_agent = w.publish(&agent, second, p2.id).await.unwrap_err();
        for e in [e.to_api(), by_agent.to_api()] {
            assert_eq!(e.code, ErrorCode::PlanLimitReached);
            // The page reads these names (web/src/pages/apps/AppError.tsx).
            let details = e.details.as_ref().unwrap();
            assert_eq!(
                (&details["limit"], &details["max"]),
                (&json!("always_on_apps"), &json!(1))
            );
            // The caller may not see the other app.
            let text = format!("{e:?}");
            assert!(!text.contains("First app") && !text.contains(&first.to_string()));
        }
        assert_eq!(w.live(second).await, None);

        // The first app gives its place back. A rollback to its old version goes through, for a person
        // and for an agent that asks one, but the older app does not take the place again (card ALWAYSON2).
        let old = w.live(first).await.unwrap();
        let src = sized_source(&w, "asleep", "{ min_instances: 0 }").await;
        let p = w.preview(first, src, None).await;
        assert_eq!(stage(&p, "start")["message"], Value::Null);
        w.publish_live(&w.m(), first, p.id).await;
        assert_eq!(status(&w, first).await, (Ready, None));
        w.publish_live(&w.m(), second, p2.id).await;
        let asked = w.publish(&agent, first, old).await.unwrap();
        assert!(matches!(asked, Published::ApprovalRequired(_)));
        w.publish_live(&w.m(), first, old).await;
        let store = w.s.apps.store();
        let kept = || async { store.always_on_places(w.team.id).await.unwrap().unwrap() };
        assert_eq!(kept().await.kept(), [second]);
        assert_eq!(status(&w, first).await, waiting);
        // Who may only look at the app reads nothing about the other one.
        let text = async |ctx: &Context| {
            let status = w.s.apps.get(ctx, first).await.unwrap().status;
            assert_eq!((status.state, status.reason), waiting);
            status.message.unwrap()
        };
        assert!(text(&w.m()).await.contains("Another app"));
        let read = text(&w.agent(Role::View).await).await;
        assert!(
            !read.contains("nother") && !read.contains("space"),
            "{read}"
        );

        // The setting goes off: the old version comes back and sleeps, and nothing new asks for it.
        let src = sized_source(&w, "asleep again", "{ min_instances: 0 }").await;
        let p = w.preview(first, src, None).await;
        w.publish_live(&w.m(), first, p.id).await;
        let ready = {
            let src = sized_source(&w, "awake again", ask).await;
            w.preview(second, src, None).await
        };
        w.s.apps.set_always_on(false);
        w.publish_live(&w.m(), first, old).await;
        assert_eq!(status(&w, first).await, waiting);
        let e = w.publish(&w.m(), second, ready.id).await.unwrap_err();
        assert_eq!(pointer(e).0, ErrorCode::Conflict);
    }

    /// Card LR-5b: a publish needs no free sandbox place, and the status says what the app waits for.
    #[tokio::test]
    async fn an_always_on_app_goes_live_in_a_full_space() {
        use crate::apps::store::{Admission, Environment as Env};
        use crate::providers::ProviderState::{Degraded, Ready};
        let limits = crate::apps::limits::WorkspaceLimits {
            sandboxes: 1,
            ..Default::default()
        };
        let settings = Node22Settings {
            start_wait: Duration::from_secs(5),
            ..Node22Settings::default()
        };
        let (w, _, _) = node22_world_limited(None, settings, limits).await;
        w.s.apps.set_always_on(true);
        let long = Duration::from_secs(600);
        let store = w.s.apps.store();
        let (app, src) = sized_app(&w, "Awake", "{ min_instances: 1 }").await;
        let p = w.preview(app, src, None).await;
        let admit = |id, env| store.admit_sandbox(w.team.id, id, env, 1, long);
        assert_eq!(
            admit(p.id, Env::Preview).await.unwrap(),
            Admission::Admitted
        );
        w.publish_live(&w.m(), app, p.id).await;
        let live = w.live(app).await.unwrap();
        let waits = Some("always_on_waiting".to_owned());
        assert_eq!(status(&w, app).await, (Degraded, waits));
        assert_eq!(
            admit(live, Env::Live).await.unwrap(),
            Admission::Full { limit: 1 }
        );
        store.set_always_on(None);
        // Only for this test: the app gets a place.
        store
            .admit_sandbox(w.team.id, live, Env::Live, 9, long)
            .await
            .unwrap();
        w.s.apps.set_always_on(true);
        assert_eq!(status(&w, app).await, (Ready, None));
    }

    /// The schema takes `512.0` for a whole number, and so does the platform (card LR-5b).
    #[test]
    fn whole_numbers_are_read_in_one_way() {
        let plan = crate::apps::plan::AppPlanLimits::of(crate::tenants::Plan::Team);
        for (n, mb, secs) in [
            (serde_json::json!(512), 512, 512),
            (serde_json::json!(512.0), 512, 512),
            (serde_json::json!(512.5), n22::DEFAULT_MEMORY_MB, 30),
            (serde_json::json!(-1.0), n22::DEFAULT_MEMORY_MB, 30),
            (serde_json::json!("512"), n22::DEFAULT_MEMORY_MB, 30),
        ] {
            let m = serde_json::json!({ "resources": { "memory_mb": n }, "health": { "timeout_seconds": n } });
            assert_eq!(n22::memory_mb(&m, &plan), mb, "{m}");
            assert_eq!(n22::health_timeout(&m), Duration::from_secs(secs), "{m}");
        }
    }

    /// Queued node22 builds never stop another tenant's static deployment (review I6-13, 1):
    /// node22 previews hold at most all deploy slots but one through their builds, and one
    /// more is refused at once instead of taking the last slot.
    #[tokio::test]
    async fn queued_node22_builds_leave_a_slot_for_a_static_deploy() {
        let (open_tx, open_rx) = tokio::sync::watch::channel(false);
        // Each workspace may run two builds here (card LIM-1), so tenant A's two previews both
        // reach the builder and hold their deploy slots there, as before the workspace limit.
        let (a, _, gated) = node22_world_limited(
            Some(open_rx),
            Node22Settings {
                start_wait: Duration::from_secs(5),
                ..Node22Settings::default()
            },
            crate::apps::limits::WorkspaceLimits {
                builds: 2,
                ..crate::apps::limits::WorkspaceLimits::default()
            },
        )
        .await;
        let gated = gated.unwrap();
        let b = a.other_team().await;
        let c = a.other_team().await;
        // Tenant A: two node22 previews (its share), tenant B: one; all wait in their builds.
        let mut running = Vec::new();
        for (w, n) in [(&a, 0), (&a, 1), (&b, 2)] {
            let (app, src) = server_app(w, &format!("Server {n}")).await;
            let d = w.deploy(&w.m(), app, src, None).await.unwrap();
            running.push((w, app, d.id));
        }
        assert_eq!(running.len(), SERVER_DEPLOYS);
        for _ in 0..200 {
            if gated.waiting.load(std::sync::atomic::Ordering::SeqCst) == SERVER_DEPLOYS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            gated.waiting.load(std::sync::atomic::Ordering::SeqCst),
            SERVER_DEPLOYS
        );
        // One more node22 preview (tenant B's second) is refused at once.
        let (app, src) = server_app(&b, "Server 3").await;
        let started = std::time::Instant::now();
        let err = b.deploy(&b.m(), app, src, None).await.unwrap_err();
        assert!(
            started.elapsed() < DEPLOY_SLOT_WAIT,
            "the refusal waited for a slot"
        );
        let Error::Api(e) = err else {
            panic!("{err:?}");
        };
        assert_eq!(e.code, ErrorCode::Conflict);
        assert!(e.retry_after.is_some());
        // Tenant C's static deployment runs to the end while the builds still wait.
        let app = c.app("Static site").await;
        let site = c
            .folder("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
            .await;
        let started = std::time::Instant::now();
        let d = c.deploy(&c.m(), app, site, None).await.unwrap();
        assert!(started.elapsed() < DEPLOY_SLOT_WAIT);
        let d = c.settled(app, d.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        // The builds go on: every node22 preview ends ready.
        open_tx.send(true).unwrap();
        for (w, app, id) in running {
            let d = w.settled(app, id).await;
            assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        }
    }

    /// The stage `build` of a deployment as stored.
    async fn build_stage(w: &World, app: NodeId, id: Uuid) -> Value {
        let stages = row(w, app, id).await.stages;
        stages
            .as_array()
            .and_then(|l| l.iter().find(|s| s["name"] == "build"))
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Card LIM-1: a workspace runs at most its build limit at once. A preview beyond it waits
    /// with its stage `build` `pending` and the error `workspace_limit_reached` (hint `builds`,
    /// `waiting: true`), and builds when a slot is free; another workspace is not held up; a
    /// publish whose start needs a build slot is refused at once with `429` and `Retry-After`.
    #[tokio::test]
    async fn a_build_waits_for_a_free_build_slot_of_its_workspace() {
        let (open_tx, open_rx) = tokio::sync::watch::channel(false);
        let limits = crate::apps::limits::WorkspaceLimits {
            builds: 1,
            build_poll: Duration::from_millis(50),
            ..crate::apps::limits::WorkspaceLimits::default()
        };
        let (a, _, gated) = node22_world_limited(
            Some(open_rx),
            Node22Settings {
                start_wait: Duration::from_secs(5),
                ..Node22Settings::default()
            },
            limits,
        )
        .await;
        let gated = gated.unwrap();
        let b = a.other_team().await;
        let waiting = |n: usize| {
            let g = gated.clone();
            async move {
                for _ in 0..300 {
                    if g.waiting.load(std::sync::atomic::Ordering::SeqCst) >= n {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                false
            }
        };
        let (app1, src1) = server_app(&a, "Limited 1").await;
        let p1 = a.deploy(&a.m(), app1, src1, None).await.unwrap();
        assert!(waiting(1).await, "the first build reaches the builder");
        let (app2, src2) = server_app(&a, "Limited 2").await;
        let p2 = a.deploy(&a.m(), app2, src2, None).await.unwrap();
        // The second one waits for the slot: pending, with the reason.
        let mut stage = Value::Null;
        for _ in 0..300 {
            stage = build_stage(&a, app2, p2.id).await;
            if !stage["error"].is_null() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(stage["state"], "pending", "{stage}");
        assert_eq!(stage["error"]["code"], "workspace_limit_reached", "{stage}");
        assert_eq!(stage["error"]["hint"], "builds");
        assert_eq!(stage["error"]["details"]["limit"], 1);
        assert_eq!(stage["error"]["details"]["waiting"], true);
        assert_eq!(
            row(&a, app2, p2.id).await.state,
            DeploymentState::Running,
            "a waiting preview is not refused"
        );
        // Another workspace builds meanwhile.
        let (appb, srcb) = server_app(&b, "Other workspace").await;
        let pb = b.deploy(&b.m(), appb, srcb, None).await.unwrap();
        assert!(waiting(2).await, "another workspace's build is not held up");
        assert_eq!(
            gated.waiting.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the waiting preview did not reach the builder"
        );
        // The builds go on: the waiting one builds after the first, and its mark goes.
        open_tx.send(true).unwrap();
        for (w, app, id) in [(&a, app1, p1.id), (&b, appb, pb.id), (&a, app2, p2.id)] {
            let d = w.settled(app, id).await;
            assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        }
        let stage = build_stage(&a, app2, p2.id).await;
        assert_eq!(stage["state"], "done", "{stage}");
        assert!(stage["error"].is_null(), "{stage}");
        // A build that holds the slot: a publish of the same workspace is refused at once.
        open_tx.send(false).unwrap();
        let (app3, src3) = server_app(&a, "Limited 3").await;
        let p3 = a.deploy(&a.m(), app3, src3, None).await.unwrap();
        assert!(waiting(4).await, "the third build reaches the builder");
        let err = a.publish(&a.m(), app1, p1.id).await.unwrap_err();
        let Error::Api(e) = err else {
            panic!("{err:?}");
        };
        assert_eq!(e.code, ErrorCode::WorkspaceLimitReached, "{e:?}");
        assert_eq!(e.hint.as_deref(), Some("builds"));
        assert!(e.retry_after.is_some());
        assert_eq!(a.live(app1).await, None, "nothing went live");
        // Another workspace's publish is not refused.
        assert!(matches!(
            b.publish(&b.m(), appb, pb.id).await.unwrap(),
            Published::Live(_)
        ));
        open_tx.send(true).unwrap();
        let d = a.settled(app3, p3.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        // The slot is free again (its release runs in a task).
        let mut published = None;
        for _ in 0..100 {
            match a.publish(&a.m(), app1, p1.id).await {
                Ok(p) => {
                    published = Some(p);
                    break;
                }
                Err(Error::Api(e)) if e.code == ErrorCode::WorkspaceLimitReached => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => panic!("{e:?}"),
            }
        }
        assert!(matches!(published, Some(Published::Live(_))));
    }

    /// Card LIM-1: a preview that waits longer than the limits' `build_wait` for a build slot
    /// fails its stage `build` with `workspace_limit_reached` (`waiting: false`), and the build
    /// that held the slot is not affected.
    #[tokio::test]
    async fn a_build_that_waits_too_long_fails_with_the_limit() {
        let (open_tx, open_rx) = tokio::sync::watch::channel(false);
        let limits = crate::apps::limits::WorkspaceLimits {
            builds: 1,
            build_poll: Duration::from_millis(50),
            build_wait: Duration::from_millis(400),
            ..crate::apps::limits::WorkspaceLimits::default()
        };
        let (a, _, gated) = node22_world_limited(
            Some(open_rx),
            Node22Settings {
                start_wait: Duration::from_secs(5),
                ..Node22Settings::default()
            },
            limits,
        )
        .await;
        let gated = gated.unwrap();
        let (app1, src1) = server_app(&a, "Holder").await;
        let p1 = a.deploy(&a.m(), app1, src1, None).await.unwrap();
        for _ in 0..300 {
            if gated.waiting.load(std::sync::atomic::Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (app2, src2) = server_app(&a, "Too late").await;
        let p2 = a.deploy(&a.m(), app2, src2, None).await.unwrap();
        let d = a.settled(app2, p2.id).await;
        assert_eq!(d.state, DeploymentState::Failed, "{:?}", d.stages);
        let stage = build_stage(&a, app2, p2.id).await;
        assert_eq!(stage["state"], "failed", "{stage}");
        assert_eq!(stage["error"]["code"], "workspace_limit_reached");
        assert_eq!(stage["error"]["hint"], "builds");
        assert_eq!(stage["error"]["details"]["waiting"], false);
        open_tx.send(true).unwrap();
        let d = a.settled(app1, p1.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
    }

    /// A build that finds no free build slot in time fails its stage `build` with
    /// `build_unavailable` and a "try again" hint (review I6-13, 1).
    #[test]
    fn a_busy_builder_fails_the_build_with_try_again() {
        let e = n22::build_error(&crate::runtime::RuntimeError::Unavailable {
            reason: "every build slot is busy; try again in a few minutes".into(),
        });
        assert_eq!(e.stage, "build");
        assert_eq!(e.reason, "build_unavailable");
        assert!(e.hint.as_deref().unwrap().contains("try again"));
        assert_eq!(e.details["runtime_error"], "runtime_unavailable");
    }

    /// The start before a publish runs inside the request: it waits at most
    /// `publish_start_wait`, also when the manifest's health timeout is longer (review I6-13,
    /// 3), and its instance is stopped.
    #[tokio::test]
    async fn the_start_before_a_publish_has_its_own_lower_cap() {
        let settings = Node22Settings {
            start_wait: Duration::from_secs(120),
            publish_start_wait: Duration::from_secs(1),
            ..Node22Settings::default()
        };
        let slow: Value = serde_json::json!({
            "runtime": "node22", "start": "node server.js",
            "health": { "path": "/", "timeout_seconds": 90 },
        });
        assert_eq!(
            n22::start_check_wait(&slow, &settings, false),
            Duration::from_secs(120)
        );
        assert_eq!(
            n22::start_check_wait(&slow, &settings, true),
            Duration::from_secs(1)
        );
        let defaults = Node22Settings::default();
        assert_eq!(
            n22::start_check_wait(&slow, &defaults, true),
            Duration::from_secs(60),
            "the default stays well below the default request timeout of 120 s"
        );
        let (w, driver, _) = node22_world_with(None, settings).await;
        let app = w.app("Slow start").await;
        let src = w
            .folder(
                "slow src",
                &[
                    (
                        "app.yaml",
                        b"runtime: node22\nstart: node server.js\nhealth:\n  path: /\n  timeout_seconds: 90\n",
                    ),
                    ("server.js", SERVER_JS),
                ],
            )
            .await;
        let p = w.preview(app, src, None).await;
        driver
            .stall
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let started = std::time::Instant::now();
        let err = w.publish(&w.m(), app, p.id).await.unwrap_err();
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(1) && took < Duration::from_secs(30),
            "{took:?}"
        );
        let Error::Api(e) = err else {
            panic!("{err:?}");
        };
        assert_eq!(e.code, ErrorCode::Conflict);
        assert_eq!(
            e.details.as_deref().and_then(|d| d.get("reason")),
            Some(&serde_json::json!("not_ready")),
            "{e:?}"
        );
        assert_eq!(w.live(app).await, None, "nothing went live");
        assert!(driver.left_running().is_empty());
    }

    /// Card SBX-3: an instance that the platform ended before its server was healthy (its network
    /// policies did not hold in time) fails the start as the platform's, not as a crash.
    #[tokio::test]
    async fn an_end_by_the_platform_is_no_crash_of_the_start() {
        let (w, driver, _) = node22_world_with(None, Node22Settings::default()).await;
        let app = w.app("Ended by the platform").await;
        let src = w
            .folder(
                "ended src",
                &[("app.yaml", SERVER), ("server.js", SERVER_JS)],
            )
            .await;
        let p = w.preview(app, src, None).await;
        driver
            .killed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let err = w.publish(&w.m(), app, p.id).await.unwrap_err();
        let Error::Api(e) = err else {
            panic!("{err:?}");
        };
        assert_eq!(
            e.details.as_deref().and_then(|d| d.get("reason")),
            Some(&serde_json::json!("not_running")),
            "{e:?}"
        );
        assert_eq!(w.live(app).await, None, "nothing went live");
    }

    /// The cap of the start before a publish bounds a slow start request too (Kimi re-check of
    /// the review of I6-13): the publish answers at the cap, and the instance that the late
    /// start makes is stopped once the start returns.
    #[tokio::test]
    async fn a_slow_start_request_ends_at_the_publish_cap_and_is_stopped() {
        let settings = Node22Settings {
            start_wait: Duration::from_secs(120),
            publish_start_wait: Duration::from_secs(1),
            ..Node22Settings::default()
        };
        let (w, driver, _) = node22_world_with(None, settings).await;
        let app = w.app("Slow runtime").await;
        let src = w
            .folder(
                "slow runtime src",
                &[("app.yaml", SERVER), ("server.js", SERVER_JS)],
            )
            .await;
        let p = w.preview(app, src, None).await;
        let before = driver.started.lock().unwrap().len();
        *driver.start_delay.lock().unwrap() = Duration::from_secs(3);
        let started = std::time::Instant::now();
        let err = w.publish(&w.m(), app, p.id).await.unwrap_err();
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(1) && took < Duration::from_secs(3),
            "the publish waited for the slow start: {took:?}"
        );
        let Error::Api(e) = err else {
            panic!("{err:?}");
        };
        assert_eq!(e.code, ErrorCode::Conflict);
        assert_eq!(
            e.details.as_deref().and_then(|d| d.get("reason")),
            Some(&serde_json::json!("not_ready")),
            "{e:?}"
        );
        assert_eq!(w.live(app).await, None, "nothing went live");
        // The late start ends and its instance is stopped.
        let mut stopped = false;
        for _ in 0..100 {
            if driver.started.lock().unwrap().len() > before && driver.left_running().is_empty() {
                stopped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(stopped, "the late start's instance was not stopped");
    }

    /// The cap bounds the status requests of the start check too (Kimi re-check 2 of the
    /// review of I6-13): a status request that hangs ends at the cap and the instance is
    /// stopped.
    #[tokio::test]
    async fn a_slow_status_request_ends_at_the_publish_cap() {
        let settings = Node22Settings {
            start_wait: Duration::from_secs(120),
            publish_start_wait: Duration::from_secs(1),
            ..Node22Settings::default()
        };
        let (w, driver, _) = node22_world_with(None, settings).await;
        let app = w.app("Slow status").await;
        let src = w
            .folder(
                "slow status src",
                &[("app.yaml", SERVER), ("server.js", SERVER_JS)],
            )
            .await;
        let p = w.preview(app, src, None).await;
        // The first answer (of the start) says starting; every status request hangs.
        driver
            .stall
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *driver.status_delay.lock().unwrap() = Duration::from_secs(30);
        let started = std::time::Instant::now();
        let err = w.publish(&w.m(), app, p.id).await.unwrap_err();
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(1) && took < Duration::from_secs(10),
            "the publish waited for the status request: {took:?}"
        );
        let Error::Api(e) = err else {
            panic!("{err:?}");
        };
        assert_eq!(
            e.details.as_deref().and_then(|d| d.get("reason")),
            Some(&serde_json::json!("not_ready")),
            "{e:?}"
        );
        assert_eq!(w.live(app).await, None, "nothing went live");
        assert!(driver.left_running().is_empty());
    }

    #[tokio::test]
    async fn unbuilt_parts_of_a_node22_manifest_refuse_before_the_answer() {
        let (w, _) = node22_world().await;
        let app = w.app("Refused node").await;
        for (manifest, pointer) in [
            (
                &b"runtime: node22\nstart: node s.js\nstatic:\n  root: public\n"[..],
                "/static",
            ),
            (
                b"runtime: node22\nstart: node s.js\njobs:\n  nightly:\n    schedule: \"0 3 * * *\"\n    path: /jobs/nightly\n",
                "/jobs",
            ),
            (
                b"runtime: node22\nstart: node s.js\negress:\n  allow: [api.example.com]\n",
                "/egress/allow",
            ),
            // App secrets are built (card W-4); a key pair generator is not.
            (
                b"runtime: node22\nstart: node s.js\nsecrets:\n  SIGNING_KEY:\n    generate: rsa-3072-keypair\n",
                "/secrets/SIGNING_KEY/generate",
            ),
            // An empty allow list asks for no egress at all (Kimi I6-13, 2).
            (
                b"runtime: node22\nstart: node s.js\negress:\n  allow: []\n",
                "/egress/allow",
            ),
        ] {
            let src = w
                .folder(
                    &format!("src {}", Uuid::now_v7().simple()),
                    &[("app.yaml", manifest), ("s.js", b"//\n")],
                )
                .await;
            let err = w.deploy(&w.m(), app, src, None).await.unwrap_err();
            let Error::Api(a) = err else {
                panic!("{err:?}");
            };
            let pointer_of = a
                .details
                .as_deref()
                .and_then(|d| d.get("pointer"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            assert!(
                a.code == ErrorCode::Conflict || a.code == ErrorCode::ValidationFailed,
                "{manifest:?}: {a:?}"
            );
            assert_eq!(pointer_of.as_deref(), Some(pointer), "{a:?}");
        }
        let page =
            w.s.apps
                .store()
                .list_deployments(w.team.id, app, None, PageRequest::default())
                .await
                .unwrap();
        assert!(page.items.is_empty());
    }

    /// Card PUBLISH-2 (Kimi, third review, 1): an agent's request names the internet addresses and the
    /// scheduled jobs that change, and is bound to them. The live version loses a job, or addresses,
    /// after the person approved a version that changed neither: the approval does not bring them back.
    #[tokio::test]
    async fn a_request_names_the_addresses_and_jobs_and_binds_them() {
        const BOTH: &str = "runtime: node22\nstart: node s.js\negress:\n  allow: [api.example.com]\njobs:\n  nightly:\n    schedule: \"0 3 * * *\"\n    path: /tasks/clean\n";
        let no_job = BOTH.split("jobs:").next().unwrap().to_owned();
        let no_host = BOTH.replace("[api.example.com]", "[]");
        let host = json!({ "any": false, "hosts": ["api.example.com"] });
        let nightly =
            json!({ "schedule": "0 3 * * *", "path": "/tasks/clean", "timeout_seconds": 60 });
        for (less, egress, jobs) in [
            (
                no_job,
                Value::Null,
                json!([{ "job": "nightly", "from": null, "to": nightly }]),
            ),
            (
                no_host,
                json!({ "from": { "any": false, "hosts": [] }, "to": host }),
                json!([]),
            ),
        ] {
            let (w, driver) = node22_world().await;
            driver
                .narrows
                .store(true, std::sync::atomic::Ordering::SeqCst);
            w.s.apps.enable_jobs();
            let app = w.app("Ties").await;
            let src = w.folder("bound", &[("s.js", b"//\n")]).await;
            let yaml = w.file(src, "app.yaml", BOTH.as_bytes()).await;
            let first = w.preview(app, src, None).await;
            assert_eq!(first.state, DeploymentState::Ready, "{:?}", first.stages);
            w.publish_live(&w.o(), app, first.id).await;
            let agent = w.owners_agent().await;
            let asked = w.deploy(&agent, app, src, None).await.unwrap();
            let asked = w.settled(app, asked.id).await.id;
            let ask = async || {
                let Published::ApprovalRequired(v) = w.publish(&agent, app, asked).await.unwrap()
                else {
                    panic!("an agent's publish waits for a person");
                };
                v["approval"].clone()
            };
            let a = ask().await;
            assert_eq!(a["changes"]["egress"], Value::Null);
            assert_eq!(a["changes"]["jobs_changed"], json!([]));
            let id: Uuid = a["id"].as_str().unwrap().parse().unwrap();
            let yes = serde_json::from_value(json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES })).unwrap();
            w.s.apps
                .decide_approval(&w.s, &w.o(), app, id, yes, "https://ruum.test")
                .await
                .unwrap();
            // The same folder, so nothing but the key of this case differs from what was approved.
            w.s.transfers
                .put_content(
                    &w.m(),
                    yaml,
                    bytes::Bytes::from(less.into_bytes()),
                    None,
                    None,
                )
                .await
                .unwrap();
            let other = w.preview(app, src, None).await;
            assert_eq!(other.state, DeploymentState::Ready, "{:?}", other.stages);
            w.publish_live(&w.o(), app, other.id).await;
            let live = w.live(app).await;
            let e =
                w.s.apps
                    .publish_deployment(
                        &agent,
                        app,
                        asked,
                        PublishDeployment {
                            approval_id: Some(id),
                            ..Default::default()
                        },
                        "https://ruum.test",
                    )
                    .await
                    .unwrap_err();
            let Error::Api(e) = e else { panic!("{e:?}") };
            assert_eq!(e.hint.as_deref(), Some("approval_stale"), "{e:?}");
            assert_eq!(w.live(app).await, live);
            // Asked again, the request names what comes back.
            let changes = ask().await["changes"].clone();
            assert_eq!(changes["egress"], egress);
            assert_eq!(changes["jobs_changed"], jobs);
        }
    }

    /// Card EGRESS-1: an app with an `egress.allow` list deploys only on a driver that keeps it
    /// to the list, and the list reaches the driver as it is, also an empty one.
    #[tokio::test]
    async fn an_allow_list_reaches_a_driver_that_narrows_the_proxy() {
        let (w, driver) = node22_world().await;
        let app = w.app("Narrow node").await;
        let manifest = b"runtime: node22\nstart: node s.js\negress:\n  allow: [api.example.com]\n";
        let src = w
            .folder("narrow", &[("app.yaml", &manifest[..]), ("s.js", b"//\n")])
            .await;
        let refused = w.deploy(&w.m(), app, src, None).await;
        assert!(refused.is_err(), "the driver does not narrow the proxy");
        driver
            .narrows
            .store(true, std::sync::atomic::Ordering::SeqCst);
        w.deploy(&w.m(), app, src, None).await.unwrap();

        let m = |egress: Value| serde_json::json!({"runtime": "node22", "start": "x", "egress": egress});
        let allow = |m: &Value| {
            n22::workload_spec(
                crate::runtime::WorkloadIdentity {
                    tenant: TenantId::new(),
                    app,
                    deployment: Uuid::now_v7(),
                    environment: crate::runtime::Environment::Live,
                },
                m,
                Some(&format!("sha256:{}", "a".repeat(64))),
                &AppPlanLimits::of(crate::tenants::Plan::Free),
                &Node22Settings::default(),
                crate::runtime::SecretValue::new("t"),
                Vec::new(),
            )
            .map(|s| s.egress_allow)
        };
        let hosts = |h: &[&str]| Some(h.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>());
        let listed = m(serde_json::json!({"allow": ["api.example.com", "*.example.org"]}));
        assert_eq!(
            allow(&listed),
            Ok(hosts(&["api.example.com", "*.example.org"]))
        );
        assert_eq!(allow(&m(serde_json::json!({"allow": []}))), Ok(hosts(&[])));
        assert_eq!(allow(&m(serde_json::json!({}))), Ok(None));
        // Never "every host" for a list that does not read.
        assert!(allow(&m(serde_json::json!({"allow": "api.example.com"}))).is_err());
    }

    #[test]
    fn always_on_and_any_allow_list_are_refused_for_node22() {
        for (m, pointer) in [
            (
                serde_json::json!({"runtime": "node22", "start": "x", "resources": {"min_instances": 1}}),
                "/resources/min_instances",
            ),
            (
                serde_json::json!({"runtime": "node22", "start": "x", "resources": {"min_instances": 1.0}}),
                "/resources/min_instances",
            ),
            (
                serde_json::json!({"runtime": "node22", "start": "x", "egress": {"allow": []}}),
                "/egress/allow",
            ),
        ] {
            let Err(Error::Api(a)) = n22::refuse_unbuilt(&m, DeployFeatures::default()) else {
                panic!("{m} is not refused");
            };
            assert_eq!(
                a.details
                    .as_deref()
                    .and_then(|d| d.get("pointer"))
                    .and_then(Value::as_str),
                Some(pointer)
            );
        }
        assert!(
            n22::refuse_unbuilt(
                &serde_json::json!({"runtime": "node22", "start": "x", "resources": {"min_instances": 0}}),
                DeployFeatures::default(),
            )
            .is_ok()
        );
        // Card LR-5b: where a keeper runs, one instance is kept, and never more.
        for (min, ok) in [
            (serde_json::json!(0), true),
            (serde_json::json!(1), true),
            (serde_json::json!(1.0), true),
            (serde_json::json!(2), false),
            (serde_json::json!(2.0), false),
        ] {
            let m = serde_json::json!({"runtime": "node22", "start": "x",
                "resources": {"min_instances": min, "max_instances": 3}});
            let keeps = DeployFeatures {
                always_on: true,
                ..DeployFeatures::default()
            };
            let got = n22::refuse_unbuilt(&m, keeps);
            assert_eq!(got.is_ok(), ok, "{m}");
            if let Err(e) = got {
                let e = e.to_api();
                assert_eq!(e.hint.as_deref(), Some("runtime_not_ready"));
                assert_eq!(e.details.unwrap()["pointer"], "/resources/min_instances");
            }
        }
        // Cards B-3a and B-3b: external and internal http APIs pass on node22; events stay refused.
        for vis in ["external", "internal"] {
            assert!(
                n22::refuse_unbuilt(
                    &serde_json::json!({
                        "runtime": "node22",
                        "start": "x",
                        "apis": {
                            "orders": {
                                "visibility": vis,
                                "protocol": "http",
                                "spec": "openapi/orders.yaml",
                                "scopes": ["orders.read"]
                            }
                        }
                    }),
                    DeployFeatures::default(),
                )
                .is_ok(),
                "{vis} http API should pass on node22"
            );
        }
        let m = serde_json::json!({
            "runtime": "node22",
            "start": "x",
            "apis": {
                "orders": {
                    "visibility": "external",
                    "protocol": "events",
                    "spec": "asyncapi/orders.yaml",
                    "scopes": ["orders.read"]
                }
            }
        });
        let Err(Error::Api(a)) = n22::refuse_unbuilt(&m, DeployFeatures::default()) else {
            panic!("{m} is not refused");
        };
        assert_eq!(a.hint.as_deref(), Some("runtime_not_ready"));
        // With the switch of events (card R-6b2).
        let events = DeployFeatures {
            events: true,
            ..DeployFeatures::default()
        };
        assert!(n22::refuse_unbuilt(&m, events).is_ok());
        // The switch of always-on apps does not open events.
        let keeps = DeployFeatures {
            always_on: true,
            ..DeployFeatures::default()
        };
        assert!(n22::refuse_unbuilt(&m, keeps).is_err());
        assert_eq!(
            a.details
                .as_deref()
                .and_then(|d| d.get("pointer"))
                .and_then(Value::as_str),
            Some("/apis/orders/protocol")
        );
    }

    /// Card EVT-A: `transports` is in the contract before card G-3f builds streams.
    #[test]
    fn streams_between_apps_are_refused_until_they_are_built() {
        for runtime in ["static", "node22"] {
            let refused = |transports: Value| {
                let m = serde_json::json!({ "runtime": runtime, "start": "x", "apis": { "orders": {
                    "visibility": "internal", "protocol": "http", "spec": "o.yaml",
                    "scopes": ["orders.read"], "transports": transports } } });
                match crate::apps::deployments::fail_closed(
                    &m,
                    crate::apps::deployments::DeployFeatures {
                        node22: true,
                        secrets: true,
                        jobs: true,
                        events: true,
                        narrows_egress: true,
                        always_on: true,
                    },
                ) {
                    Ok(()) => None,
                    Err(Error::Api(a)) => {
                        assert_eq!(a.hint.as_deref(), Some("runtime_not_ready"));
                        Some(a.details.unwrap()["pointer"].as_str().unwrap().to_owned())
                    }
                    Err(e) => panic!("{e:?}"),
                }
            };
            assert_eq!(refused(serde_json::json!(["http"])), None);
            for more in ["stream", "websocket"] {
                assert_eq!(
                    refused(serde_json::json!(["http", more])).as_deref(),
                    Some("/apis/orders/transports")
                );
            }
        }
    }

    /// Card EVT-A: no preview has `topics` before the switch, and none is released: a server of the
    /// release before would publish it without showing them. A version from before has no list.
    #[test]
    fn topics_are_refused_until_the_switch() {
        let m = |topics: Option<Value>| {
            let mut api = serde_json::json!({ "visibility": "internal", "protocol": "events",
                "spec": "o.yaml", "scopes": ["orders.read"] });
            if let Some(t) = topics {
                api["topics"] = t;
            }
            serde_json::json!({ "runtime": "static", "apis": { "orders": api } })
        };
        let check = |m: &Value, events_on| {
            crate::apps::deployments::fail_closed(
                m,
                crate::apps::deployments::DeployFeatures {
                    node22: true,
                    secrets: true,
                    jobs: true,
                    events: events_on,
                    narrows_egress: true,
                    always_on: true,
                },
            )
        };
        let with = m(Some(
            serde_json::json!({ "orders.created": { "scope": "orders.read" } }),
        ));
        let Err(Error::Api(a)) = check(&with, false) else {
            panic!("topics must wait for the switch");
        };
        assert_eq!(a.hint.as_deref(), Some("runtime_not_ready"));
        assert_eq!(a.details.unwrap()["pointer"], "/apis/orders/topics");
        assert!(check(&with, true).is_ok());
        assert!(check(&m(None), false).is_ok());
    }

    #[test]
    fn the_spec_follows_the_manifest_and_the_plan() {
        let plan = AppPlanLimits::of(crate::tenants::Plan::Free);
        let settings = Node22Settings::default();
        let identity = crate::runtime::WorkloadIdentity {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: Uuid::now_v7(),
            environment: crate::runtime::Environment::Preview,
        };
        let m: Value = serde_json::json!({
            "runtime": "node22", "start": "node s.js",
            "health": { "path": "/healthz", "timeout_seconds": 12 },
            "resources": { "memory_mb": 128, "min_instances": 1 },
        });
        let digest = format!("sha256:{}", "a".repeat(64));
        let token = crate::runtime::SecretValue::new("t");
        let db = crate::runtime::EnvVar::secret(
            "RUUM_BINDING_DB",
            crate::runtime::SecretValue::new("postgres://x"),
        );
        let s = n22::workload_spec(
            identity,
            &m,
            Some(&digest),
            &plan,
            &settings,
            token.clone(),
            vec![db],
        )
        .unwrap();
        assert_eq!(s.limits.memory_bytes, 128 * 1024 * 1024);
        assert_eq!(s.limits.cpu_millis, 125);
        assert_eq!(s.routes, vec![Route::EgressProxy, Route::Pooler]);
        // A caller (an API binding's internal gateway address) and a called app (a declared
        // HTTP API) both get the internal gateway route (Kimi review of B-3b, finding 3).
        let address = crate::runtime::EnvVar::plain(
            "ORDERS_ADDRESS",
            crate::apps::bindings::api_binding_address("orders", "api"),
        );
        let caller = n22::workload_spec(
            identity,
            &m,
            Some(&digest),
            &plan,
            &settings,
            token.clone(),
            vec![address],
        )
        .unwrap();
        assert_eq!(
            caller.routes,
            vec![Route::EgressProxy, Route::InternalGateway]
        );
        let mut called_manifest = m.clone();
        called_manifest["apis"] = serde_json::json!({
            "orders": { "visibility": "internal", "protocol": "http", "spec": "o.yaml",
                        "scopes": ["orders.read"] }
        });
        let called = n22::workload_spec(
            identity,
            &called_manifest,
            Some(&digest),
            &plan,
            &settings,
            token.clone(),
            vec![],
        )
        .unwrap();
        assert_eq!(
            called.routes,
            vec![Route::EgressProxy, Route::InternalGateway]
        );
        let WorkloadKind::Service(svc) = &s.kind else {
            panic!()
        };
        let h = svc.health.as_ref().unwrap();
        assert_eq!(h.path, "/healthz");
        assert_eq!(h.failure_threshold, 3);
        assert_eq!(
            svc.idle_timeout,
            Some(settings.idle_timeout),
            "a node22 instance always scales to zero"
        );
        s.validate().unwrap();
        // No image, a bad digest, or a static manifest: no spec.
        assert!(
            n22::workload_spec(identity, &m, None, &plan, &settings, token.clone(), vec![])
                .is_err()
        );
        assert!(
            n22::workload_spec(
                identity,
                &m,
                Some("sha256:zz"),
                &plan,
                &settings,
                token.clone(),
                vec![]
            )
            .is_err()
        );
        assert!(
            n22::workload_spec(
                identity,
                &serde_json::json!({"runtime": "static"}),
                Some(&digest),
                &plan,
                &settings,
                token,
                vec![]
            )
            .is_err()
        );
        // A manifest above the plan never gets more than the plan's memory.
        let big = serde_json::json!({"runtime": "node22", "resources": {"memory_mb": 2048}});
        assert_eq!(n22::memory_mb(&big, &plan), plan.memory_mb);
    }
}

const PUBLIC_MANIFEST: &[u8] = b"runtime: static\naccess: public\n";

impl World {
    async fn access(&self, app: NodeId) -> crate::apps::settings::AppSettings {
        self.s
            .apps
            .store()
            .get_app(self.team.id, app)
            .await
            .unwrap()
            .unwrap()
            .settings
    }

    async fn approve_public_apps(&self, on: bool) {
        self.s
            .apps
            .set_tenant_approval(
                self.team.id,
                crate::apps::store::ApprovalChange {
                    public_apps: Some(on),
                    custom_domains: None,
                    by: "platform-admin-test".into(),
                },
            )
            .await
            .unwrap();
    }

    /// An agent of the owner (the agents of [`World::agent`] belong to the member).
    async fn owners_agent(&self) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &self.o(),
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
                on_behalf_of: Some(self.owner),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    async fn publish_live(&self, c: &Context, app: NodeId, id: Uuid) {
        let Published::Live(_) = self.publish(c, app, id).await.unwrap() else {
            panic!("a person's publish goes live at once");
        };
    }
}

/// Card APP-1: the first publish takes `access: public` of app.yaml only when the person who
/// publishes could make the app public through `updateAppSettings` (the platform admin's
/// approval for the tenant, an owner or admin, never an agent) of a deployment a person made
/// from an app.yaml a person wrote (never an agent's preview or text); later publishes never
/// change
/// `access`.
#[tokio::test]
async fn the_first_publish_takes_public_access_from_app_yaml_only_when_allowed() {
    use crate::apps::settings::Access;
    let w = world().await;
    let site = w
        .folder(
            "public-site",
            &[("app.yaml", PUBLIC_MANIFEST), ("index.html", INDEX)],
        )
        .await;

    // Without the approval: the owner's first publish leaves the app `platform`.
    let app = w.app("Not approved").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.o(), app, p.id).await;
    assert_eq!(w.access(app).await.access, Access::Platform);

    w.approve_public_apps(true).await;

    // A member of a team tenant (not an owner or admin): `platform`.
    let app = w.app("By a member").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.m(), app, p.id).await;
    assert_eq!(w.access(app).await.access, Access::Platform);

    // The owner's agent, with an approval the owner gave: `platform` (an agent never takes
    // part in `access`).
    let app = w.app("By an agent").await;
    let agent = w.owners_agent().await;
    let d = w.deploy(&agent, app, site, None).await.unwrap();
    let p = w.settled(app, d.id).await;
    assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
    let Published::ApprovalRequired(v) = w.publish(&agent, app, p.id).await.unwrap() else {
        panic!("an agent's publish waits for a person");
    };
    let approval: Uuid = v["approval"]["id"].as_str().unwrap().parse().unwrap();
    w.s.apps
        .decide_approval(
            &w.s,
            &w.o(),
            app,
            approval,
            serde_json::from_value(json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES })).unwrap(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    let Published::Live(_) =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                p.id,
                PublishDeployment {
                    approval_id: Some(approval),
                    ..Default::default()
                },
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("the approved publish goes live");
    };
    assert_eq!(w.access(app).await.access, Access::Platform);

    // The owner's agent deploys the preview and the owner publishes it: `platform` (the
    // archive of an agent never decides `access`; the CLI, the API and MCP give no warning).
    let app = w.app("Agent's preview").await;
    let d = w.deploy(&agent, app, site, None).await.unwrap();
    let p = w.settled(app, d.id).await;
    assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
    w.publish_live(&w.o(), app, p.id).await;
    assert_eq!(w.access(app).await.access, Access::Platform);

    // The owner deploys and publishes a person's folder whose app.yaml an agent wrote:
    // `platform` (the version that supplied app.yaml decides, not only who deployed it; Kimi
    // re-check of the review fix).
    let folder = w.folder("agent-yaml", &[("index.html", INDEX)]).await;
    let yaml = w.file(folder, "app.yaml", MANIFEST).await;
    w.s.transfers
        .put_content(
            &agent,
            yaml,
            bytes::Bytes::from_static(PUBLIC_MANIFEST),
            None,
            None,
        )
        .await
        .unwrap();
    let owner_publishes = |name: &'static str, source: SourceRequest| {
        let w = &w;
        async move {
            let app = w.app(name).await;
            let d =
                w.s.apps
                    .create_deployment(
                        &w.o(),
                        app,
                        CreateDeployment {
                            source,
                            label: None,
                            draft: None,
                        },
                    )
                    .await
                    .unwrap();
            let p = w.settled(app, d.id).await;
            assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
            w.publish_live(&w.o(), app, p.id).await;
            w.access(app).await.access
        }
    };
    let folder_source = || SourceRequest {
        kind: "folder".into(),
        node_id: folder,
        version_id: None,
    };
    assert_eq!(
        owner_publishes("Agent's app.yaml", folder_source()).await,
        Access::Platform
    );
    // A person writes app.yaml again and then restores the agent's version: still the agent's
    // text, `platform`.
    let agents_version =
        w.s.versions
            .list(&w.o(), yaml, PageRequest::default())
            .await
            .unwrap()
            .items[0]
            .id;
    w.s.transfers
        .put_content(
            &w.m(),
            yaml,
            bytes::Bytes::from_static(MANIFEST),
            None,
            None,
        )
        .await
        .unwrap();
    w.s.versions
        .restore(&w.m(), yaml, agents_version)
        .await
        .unwrap();
    assert_eq!(
        owner_publishes("Restored agent's app.yaml", folder_source()).await,
        Access::Platform
    );
    // An archive an agent uploaded, deployed and published by the owner: `platform`.
    let tar = archive::pack_tar(&[
        ("app.yaml".into(), PUBLIC_MANIFEST),
        ("index.html".into(), INDEX),
    ])
    .unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &tar).unwrap();
    let archive_file = w.file(w.folder, "agent-site.tar.gz", INDEX).await;
    w.s.transfers
        .put_content(
            &agent,
            archive_file,
            bytes::Bytes::from(gz.finish().unwrap()),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        owner_publishes(
            "Agent's archive",
            SourceRequest {
                kind: "file".into(),
                node_id: archive_file,
                version_id: None,
            },
        )
        .await,
        Access::Platform
    );
    // The member writes app.yaml themselves: the owner's deploy and publish make it public.
    w.s.transfers
        .put_content(
            &w.m(),
            yaml,
            bytes::Bytes::from_static(PUBLIC_MANIFEST),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        owner_publishes("Person's app.yaml", folder_source()).await,
        Access::Public
    );

    // The owner with the approval: public, the report widget off (decision 0006-19), and a
    // settings change of the owner in the journal.
    let app = w.app("By the owner").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.o(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Public);
    assert!(!s.report_widget.enabled);
    let entries =
        w.s.journal
            .node_entries(
                &w.o(),
                app,
                i64::MAX,
                &[crate::journal::EventType::AppSettingsChanged],
                10,
            )
            .await
            .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor, Actor::user(w.owner));
    assert_eq!(entries[0].data["changed"], json!(["access"]));
    assert_eq!(entries[0].data["access"], json!("public"));

    // Only the first publish: after the owner makes it `platform` again, a new publish of the
    // same app.yaml and a rollback keep `platform`.
    w.s.apps
        .update_settings(
            &w.o(),
            app,
            serde_json::from_value(json!({ "access": "platform" })).unwrap(),
            None,
        )
        .await
        .unwrap();
    let first_live = w.live(app).await.unwrap();
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.o(), app, p.id).await;
    assert_eq!(w.access(app).await.access, Access::Platform);
    w.publish_live(&w.o(), app, first_live).await;
    assert_eq!(w.access(app).await.access, Access::Platform);

    // A manifest without `access` (or `platform`) never changes it.
    let plain = w
        .folder(
            "plain-site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let app = w.app("Plain").await;
    let p = w.preview(app, plain, None).await;
    w.publish_live(&w.o(), app, p.id).await;
    assert_eq!(w.access(app).await.access, Access::Platform);
}

#[tokio::test]
async fn monitoring_uses_the_published_private_map_before_hashing_and_storage() {
    use crate::issues::{IssueFilter, IssueSource, ListIssues};
    use crate::telemetry::{self as t, Attribute, Batch, LogBody, LogRecord, Severity};

    let mut w = world().await;
    let gallery = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../gallery");
    let templates =
        crate::templates::DirTemplateSource::load(&gallery, &Default::default()).unwrap();
    w.s.templates = Arc::new(crate::templates::TemplateService::new(Arc::new(templates)));
    let app = w.app("Mapped").await;
    let site = w.folder("bundle", &[
        ("app.yaml", b"runtime: static\nstatic:\n  root: dist\ntelemetry:\n  source_maps: '**/*.map'\n"),
        ("dist/index.html", INDEX), ("dist/bundle.js", b"save()"),
        ("dist/bundle.js.map", include_bytes!("../../telemetry/errors/fixture.map")),
    ]).await;
    let preview = w.preview(app, site, None).await;
    let Published::Live(live) = w.publish(&w.m(), app, preview.id).await.unwrap() else {
        panic!("expected publish");
    };
    let id = t::SourceIdentity {
        tenant: w.team.id,
        app,
        deployment: live.id,
        environment: crate::runtime::Environment::Live,
    };
    let logs = [
        "at a (https://example.test/bundle.js:1:7)",
        "at save (src/orders.ts:42:3)",
    ]
    .into_iter()
    .map(|stack| LogRecord {
        time: crate::now(),
        severity: Severity::Error,
        body: LogBody::Text("Cannot save order".into()),
        attributes: vec![Attribute::new("exception.stacktrace", stack)],
    })
    .collect();
    w.s.telemetry
        .ingest(
            &w.s,
            &id,
            Batch {
                logs,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let groups =
        w.s.issues
            .list(
                &w.s,
                &w.o(),
                ListIssues {
                    filter: IssueFilter {
                        app: Some(app),
                        source: Some(IssueSource::Monitoring),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    assert_eq!(groups.items.len(), 1);
    let issue = &groups.items[0];
    let counts = issue.counts.as_ref().unwrap();
    assert_eq!(counts.occurrences, 2);
    assert_eq!(counts.first_version_id, live.version_id.map(|v| v.0));
    let events =
        w.s.issues
            .events_of(&w.s, &w.o(), issue.node.id, Default::default())
            .await
            .unwrap();
    assert_eq!(events.items.len(), 2);
    for e in events.items {
        assert_eq!(e["error"]["frames"][0]["file"], "src/orders.ts");
        assert_eq!(e["error"]["frames"][0]["line"], 42);
        assert_eq!(e["app_version"], serde_json::json!(live.version_id));
        assert!(!e.to_string().contains("private fixture source"));
    }
    let stored =
        w.s.telemetry
            .store()
            .read(w.team.id, &t::TelemetryFilter::app(app))
            .await
            .unwrap();
    assert!(stored.logs.iter().all(|l| {
        t::attr(&l.attributes, "exception.stacktrace")
            .and_then(t::StoredValue::as_text)
            .is_some_and(|s| s.contains("src/orders.ts:42:3"))
    }));
    let index =
        w.s.apps
            .sites()
            .read_index(w.team.id, live.id)
            .await
            .unwrap()
            .unwrap();
    assert!(!index.files.contains_key("bundle.js.map"));
}

/// Review of O-3a, finding 4: when a deployment declares source maps that were not read for a
/// batch (here: the tenant's archive read of this interval went to another app), its errors
/// with frames are stored with `ruum.issue.unmapped` and open no issue; an error without frames
/// still opens one.
#[tokio::test]
async fn unread_source_maps_open_no_second_issue() {
    use crate::issues::{IssueFilter, IssueSource, ListIssues};
    use crate::telemetry::{self as t, Attribute, Batch, LogBody, LogRecord, Severity};

    let mut w = world().await;
    let gallery = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../gallery");
    let templates =
        crate::templates::DirTemplateSource::load(&gallery, &Default::default()).unwrap();
    w.s.templates = Arc::new(crate::templates::TemplateService::new(Arc::new(templates)));
    let mut ids = Vec::new();
    for name in ["Mapped", "Second"] {
        let app = w.app(name).await;
        let site = w.folder(&format!("bundle-{name}"), &[
            ("app.yaml", b"runtime: static\nstatic:\n  root: dist\ntelemetry:\n  source_maps: '**/*.map'\n"),
            ("dist/index.html", INDEX), ("dist/bundle.js", b"save()"),
            ("dist/bundle.js.map", include_bytes!("../../telemetry/errors/fixture.map")),
        ]).await;
        let preview = w.preview(app, site, None).await;
        let Published::Live(live) = w.publish(&w.m(), app, preview.id).await.unwrap() else {
            panic!("expected publish");
        };
        ids.push(t::SourceIdentity {
            tenant: w.team.id,
            app,
            deployment: live.id,
            environment: crate::runtime::Environment::Live,
        });
    }
    let error = |stack: Option<&str>| LogRecord {
        time: crate::now(),
        severity: Severity::Error,
        body: LogBody::Text("Cannot save order".into()),
        attributes: match stack {
            Some(s) => vec![Attribute::new("exception.stacktrace", s)],
            None => vec![Attribute::new("exception.type", "SaveError")],
        },
    };
    let minified = "at a (https://example.test/bundle.js:1:7)";
    for id in &ids {
        w.s.telemetry
            .ingest(
                &w.s,
                id,
                Batch {
                    logs: vec![error(Some(minified)), error(None)],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let groups = |app| {
        let s = &w.s;
        let o = w.o();
        async move {
            s.issues
                .list(
                    s,
                    &o,
                    ListIssues {
                        filter: IssueFilter {
                            app: Some(app),
                            source: Some(IssueSource::Monitoring),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .items
        }
    };
    // The first app read its maps: the mapped error and the frameless one.
    let first = groups(ids[0].app).await;
    assert_eq!(first.len(), 2);
    assert!(
        first
            .iter()
            .any(|i| i.content.fields.get("where") == Some(&serde_json::json!("src/orders.ts:42")))
    );
    // The second app's maps were not read: only the frameless error has an issue.
    let second = groups(ids[1].app).await;
    assert_eq!(second.len(), 1);
    assert!(second[0].content.fields.get("where").is_none());
    let stored =
        w.s.telemetry
            .store()
            .read(w.team.id, &t::TelemetryFilter::app(ids[1].app))
            .await
            .unwrap();
    let unmapped: Vec<_> = stored
        .logs
        .iter()
        .filter(|l| t::attr(&l.attributes, "ruum.issue.unmapped").is_some())
        .collect();
    assert_eq!(unmapped.len(), 1);
    assert!(t::attr(&unmapped[0].attributes, "ruum.issue.fingerprint").is_none());
}

/// Card PUBROLE-1 (decision 0010): `public_role` in `app.yaml` follows APP-1's person-approved
/// path. An agent's `app.yaml` (or an agent's preview or approved agent publish) never opens an
/// app and never sets or widens `public_role`, even when the app is already `access: public`.
/// Later publishes never overwrite `public_role`.
#[tokio::test]
async fn public_role_from_app_yaml_follows_app1_and_agent_yaml_never_widens_it() {
    use crate::apps::settings::{Access, SettingsInput};
    const PUB_ROLE_MANIFEST: &[u8] = br#"runtime: static
access: public
public_role: visitor
roles:
  member:
    description: Regular member
    default: true
  visitor:
    description: Public visitor
  admin:
    description: App admin
"#;
    const ROLE_ONLY_MANIFEST: &[u8] = br#"runtime: static
public_role: visitor
roles:
  member:
    description: Regular member
    default: true
  visitor:
    description: Public visitor
"#;
    const V2_ADMIN_MANIFEST: &[u8] = br#"runtime: static
access: public
public_role: admin
roles:
  member:
    description: Regular member
    default: true
  visitor:
    description: Public visitor
  admin:
    description: App admin
"#;

    let w = world().await;
    let site = w
        .folder(
            "pubrole-site",
            &[("app.yaml", PUB_ROLE_MANIFEST), ("index.html", INDEX)],
        )
        .await;

    // Without approval: neither `access` nor `public_role` applies.
    let app = w.app("PubRole Not Approved").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.o(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Platform);
    assert_eq!(s.public_role, None);

    w.approve_public_apps(true).await;

    // A team member (not owner/admin): neither `access` nor `public_role` applies when `access: public` is refused.
    let app = w.app("PubRole Member").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.m(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Platform);
    assert_eq!(s.public_role, None);

    // An agent's publish (even with the owner's approval): neither `access` nor `public_role` applies.
    let agent = w.owners_agent().await;
    let app = w.app("PubRole Agent Publish").await;
    let d = w.deploy(&agent, app, site, None).await.unwrap();
    let p = w.settled(app, d.id).await;
    assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
    let Published::ApprovalRequired(v) = w.publish(&agent, app, p.id).await.unwrap() else {
        panic!("agent publish waits for approval");
    };
    let approval: Uuid = v["approval"]["id"].as_str().unwrap().parse().unwrap();
    w.s.apps
        .decide_approval(
            &w.s,
            &w.o(),
            app,
            approval,
            serde_json::from_value(json!({ "decision": "approve", "review_rules": crate::apps::approvals::REVIEW_RULES })).unwrap(),
            "https://ruum.test",
        )
        .await
        .unwrap();
    let Published::Live(_) =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                p.id,
                PublishDeployment {
                    approval_id: Some(approval),
                    ..Default::default()
                },
                "https://ruum.test",
            )
            .await
            .unwrap()
    else {
        panic!("approved agent publish goes live");
    };
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Platform);
    assert_eq!(s.public_role, None);

    // Agent-written `app.yaml` on an app ALREADY `access: public`, deployed and published by the
    // owner: `public_role` MUST stay `None` (agent `app.yaml` never widens what visitors get).
    let agent_folder = w.folder("agent-pubrole", &[("index.html", INDEX)]).await;
    let yaml = w.file(agent_folder, "app.yaml", MANIFEST).await;
    w.s.transfers
        .put_content(
            &agent,
            yaml,
            bytes::Bytes::from_static(ROLE_ONLY_MANIFEST),
            None,
            None,
        )
        .await
        .unwrap();
    let already_public = w.app("Already Public Agent Yaml").await;
    w.s.apps
        .update_settings(
            &w.o(),
            already_public,
            SettingsInput {
                access: Some(Access::Public),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let d = w
        .deploy(&w.o(), already_public, agent_folder, None)
        .await
        .unwrap();
    let p = w.settled(already_public, d.id).await;
    assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
    w.publish_live(&w.o(), already_public, p.id).await;
    let s = w.access(already_public).await;
    assert_eq!(s.access, Access::Public);
    assert_eq!(
        s.public_role, None,
        "agent-written app.yaml must never set public_role"
    );

    // Owner with approval, person preview, person app.yaml: first publish sets BOTH `access` and
    // `public_role` atomically; a second publish with `public_role: admin` does NOT change it.
    let app = w.app("PubRole Owner").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.o(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Public);
    assert_eq!(s.public_role.as_deref(), Some("visitor"));
    assert!(!s.report_widget.enabled);

    let v2_site = w
        .folder(
            "pubrole-v2",
            &[("app.yaml", V2_ADMIN_MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let p2 = w.preview(app, v2_site, None).await;
    w.publish_live(&w.o(), app, p2.id).await;
    assert_eq!(
        w.access(app).await.public_role.as_deref(),
        Some("visitor"),
        "later publishes must not overwrite settings.public_role"
    );

    // Owner changes `public_role` via `update_settings` to another declared role, refuses an
    // unknown role, and clears it back to `None`.
    let bad =
        w.s.apps
            .update_settings(
                &w.o(),
                app,
                SettingsInput {
                    public_role: Some(Some("ghost".into())),
                    ..Default::default()
                },
                None,
            )
            .await;
    assert_eq!(bad.unwrap_err().http_status(), 422);

    w.s.apps
        .update_settings(
            &w.o(),
            app,
            SettingsInput {
                public_role: Some(Some("admin".into())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(w.access(app).await.public_role.as_deref(), Some("admin"));

    w.s.apps
        .update_settings(
            &w.o(),
            app,
            SettingsInput {
                public_role: Some(None),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(w.access(app).await.public_role, None);
}

/// Card PUBROLE-1, review required change 1: an `app.yaml` with `public_role` and no
/// `access: public`. A person with `manage` (a team member, not an owner) publishes a person's
/// `app.yaml` first: `public_role` is stored, `access` stays `platform`, and nobody outside gets
/// the role until a person opens the app. The same file written by an agent stores nothing.
/// And an app that is already `access: public` takes the role of a person's `app.yaml` at the
/// first publish (the case the publish dialog names, Kimi's re-review finding 4).
#[tokio::test]
async fn public_role_alone_in_app_yaml_is_stored_but_opens_nothing() {
    use crate::apps::settings::{Access, SettingsInput};
    const ROLE_ONLY_MANIFEST: &[u8] = br#"runtime: static
public_role: visitor
roles:
  member:
    description: Regular member
    default: true
  visitor:
    description: Public visitor
"#;
    let w = world().await;
    w.approve_public_apps(true).await;
    let site = w
        .folder(
            "role-only-site",
            &[("app.yaml", ROLE_ONLY_MANIFEST), ("index.html", INDEX)],
        )
        .await;

    // A person's app.yaml, published first by a member with `manage`: the role is stored only.
    let app = w.app("Role Only Person").await;
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.m(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Platform);
    assert_eq!(s.public_role.as_deref(), Some("visitor"));
    assert!(
        w.s.apps
            .effective_roles(w.team.id, app, None)
            .await
            .unwrap()
            .is_empty(),
        "a stored public role gives nothing while the app is not open to everyone"
    );
    // An owner opens the app: now anonymous visitors get the stored role.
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
    assert_eq!(
        w.s.apps
            .effective_roles(w.team.id, app, None)
            .await
            .unwrap(),
        ["visitor"]
    );

    // The same app.yaml written by an agent, deployed and published by the owner: nothing.
    let agent = w.owners_agent().await;
    let agent_folder = w.folder("agent-role-only", &[("index.html", INDEX)]).await;
    let yaml = w.file(agent_folder, "app.yaml", MANIFEST).await;
    w.s.transfers
        .put_content(
            &agent,
            yaml,
            bytes::Bytes::from_static(ROLE_ONLY_MANIFEST),
            None,
            None,
        )
        .await
        .unwrap();
    let app = w.app("Role Only Agent Yaml").await;
    let d = w.deploy(&w.o(), app, agent_folder, None).await.unwrap();
    let p = w.settled(app, d.id).await;
    assert_eq!(p.state, DeploymentState::Ready, "{:?}", p.stages);
    w.publish_live(&w.o(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Platform);
    assert_eq!(
        s.public_role, None,
        "an agent's app.yaml never sets public_role"
    );

    // An app already open to everyone before its first publish takes a person's role.
    let app = w.app("Role Only Already Public").await;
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
    let p = w.preview(app, site, None).await;
    w.publish_live(&w.m(), app, p.id).await;
    let s = w.access(app).await;
    assert_eq!(s.access, Access::Public);
    assert_eq!(s.public_role.as_deref(), Some("visitor"));
    assert_eq!(
        w.s.apps
            .effective_roles(w.team.id, app, None)
            .await
            .unwrap(),
        ["visitor"]
    );
}

// ------------------------------------------------------------------ card PUBLISH-2

/// RELIABILITY-1: a caller that goes away (a closed tab, the request limit) after the publish
/// began to change the live side does not stop it: the release commits, nothing is left half
/// done, and a server that shuts down waits for it.
#[tokio::test]
async fn a_publish_goes_on_when_its_caller_is_gone() {
    let w = world().await;
    let gate = Arc::new(Gate::default());
    w.s.apps.add_live_hook(gate.clone());
    let app = w.app("Closed tab").await;
    let site = w
        .folder(
            "closed tab site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let p = w.preview(app, site, None).await;
    {
        let m = w.m();
        let mut publish = Box::pin(w.publish(&m, app, p.id));
        tokio::select! {
            r = &mut publish => panic!("the hook did not hold the publish: {r:?}"),
            () = gate.entered.notified() => {}
        }
        // The caller goes away here.
    }
    assert_eq!(w.live(app).await, None);
    let store = w.s.apps.store();
    assert_eq!(store.release_runs(10).await.unwrap().len(), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), w.s.apps.background_idle())
            .await
            .is_err(),
        "a server that stops would not wait for the publish"
    );
    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(20), w.s.apps.background_idle())
        .await
        .expect("the publish ends");
    assert!(w.live(app).await.is_some(), "the publish was cut off");
    assert!(store.release_runs(10).await.unwrap().is_empty());
}

/// RELIABILITY-3: a preview whose server stopped while its stages ran has no lease any more. The
/// sweeper fails it (hint `interrupted`), its files go, and a runner that comes back late changes
/// nothing. A preview with a lease stays.
#[tokio::test]
async fn a_preview_whose_server_stopped_ends_as_failed() {
    let w = world().await;
    let app = w.app("Restart").await;
    let site = w
        .folder(
            "restart site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let store = w.s.apps.store();
    let state = |id: Uuid| async move {
        store
            .get_deployment(w.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
            .state
    };
    let mut ids = Vec::new();
    for lease in [Duration::ZERO, Duration::from_secs(60)] {
        let p = w.preview(app, site, None).await;
        // As a restart leaves it: its stages do not run in any process.
        store
            .set_deployment_state(w.team.id, p.id, DeploymentState::Running)
            .await
            .unwrap();
        assert!(
            store
                .renew_preview_run(w.team.id, p.id, lease)
                .await
                .unwrap()
        );
        ids.push(p.id);
    }
    let (cut, runs) = (ids[0], ids[1]);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(w.s.apps.sweep_previews().await.unwrap(), 1);
    assert_eq!(state(cut).await, DeploymentState::Failed);
    assert_eq!(state(runs).await, DeploymentState::Running);
    let d =
        w.s.apps
            .get_deployment(&w.m(), app, cut, Duration::ZERO)
            .await
            .unwrap();
    let failed: Vec<&Value> = d.stages.iter().filter(|s| s["state"] == "failed").collect();
    assert_eq!(failed.len(), 1, "{:?}", d.stages);
    assert_eq!(failed[0]["error"]["hint"], "interrupted");
    let sites = w.s.apps.sites();
    assert!(sites.read_index(w.team.id, cut).await.unwrap().is_none());
    assert!(sites.read_index(w.team.id, runs).await.unwrap().is_some());
    assert!(
        store
            .static_deployments(w.team.id)
            .await
            .unwrap()
            .iter()
            .any(|x| x.id == cut && !x.reachable),
        "its files count against the quota for ever"
    );
    // The runner that comes back.
    assert!(
        !store
            .renew_preview_run(w.team.id, cut, Duration::from_secs(60))
            .await
            .unwrap()
    );
    assert!(
        store
            .finish_preview(&w.m(), cut, &json!([]), None)
            .await
            .is_err()
    );
    assert!(
        store
            .fail_deployment(&w.m(), cut, &json!([]), None, "check", "late")
            .await
            .is_err()
    );
    assert_eq!(state(cut).await, DeploymentState::Failed);
}

/// RELIABILITY-3: a preview that a server of the release before left in `running` has no lease. The
/// sweeper leaves it and its files alone unless the operator turned that on.
#[tokio::test]
async fn old_stuck_previews_end_only_when_the_operator_says_so() {
    for on in [false, true] {
        let mut w = world().await;
        let mem = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
        let mut parts = crate::apps::AppParts::memory(None);
        parts.store = mem.clone();
        parts.config.end_old_previews = on;
        crate::apps::install(&mut w.s, parts).unwrap();
        let app = w.app("Stuck").await;
        let site = w
            .folder(
                "stuck site",
                &[("app.yaml", MANIFEST), ("index.html", INDEX)],
            )
            .await;
        let p = w.preview(app, site, None).await;
        let store = w.s.apps.store();
        store
            .set_deployment_state(w.team.id, p.id, DeploymentState::Running)
            .await
            .unwrap();
        mem.drop_preview_lease(w.team.id, p.id);
        mem.age_deployment(w.team.id, p.id, super::runs::PREVIEW_RUN_MAX * 2);
        w.s.apps.sweep_previews().await.unwrap();
        let state = store
            .get_deployment(w.team.id, app, p.id)
            .await
            .unwrap()
            .unwrap()
            .state;
        let index = w.s.apps.sites().read_index(w.team.id, p.id).await.unwrap();
        let (want, kept) = if on {
            (DeploymentState::Failed, false)
        } else {
            (DeploymentState::Running, true)
        };
        assert_eq!((state, index.is_some()), (want, kept));
    }
}

/// Card LR-4: a publish and a rollback tell which deployment they replaced; the first publish
/// replaces none.
#[tokio::test]
async fn a_release_tells_which_deployment_it_replaced() {
    #[derive(Default)]
    struct Told(Mutex<Vec<(Uuid, Uuid)>>);
    impl SandboxReleaseNotice for Told {
        fn released(&self, old: Uuid, live: DeploymentRow) {
            self.0.lock().unwrap().push((old, live.id));
        }
    }
    let w = world().await;
    let told = Arc::new(Told::default());
    w.s.apps.set_sandbox_release_notice(told.clone());
    let app = w.app("Handoff").await;
    let files: &[(&str, &[u8])] = &[("app.yaml", MANIFEST), ("index.html", INDEX)];
    let mut live = Vec::new();
    for name in ["one", "two"] {
        let site = w.folder(name, files).await;
        let preview = w.preview(app, site, None).await;
        let Published::Live(l) = w.publish(&w.m(), app, preview.id).await.unwrap() else {
            panic!("a person's publish is live");
        };
        live.push(l.id);
    }
    assert_eq!(*told.0.lock().unwrap(), [(live[0], live[1])]);
    let Published::Live(back) = w.publish(&w.m(), app, live[0]).await.unwrap() else {
        panic!("a person's rollback is live");
    };
    assert_eq!(
        *told.0.lock().unwrap(),
        [(live[0], live[1]), (live[1], back.id)]
    );
}
