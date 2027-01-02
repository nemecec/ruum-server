//! The rules of card B-1 on the in-memory services: resolution (path tricks, no existence
//! oracle across tenants), the deployer check and both halves of an agent's intersection, the
//! role rules, the preview principal and its cap, publish and revocation, the end of bindings
//! and the repair pass. Every refusal is shown next to the same deployer succeeding on an
//! equal target (decision 0006 G: no probe passes vacuously).

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::CreateApp;
use crate::apps::deployments::runs::{CutRelease, CutReleaseNotice};
use crate::apps::deployments::{CreateDeployment, PublishDeployment, Published, SourceRequest};
use crate::apps::store::{DeploymentState, NewReleaseRun, RunTargets};
use crate::identity::VerifiedLogin;
use crate::journal::EventType;
use crate::journal::memory::MemoryJournal;
use crate::nodes::{LinkKind, NewNode, NewTyped, NodeKind, OnConflict};
use crate::sharing::Grantee;
use crate::tenants::{MemberRole, Tenant};
use crate::{Services, UserId};
use std::time::Duration;

mod deliveries;
mod resend;
mod subscriptions;

const INDEX: &[u8] = b"<!doctype html><title>x</title>";

struct World {
    s: Services,
    journal: Arc<MemoryJournal>,
    team: Tenant,
    owner: UserId,
    member: UserId,
    guest: UserId,
    /// `Projects` in the team root.
    projects: NodeId,
    /// `Projects/Docs`, the target of most bindings.
    docs: NodeId,
    /// `Private` in the team root: the guest has no grant there.
    private: NodeId,
    /// `Projects/Guest work`: the guest has `edit` here.
    guest_work: NodeId,
    /// A database node in `Projects` (the guest has `view` on it through `Projects`).
    db: NodeId,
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

async fn folder(s: &Services, c: &Context, parent: NodeId, name: &str) -> NodeId {
    s.nodes
        .create(
            c,
            NewNode {
                parent_id: parent,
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
        .id
}

async fn world() -> World {
    let (s, handles) = Services::in_memory_with_handles();
    world_of(s, handles.journal).await
}

/// `journal` is that of `s` when `s` is in memory.
async fn world_of(s: Services, journal: Arc<MemoryJournal>) -> World {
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
    for (u, role) in [(&member, MemberRole::Member), (&guest, MemberRole::Guest)] {
        let (_, token) = s
            .tenants
            .invite(&o, u.email.clone(), role, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(u.id), &token)
            .await
            .unwrap();
    }
    let projects = folder(&s, &o, team.root_node_id, "Projects").await;
    let docs = folder(&s, &o, projects, "Docs").await;
    let private = folder(&s, &o, team.root_node_id, "Private").await;
    let guest_work = folder(&s, &o, projects, "Guest work").await;
    s.sharing
        .add_grant(&o, projects, Grantee::User { id: guest.id }, Role::View)
        .await
        .unwrap();
    s.sharing
        .add_grant(&o, guest_work, Grantee::User { id: guest.id }, Role::Edit)
        .await
        .unwrap();
    let db = s
        .nodes
        .create_typed(
            &o,
            NewTyped {
                parent_id: projects,
                name: "garden.db".into(),
                node_type: "database".into(),
                provider: "ruum.database".into(),
                manifest: json!({}),
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    World {
        s,
        journal,
        team,
        owner: owner.id,
        member: member.id,
        guest: guest.id,
        projects,
        docs,
        private,
        guest_work,
        db,
    }
}

impl World {
    fn m(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    fn g(&self) -> Context {
        ctx(self.team.id, self.guest)
    }

    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    async fn app_in(&self, c: &Context, parent: NodeId, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                c,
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

    /// A site folder with `manifest` in `parent`, made by `c`.
    async fn site(&self, c: &Context, parent: NodeId, manifest: &str) -> NodeId {
        let f = folder(
            &self.s,
            c,
            parent,
            &format!("site {}", Uuid::now_v7().simple()),
        )
        .await;
        for (name, data) in [("app.yaml", manifest.as_bytes()), ("index.html", INDEX)] {
            let n = self
                .s
                .nodes
                .create(
                    c,
                    NewNode {
                        parent_id: f,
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
                .put_content(c, n, bytes::Bytes::copy_from_slice(data), None, None)
                .await
                .unwrap();
        }
        f
    }

    async fn deploy_draft(
        &self,
        c: &Context,
        app: NodeId,
        manifest: &str,
        site_parent: NodeId,
        draft: Option<&str>,
    ) -> Result<crate::apps::AppDeployment> {
        let site = self.site(c, site_parent, manifest).await;
        self.s
            .apps
            .create_deployment(
                c,
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: site,
                        version_id: None,
                    },
                    label: None,
                    draft: draft.map(str::to_string),
                },
            )
            .await
    }

    async fn deploy(
        &self,
        c: &Context,
        app: NodeId,
        manifest: &str,
        site_parent: NodeId,
    ) -> Result<crate::apps::AppDeployment> {
        self.deploy_draft(c, app, manifest, site_parent, None).await
    }

    /// Waits until the deployment stops moving and returns it.
    async fn settled(&self, c: &Context, app: NodeId, dep: Uuid) -> crate::apps::AppDeployment {
        for _ in 0..100 {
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

    /// A ready preview of `manifest` by `c`.
    async fn ready(&self, c: &Context, app: NodeId, manifest: &str, site_parent: NodeId) -> Uuid {
        let d = self.deploy(c, app, manifest, site_parent).await.unwrap();
        let d = self.settled(c, app, d.id).await;
        assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
        d.id
    }

    async fn publish(&self, c: &Context, app: NodeId, dep: Uuid) -> Uuid {
        match self
            .s
            .apps
            .publish_deployment(
                c,
                app,
                dep,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
        {
            Published::Live(d) => d.id,
            Published::ApprovalRequired(v) => panic!("an approval: {v}"),
        }
    }

    async fn sees(&self, principal: Uuid, node: NodeId) -> bool {
        self.s
            .authz
            .check(
                &SubjectRef::object(ObjectRef::new("app", principal)),
                "view",
                &ObjectRef::node(node),
                None,
            )
            .await
            .unwrap()
    }

    async fn rows(&self, q: BindingQuery) -> Vec<BindingRow> {
        self.s
            .apps
            .store()
            .list_bindings(self.team.id, &BindingQuery { limit: 100, ..q })
            .await
            .unwrap()
    }

    fn entries(&self, event: EventType) -> Vec<crate::journal::JournalEntry> {
        self.journal
            .entries(self.team.id)
            .into_iter()
            .filter(|e| e.event == event)
            .collect()
    }

    /// An agent of `user` with `scope`.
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
}

fn binding(node: &str, role: &str) -> String {
    format!("runtime: static\nbindings:\n  docs:\n    node: \"{node}\"\n    role: {role}\n")
}

/// The status, code, hint and details of a refusal.
fn refusal(e: &Error) -> (u16, String, Option<String>, Value) {
    let a = e.to_api();
    (
        e.http_status(),
        a.code.as_str().to_string(),
        a.hint.clone(),
        a.details.as_deref().cloned().unwrap_or(Value::Null),
    )
}

/// The whole JSON error body.
fn body(e: &Error) -> String {
    serde_json::to_string(&e.to_api()).unwrap()
}

fn not_allowed(e: &Error, name: &str) {
    let (status, code, hint, details) = refusal(e);
    assert_eq!(
        (status, code.as_str(), hint.as_deref()),
        (403, "permission_denied", Some("binding_not_allowed")),
        "{e:?}"
    );
    assert_eq!(details["binding"], name, "{details}");
}

fn not_ready(e: &Error) -> Value {
    let (status, code, hint, details) = refusal(e);
    assert_eq!(
        (status, code.as_str(), hint.as_deref()),
        (409, "conflict", Some("bindings_not_ready")),
        "{e:?}"
    );
    details
}

// ------------------------------------------------------------------ pure rules

#[test]
fn references_and_paths() {
    let id = Uuid::now_v7();
    assert_eq!(
        parse_node_ref(&format!("node:{id}")),
        Some(NodeRef::Id(NodeId(id)))
    );
    for bad in [
        "".to_string(),
        "node:".into(),
        "node:not-a-uuid".into(),
        format!("node:{}", id.simple()),
        format!("node: {id}"),
        "/..".into(),
        "/a/../..".into(),
        "/x".repeat(MAX_PATH_SEGMENTS + 1),
        "a".repeat(MAX_REFERENCE_CHARS + 1),
    ] {
        assert_eq!(parse_node_ref(&bad), None, "{bad}");
    }
    let abs = |s: &str| match parse_node_ref(s) {
        Some(NodeRef::Absolute(v)) => v,
        other => panic!("{s}: {other:?}"),
    };
    assert_eq!(abs("/Photos/Garden"), ["Photos", "Garden"]);
    assert_eq!(abs("//Photos/./Garden/"), ["Photos", "Garden"]);
    assert_eq!(abs("/Photos/x/../Garden"), ["Photos", "Garden"]);
    assert!(abs("/").is_empty());
    let base: Vec<String> = vec!["Projects".into(), "App".into()];
    let rel = |s: &str| match parse_node_ref(s) {
        Some(NodeRef::Relative(r)) => normalize(base.clone(), &r),
        other => panic!("{s}: {other:?}"),
    };
    assert_eq!(rel("../garden.db").unwrap(), ["Projects", "garden.db"]);
    assert_eq!(rel(".//..//Docs/").unwrap(), ["Projects", "Docs"]);
    assert_eq!(rel("../../Private").unwrap(), ["Private"]);
    assert_eq!(rel("../../.."), None, "above the tenant root");
}

#[test]
fn intersection_and_caps() {
    let now = crate::now();
    let scope = |max_role, expired: bool| Scope {
        subtree: None,
        max_role,
        expires_at: expired.then(|| now - time::Duration::seconds(1)),
    };
    // No scope: the user's role.
    assert_eq!(scope_cap(None, true, now), Some(Role::Manage));
    assert_eq!(
        intersect(Some(Role::Edit), scope_cap(None, true, now)),
        Some(Role::Edit)
    );
    // The scope lowers the user's role, never raises it.
    let s = scope(Role::View, false);
    assert_eq!(
        intersect(Some(Role::Manage), scope_cap(Some(&s), true, now)),
        Some(Role::View)
    );
    let s = scope(Role::Manage, false);
    assert_eq!(
        intersect(Some(Role::View), scope_cap(Some(&s), true, now)),
        Some(Role::View)
    );
    // Outside the subtree, or expired: nothing.
    assert_eq!(
        intersect(Some(Role::Manage), scope_cap(Some(&s), false, now)),
        None
    );
    let s = scope(Role::Manage, true);
    assert_eq!(
        intersect(Some(Role::Manage), scope_cap(Some(&s), true, now)),
        None
    );
    // No user role: nothing, whatever the scope.
    assert_eq!(intersect(None, Some(Role::Manage)), None);
    // Previews.
    assert_eq!(preview_role(Role::Edit), Role::View);
    assert_eq!(preview_role(Role::View), Role::View);
    let req = vec!["orders.read".to_string(), "orders.write".to_string()];
    assert_eq!(
        preview_scopes(&req, Some(&vec![json!("orders.read")])),
        ["orders.read"]
    );
    assert!(preview_scopes(&req, None).is_empty());
}

#[test]
fn environment_of_granted_bindings() {
    let row = |name: &str, kind, active: bool| BindingRow {
        tenant_id: TenantId::new(),
        id: Uuid::now_v7(),
        app_node_id: NodeId::new(),
        deployment_id: Uuid::now_v7(),
        principal_id: Uuid::now_v7(),
        name: name.into(),
        kind,
        target_node_id: NodeId(Uuid::nil()),
        role: Some(Role::View),
        api: None,
        scopes: Vec::new(),
        on_behalf_of_user: false,
        granted_by: Actor::user(UserId::new()),
        created_at: crate::now(),
        revoked_at: (!active).then(crate::now),
        revoke_reason: (!active).then_some(RevokeReason::Dropped),
    };
    let env = binding_env(&[
        row("photos", BindingKind::Node, true),
        row("gone", BindingKind::Node, false),
        row("shop", BindingKind::Api, true),
    ]);
    assert_eq!(
        env,
        [(
            format!("RUUM_BINDING_{}", "PHOTOS"),
            Uuid::nil().to_string()
        )]
    );
}

// ------------------------------------------------------------------ grants and previews

#[tokio::test]
async fn a_folder_binding_is_the_previews_own_until_a_publish() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    // A relative path from the app node: `..` is the app's folder.
    let dep = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    let d =
        w.s.apps
            .get_deployment(&w.m(), app, dep, Duration::ZERO)
            .await
            .unwrap();
    let stage = d.stages.iter().find(|s| s["name"] == "bindings").unwrap();
    assert_eq!(stage["state"], "done", "{stage}");
    // The preview's principal reads the target; the live principal does not.
    assert!(w.sees(dep, w.docs).await);
    assert!(!w.sees(app.0, w.docs).await);
    let rows = w
        .rows(BindingQuery {
            principal: Some(dep),
            ..Default::default()
        })
        .await;
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(
        (r.target_node_id, r.role, r.kind, r.deployment_id),
        (w.docs, Some(Role::View), BindingKind::Node, dep)
    );
    assert_eq!(r.granted_by, w.m().actor);
    assert_eq!(binding_env(&rows)[0].0, format!("RUUM_BINDING_{}", "DOCS"));
    let granted = w.entries(EventType::AppBindingGranted);
    assert_eq!(granted.len(), 1);
    assert_eq!(granted[0].node_id, Some(app));
    assert_eq!(granted[0].data["principal_id"], json!(dep));
    // A publish gives the live principal its own row and tuple; the preview keeps its own.
    let live = w.publish(&w.m(), app, dep).await;
    assert!(w.sees(app.0, w.docs).await);
    assert!(w.sees(dep, w.docs).await);
    let live_rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(live_rows.len(), 1);
    assert_eq!(live_rows[0].deployment_id, live);
    let d =
        w.s.apps
            .get_deployment(&w.m(), app, live, Duration::ZERO)
            .await
            .unwrap();
    let stage = d.stages.iter().find(|s| s["name"] == "bindings").unwrap();
    assert_eq!(stage["state"], "done", "{stage}");
    // Publishing the same binding again keeps the live row (no new grant).
    let again = w
        .ready(&w.m(), app, &binding("/Projects/Docs", "view"), w.projects)
        .await;
    w.publish(&w.m(), app, again).await;
    let after = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, live_rows[0].id);
}

#[tokio::test]
async fn a_publish_that_drops_a_binding_revokes_it_for_real() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(
            &w.m(),
            app,
            &binding(&format!("node:{}", w.docs), "view"),
            w.projects,
        )
        .await;
    w.publish(&w.m(), app, dep).await;
    assert!(w.sees(app.0, w.docs).await);
    // The owner publishes a version without the binding.
    let plain = w.ready(&w.o(), app, "runtime: static\n", w.projects).await;
    w.publish(&w.o(), app, plain).await;
    assert!(
        !w.sees(app.0, w.docs).await,
        "the tuple is gone, not only the row"
    );
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            ..Default::default()
        })
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].revoke_reason, Some(RevokeReason::Dropped));
    let revoked = w.entries(EventType::AppBindingRevoked);
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].actor, w.o().actor, "the publisher is the actor");
    assert_eq!(revoked[0].data["reason"], "dropped");
    // The preview's own grant is not touched by the live publish.
    assert!(w.sees(dep, w.docs).await);
}

#[tokio::test]
async fn previews_end_their_grants_when_superseded_or_expired() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let yaml = binding("../Docs", "view");
    let first = w
        .deploy_draft(&w.m(), app, &yaml, w.projects, Some("main"))
        .await
        .unwrap();
    assert_eq!(
        w.settled(&w.m(), app, first.id).await.state,
        DeploymentState::Ready
    );
    assert!(w.sees(first.id, w.docs).await);
    let second = w
        .deploy_draft(&w.m(), app, &yaml, w.projects, Some("main"))
        .await
        .unwrap();
    assert_eq!(
        w.settled(&w.m(), app, second.id).await.state,
        DeploymentState::Ready
    );
    assert!(
        !w.sees(first.id, w.docs).await,
        "the superseded preview's tuple is gone"
    );
    assert!(w.sees(second.id, w.docs).await);
    // Expiry: the sweeper (here the state set by the store) ends the grant.
    w.s.apps
        .store()
        .set_deployment_state(w.team.id, second.id, DeploymentState::Expired)
        .await
        .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert!(!w.sees(second.id, w.docs).await);
    let revoked = w.entries(EventType::AppBindingRevoked);
    assert_eq!(revoked.len(), 2);
    for e in &revoked {
        assert_eq!(e.data["reason"], "preview_expired");
        assert_eq!(
            e.actor,
            app_ctx(w.team.id, app).actor,
            "the app is the actor"
        );
    }
    // The live principal never had them.
    assert!(!w.sees(app.0, w.docs).await);
}

// ------------------------------------------------------------------ the deployer check

#[tokio::test]
async fn a_deployer_without_the_role_is_refused() {
    let w = world().await;
    let app = w.app_in(&w.o(), w.guest_work, "Guest app").await;
    let db = format!("node:{}", w.db);
    // The guest has view on the database: a view binding passes the check (and waits for
    // B-1d), an edit binding does not.
    let e = w
        .deploy(&w.g(), app, &binding(&db, "view"), w.guest_work)
        .await
        .unwrap_err();
    not_ready(&e);
    let e = w
        .deploy(&w.g(), app, &binding(&db, "edit"), w.guest_work)
        .await
        .unwrap_err();
    not_allowed(&e, "docs");
    // The member, who manages the database, passes the edit check.
    let e = w
        .deploy(&w.m(), app, &binding(&db, "edit"), w.guest_work)
        .await
        .unwrap_err();
    not_ready(&e);
    // A folder the guest can see is granted; one it cannot see is refused.
    let ok = w
        .deploy(
            &w.g(),
            app,
            &binding(&format!("node:{}", w.guest_work), "view"),
            w.guest_work,
        )
        .await
        .unwrap();
    assert_eq!(
        w.settled(&w.g(), app, ok.id).await.state,
        DeploymentState::Ready
    );
    let e = w
        .deploy(
            &w.g(),
            app,
            &binding(&format!("node:{}", w.private), "view"),
            w.guest_work,
        )
        .await
        .unwrap_err();
    not_allowed(&e, "docs");
    // No refusal left a deployment.
    let page =
        w.s.apps
            .list_deployments(&w.m(), app, None, crate::paging::PageRequest::default())
            .await
            .unwrap();
    assert_eq!(page.items.len(), 1);
}

#[tokio::test]
async fn an_agent_needs_its_scope_to_reach_the_target() {
    let w = world().await;
    let work = folder(&w.s, &w.m(), w.private, "Bot work").await;
    let inside = folder(&w.s, &w.m(), work, "Inside").await;
    let bot = w.agent(w.member, Some(work), Role::Manage).await;
    let app = w.app_in(&w.m(), work, "Bot app").await;
    // Inside the scope: granted.
    let ok = w
        .deploy(&bot, app, &binding(&format!("node:{inside}"), "view"), work)
        .await
        .unwrap();
    assert_eq!(
        w.settled(&bot, app, ok.id).await.state,
        DeploymentState::Ready
    );
    assert!(w.sees(ok.id, inside).await);
    // Its user manages `Docs`, but the scope does not reach it.
    let e = w
        .deploy(
            &bot,
            app,
            &binding(&format!("node:{}", w.docs), "view"),
            work,
        )
        .await
        .unwrap_err();
    not_allowed(&e, "docs");
    // The user alone passes the same binding.
    let e = w
        .deploy(
            &w.m(),
            app,
            &binding(&format!("node:{}", w.db), "view"),
            work,
        )
        .await
        .unwrap_err();
    not_ready(&e);
    let e = w
        .deploy(&bot, app, &binding(&format!("node:{}", w.db), "view"), work)
        .await
        .unwrap_err();
    not_allowed(&e, "docs");
}

#[tokio::test]
async fn an_agent_needs_its_users_role_on_the_target() {
    let w = world().await;
    // The guest's agent: no subtree, manage. Its user may view the database and edit
    // `Guest work`.
    let bot = w.agent(w.guest, None, Role::Manage).await;
    let app = w.app_in(&w.o(), w.guest_work, "Guest bot app").await;
    let db = format!("node:{}", w.db);
    let e = w
        .deploy(&bot, app, &binding(&db, "view"), w.guest_work)
        .await
        .unwrap_err();
    not_ready(&e);
    // The scope reaches the database with manage, the user has only view.
    let e = w
        .deploy(&bot, app, &binding(&db, "edit"), w.guest_work)
        .await
        .unwrap_err();
    not_allowed(&e, "docs");
    // A folder its user cannot see, inside the scope.
    let e = w
        .deploy(
            &bot,
            app,
            &binding(&format!("node:{}", w.private), "view"),
            w.guest_work,
        )
        .await
        .unwrap_err();
    not_allowed(&e, "docs");
}

#[tokio::test]
async fn edit_is_only_for_databases() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Writer").await;
    let ok = w
        .deploy(
            &w.m(),
            app,
            &binding(&format!("node:{}", w.docs), "view"),
            w.projects,
        )
        .await
        .unwrap();
    assert_eq!(
        w.settled(&w.m(), app, ok.id).await.state,
        DeploymentState::Ready
    );
    // The member manages `Docs`, yet a folder binding with edit is a 422 with a pointer.
    let e = w
        .deploy(
            &w.m(),
            app,
            &binding(&format!("node:{}", w.docs), "edit"),
            w.projects,
        )
        .await
        .unwrap_err();
    let (status, code, hint, details) = refusal(&e);
    assert_eq!((status, code.as_str()), (422, "validation_failed"), "{e:?}");
    assert_eq!(hint.as_deref(), Some("/bindings/docs/role"));
    assert_eq!(details["pointer"], "/bindings/docs/role");
    assert!(!w.sees(app.0, w.docs).await);
}

// ------------------------------------------------------------------ resolution

#[tokio::test]
async fn targets_that_do_not_resolve_all_fail_alike() {
    let w = world().await;
    let app = w.app_in(&w.o(), w.guest_work, "Probe").await;
    // Another tenant, of which the member is a member too: its node is visible to the member
    // in that tenant, never through this one.
    let other =
        w.s.tenants
            .create_team(&Actor::user(w.member), "Other Club".into())
            .await
            .unwrap();
    let foreign = folder(&w.s, &ctx(other.id, w.member), other.root_node_id, "Theirs").await;
    // A node in the trash.
    let trashed = folder(&w.s, &w.m(), w.guest_work, "Old").await;
    w.s.nodes.trash(&w.m(), trashed, None).await.unwrap();
    // The control: the member binds a visible folder.
    let ok = w
        .deploy(
            &w.m(),
            app,
            &binding(&format!("node:{}", w.docs), "view"),
            w.projects,
        )
        .await
        .unwrap();
    assert_eq!(
        w.settled(&w.m(), app, ok.id).await.state,
        DeploymentState::Ready
    );
    let mut bodies = Vec::new();
    for (who, target) in [
        (w.m(), format!("node:{foreign}")),
        (w.m(), format!("node:{}", Uuid::now_v7())),
        (w.m(), format!("node:{trashed}")),
        (w.m(), "/Projects/Nowhere".into()),
        // The guest cannot see `Private`.
        (w.g(), format!("node:{}", w.private)),
        (w.g(), "/Private".into()),
        // The guest cannot see the folder above its app, so relative paths do not resolve.
        (w.g(), "../Docs".into()),
    ] {
        let e = w
            .deploy(&who, app, &binding(&target, "view"), w.guest_work)
            .await
            .unwrap_err();
        not_allowed(&e, "docs");
        bodies.push(body(&e));
    }
    for b in &bodies {
        assert_eq!(b, &bodies[0], "every unresolved target has the same answer");
    }
    assert!(!bodies[0].contains(&foreign.to_string()));
}

#[tokio::test]
async fn path_tricks_stay_in_the_tenant() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Paths").await;
    // Each of these names `Projects/Docs`.
    for path in [
        "../Docs",
        "..//Docs/",
        "./../Docs",
        "/Projects/./Docs/",
        "//Projects//Docs",
        "/projects/docs",
    ] {
        let d = w
            .deploy(&w.m(), app, &binding(path, "view"), w.projects)
            .await
            .unwrap_or_else(|e| panic!("{path}: {e:?}"));
        assert_eq!(
            w.settled(&w.m(), app, d.id).await.state,
            DeploymentState::Ready
        );
        assert!(w.sees(d.id, w.docs).await, "{path}");
    }
    // A member link to `Docs` in the app's folder (made by the owner, who may share `Docs`;
    // the probe fails when the link cannot be made), and a Cyrillic lookalike.
    let link =
        w.s.nodes
            .create(
                &w.o(),
                NewNode {
                    parent_id: w.projects,
                    name: "Docs link".into(),
                    kind: NodeKind::Link,
                    node_type: None,
                    link: Some(crate::nodes::LinkSpec {
                        target: w.docs,
                        kind: LinkKind::Member,
                    }),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .expect("the member link of the probe")
            .value;
    assert_eq!(link.kind, NodeKind::Link);
    for path in [
        "/../Projects/Docs",
        "../../../Docs",
        "/Pr\u{43e}jects/Docs",
        "../Docs link",
    ] {
        let e = w
            .deploy(&w.m(), app, &binding(path, "view"), w.projects)
            .await
            .unwrap_err();
        not_allowed(&e, "docs");
    }
    // A typed node in the app's folder resolves (and waits for B-1d).
    let e = w
        .deploy(&w.m(), app, &binding("../garden.db", "view"), w.projects)
        .await
        .unwrap_err();
    not_ready(&e);
}

// ------------------------------------------------------------------ API bindings

const API_MANIFEST: &str = "runtime: static\nroles:\n  ops:\n    description: Operators\n\
apis:\n  orders:\n    visibility: internal\n    protocol: http\n    spec: orders.yaml\n    \
scopes: [orders.read, orders.write]\n    preview_scopes: [orders.read]\n    granted_by: ops\n";

fn api_binding(app: NodeId, api: &str, scopes: &str) -> String {
    format!(
        "runtime: static\nbindings:\n  shop:\n    node: node:{app}\n    api: {api}\n    scopes: {scopes}\n"
    )
}

/// An API binding's address is a DNS name (`dns_label`): a binding or API name that ends in `_`
/// has no DNS label and is refused with its pointer (Kimi re-checks of B-3b).
#[tokio::test]
async fn api_binding_names_without_a_dns_label_are_refused() {
    let w = world().await;
    let shop = w.app_in(&w.m(), w.projects, "Shop").await;
    let p = w.ready(&w.m(), shop, API_MANIFEST, w.projects).await;
    w.publish(&w.m(), shop, p).await;
    let caller = w.app_in(&w.m(), w.projects, "Caller").await;
    for (manifest, pointer) in [
        (
            format!(
                "runtime: static\nbindings:\n  shop_:\n    node: node:{shop}\n    api: orders\n    \
                 scopes: [orders.read]\n"
            ),
            "/bindings/shop_",
        ),
        (
            format!(
                "runtime: static\nbindings:\n  shop:\n    node: node:{shop}\n    api: orders_\n    \
                 scopes: [orders.read]\n"
            ),
            "/bindings/shop/api",
        ),
    ] {
        let e = w
            .deploy(&w.m(), caller, &manifest, w.projects)
            .await
            .unwrap_err();
        let (status, code, _, details) = refusal(&e);
        assert_eq!((status, code.as_str()), (422, "validation_failed"), "{e:?}");
        assert_eq!(details["code"], "name_not_dns", "{details}");
        assert_eq!(details["pointer"], pointer, "{details}");
    }
}

#[tokio::test]
async fn api_bindings_are_checked_then_wait_for_b3() {
    let w = world().await;
    let shop = w.app_in(&w.m(), w.projects, "Shop").await;
    let p = w.ready(&w.m(), shop, API_MANIFEST, w.projects).await;
    w.publish(&w.m(), shop, p).await;
    let caller = w.app_in(&w.m(), w.projects, "Caller").await;

    let can_call = |principal: Uuid, target: NodeId, api: &str, scope: &str| {
        let authz = w.s.authz.clone();
        let api = api.to_string();
        let scope = scope.to_string();
        async move {
            authz
                .check(
                    &SubjectRef::object(ObjectRef::new("app", principal)),
                    "call",
                    &api_scope_object(target, &api, &scope),
                    None,
                )
                .await
                .unwrap()
        }
    };

    // The member manages the shop: a preview succeeds with ONLY preview_scopes (`orders.read`),
    // never `orders.write` (kills `apps-binding-preview-cap-off.sh`).
    let dep = w
        .ready(
            &w.m(),
            caller,
            &api_binding(shop, "orders", "[orders.read, orders.write]"),
            w.projects,
        )
        .await;
    let preview_rows = w
        .rows(BindingQuery {
            app: Some(caller),
            principal: Some(dep),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(preview_rows.len(), 1);
    assert_eq!(preview_rows[0].kind, BindingKind::Api);
    assert_eq!(preview_rows[0].api.as_deref(), Some("orders"));
    assert_eq!(preview_rows[0].scopes, vec!["orders.read"]);
    assert!(can_call(dep, shop, "orders", "orders.read").await);
    assert!(!can_call(dep, shop, "orders", "orders.write").await);

    // Publishing to live grants the full requested scopes (`orders.read` and `orders.write`)
    // on the live app principal.
    w.publish(&w.m(), caller, dep).await;
    let live_rows = w
        .rows(BindingQuery {
            app: Some(caller),
            principal: Some(caller.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(live_rows.len(), 1);
    assert_eq!(live_rows[0].scopes, vec!["orders.read", "orders.write"]);
    assert!(can_call(caller.0, shop, "orders", "orders.read").await);
    assert!(can_call(caller.0, shop, "orders", "orders.write").await);

    // Dropping the API binding on the next live publish revokes the row and deletes its tuples.
    let plain = w
        .ready(&w.m(), caller, "runtime: static\n", w.projects)
        .await;
    w.publish(&w.m(), caller, plain).await;
    assert!(!can_call(caller.0, shop, "orders", "orders.read").await);
    assert!(!can_call(caller.0, shop, "orders", "orders.write").await);

    // An unknown scope or API is a 422 with a pointer.
    let e = w
        .deploy(
            &w.m(),
            caller,
            &api_binding(shop, "orders", "[orders.read, orders.drop]"),
            w.projects,
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("/bindings/shop/scopes/1"));
    let e = w
        .deploy(
            &w.m(),
            caller,
            &api_binding(shop, "billing", "[orders.read]"),
            w.projects,
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("/bindings/shop/api"));
    // A node that is not an app.
    let e = w
        .deploy(
            &w.m(),
            caller,
            &api_binding(w.docs, "orders", "[orders.read]"),
            w.projects,
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().hint.as_deref(), Some("/bindings/shop/node"));

    // The guest may view the shop but neither manages it nor holds `ops`: refused.
    let guest_app = w.app_in(&w.o(), w.guest_work, "Guest caller").await;
    let e = w
        .deploy(
            &w.g(),
            guest_app,
            &api_binding(shop, "orders", "[orders.read]"),
            w.guest_work,
        )
        .await
        .unwrap_err();
    not_allowed(&e, "shop");
    assert!(
        w.rows(BindingQuery {
            app: Some(guest_app),
            ..Default::default()
        })
        .await
        .is_empty(),
        "no row is written for refused guest"
    );

    // Granting the `ops` (`granted_by`) role lets the guest grant the API binding,
    // while an agent of the guest with max_role < Manage MUST NOT escalate via `granted_by`.
    w.s.apps
        .add_app_role_grant(
            &w.m(),
            shop,
            crate::apps::roles::AddRoleGrant {
                role: "ops".into(),
                grantee: Grantee::User { id: w.guest },
                notify: false,
            },
        )
        .await
        .unwrap();
    let weak_agent = w.agent(w.guest, None, Role::Edit).await;
    let e = w
        .deploy(
            &weak_agent,
            guest_app,
            &api_binding(shop, "orders", "[orders.read]"),
            w.guest_work,
        )
        .await
        .unwrap_err();
    not_allowed(&e, "shop");
    let guest_dep = w
        .ready(
            &w.g(),
            guest_app,
            &api_binding(shop, "orders", "[orders.read]"),
            w.guest_work,
        )
        .await;
    assert!(can_call(guest_dep, shop, "orders", "orders.read").await);

    // Repair cleans up planted `app_api_scope` tuples and restores missing ones.
    let planted = api_scope_consumer_tuple(shop, "orders", "orders.write", caller.0);
    let lost = api_scope_consumer_tuple(shop, "orders", "orders.read", guest_dep);
    w.s.authz
        .write(vec![
            RelationshipUpdate::Touch(planted),
            RelationshipUpdate::Delete(lost),
        ])
        .await
        .unwrap();
    assert!(can_call(caller.0, shop, "orders", "orders.write").await);
    assert!(!can_call(guest_dep, shop, "orders", "orders.read").await);
    w.s.apps
        .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
        .await
        .unwrap();
    assert!(!can_call(caller.0, shop, "orders", "orders.write").await);
    assert!(can_call(guest_dep, shop, "orders", "orders.read").await);
}

// ------------------------------------------------------------------ trash, purge, repair

#[tokio::test]
async fn trash_revokes_and_restore_needs_a_new_check() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    assert!(w.sees(app.0, w.docs).await && w.sees(dep, w.docs).await);
    let hooks = w.s.apps.binding_hooks();
    use crate::apps::provider::LifecycleHook;
    hooks.app_trashed(w.team.id, app).await.unwrap();
    // Twice: a hook that is delivered again changes nothing.
    hooks.app_trashed(w.team.id, app).await.unwrap();
    assert!(!w.sees(app.0, w.docs).await);
    assert!(!w.sees(dep, w.docs).await);
    let revoked = w.entries(EventType::AppBindingRevoked);
    assert_eq!(revoked.len(), 2);
    assert!(revoked.iter().all(|e| e.data["reason"] == "app_trashed"));
    // A restore brings nothing back; a person's publish of the live deployment does, after
    // the check.
    hooks.app_restored(w.team.id, app).await.unwrap();
    assert!(!w.sees(app.0, w.docs).await);
    assert_eq!(w.publish(&w.m(), app, live).await, live);
    assert!(w.sees(app.0, w.docs).await);
}

#[tokio::test]
async fn the_repair_pass_removes_planted_tuples_and_the_purge_deletes_rows() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    w.publish(&w.m(), app, dep).await;
    let plain = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
    w.publish(&w.m(), app, plain).await;
    assert!(!w.sees(app.0, w.docs).await);
    // A tuple whose row is revoked comes back (a crash between the row and the tuple).
    let planted = Relationship {
        object: ObjectRef::node(w.docs),
        relation: "viewer".into(),
        subject: SubjectRef::object(ObjectRef::new("app", app.0)),
    };
    w.s.authz
        .write(vec![RelationshipUpdate::Touch(planted.clone())])
        .await
        .unwrap();
    // And a tuple of an active row went missing.
    let lost = Relationship {
        object: ObjectRef::node(w.docs),
        relation: "viewer".into(),
        subject: SubjectRef::object(ObjectRef::new("app", dep)),
    };
    w.s.authz
        .write(vec![RelationshipUpdate::Delete(lost)])
        .await
        .unwrap();
    assert!(w.sees(app.0, w.docs).await && !w.sees(dep, w.docs).await);
    let (fixed, next) =
        w.s.apps
            .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
            .await
            .unwrap();
    assert_eq!((fixed, next), (2, None));
    assert!(!w.sees(app.0, w.docs).await, "the planted tuple is gone");
    assert!(
        w.sees(dep, w.docs).await,
        "the active row has its tuple again"
    );
    // The purge deletes every row and its tuples.
    use crate::apps::provider::PurgeHook;
    w.s.apps
        .binding_hooks()
        .app_purged(w.team.id, app)
        .await
        .unwrap();
    assert!(w.rows(BindingQuery::default()).await.is_empty());
    assert!(!w.sees(dep, w.docs).await);
}

#[tokio::test]
async fn a_gone_target_ends_its_rows() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let target = folder(&w.s, &w.m(), w.projects, "Short lived").await;
    let dep = w
        .ready(&w.m(), app, &binding("../Short lived", "view"), w.projects)
        .await;
    assert!(w.sees(dep, target).await);
    w.s.nodes.trash(&w.m(), target, None).await.unwrap();
    w.s.nodes.purge(&w.o(), target).await.unwrap();
    w.s.apps.repair_bindings(w.team.id, None, 10).await.unwrap();
    let rows = w
        .rows(BindingQuery {
            target: Some(target),
            ..Default::default()
        })
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].revoke_reason, Some(RevokeReason::TargetGone));
}

/// A preview of `app` with a binding to `Docs`, whose tuple went missing (the repair writes
/// it again). Returns the preview and its row.
async fn preview_with_lost_tuple(w: &World, app: NodeId) -> (Uuid, BindingRow) {
    let dep = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    let row = w
        .rows(BindingQuery {
            principal: Some(dep),
            active_only: true,
            ..Default::default()
        })
        .await
        .remove(0);
    w.s.authz
        .write(vec![RelationshipUpdate::Delete(
            binding_tuple(&row).unwrap(),
        )])
        .await
        .unwrap();
    assert!(!w.sees(dep, w.docs).await);
    (dep, row)
}

/// A seam that revokes `row` (as its app) when the repair reaches `stage`.
fn revoke_at(
    w: &World,
    stage: u8,
    row: &BindingRow,
) -> impl Fn(u8) -> futures::future::BoxFuture<'static, ()> + Send + Sync + use<> {
    let store = w.s.apps.store().clone();
    let authz = w.s.authz.clone();
    let (tenant, app, id) = (w.team.id, row.app_node_id, row.id);
    move |at| {
        let (store, authz) = (store.clone(), authz.clone());
        Box::pin(async move {
            if at == stage {
                let ended = store
                    .revoke_bindings(
                        &app_ctx(tenant, app),
                        &*authz,
                        &[id],
                        RevokeReason::PreviewExpired,
                    )
                    .await
                    .unwrap();
                assert_eq!(ended.len(), 1);
            }
        })
    }
}

#[tokio::test]
async fn the_repair_never_brings_back_a_revoked_binding() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    // Control: without a revocation the repair writes the lost tuple again.
    let (dep, _) = preview_with_lost_tuple(&w, app).await;
    assert_eq!(
        w.s.apps
            .repair_target_with(w.team.id, w.docs, &|_| Box::pin(async {}))
            .await
            .unwrap(),
        1
    );
    assert!(w.sees(dep, w.docs).await);
    // A revocation between the first read of the rows and the read of the tuples.
    for stage in [1, 2] {
        let other = w
            .app_in(&w.m(), w.projects, &format!("Racer {stage}"))
            .await;
        let (dep, row) = preview_with_lost_tuple(&w, other).await;
        w.s.apps
            .repair_target_with(w.team.id, w.docs, &revoke_at(&w, stage, &row))
            .await
            .unwrap();
        assert!(
            !w.sees(dep, w.docs).await,
            "stage {stage}: the repair brought back the tuple of a revoked row"
        );
        let r = w
            .rows(BindingQuery {
                principal: Some(dep),
                ..Default::default()
            })
            .await;
        assert!(r.iter().all(|b| !b.is_active()), "stage {stage}: {r:?}");
    }
    // The pure rule: a row in the first read only gets no tuple; one in both reads does.
    let (_, row) = preview_with_lost_tuple(&w, app).await;
    assert!(repair_updates(std::slice::from_ref(&row), &[], &[]).is_empty());
    assert_eq!(
        repair_updates(std::slice::from_ref(&row), &[], std::slice::from_ref(&row)),
        vec![RelationshipUpdate::Touch(binding_tuple(&row).unwrap())]
    );
    // A row granted between the reads: its own grant writes the tuple.
    assert!(repair_updates(&[], &[], std::slice::from_ref(&row)).is_empty());
}

#[tokio::test]
async fn the_repair_ends_the_bindings_of_a_trashed_app_whose_hook_did_not_run() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    assert!(w.sees(app.0, w.docs).await && w.sees(dep, w.docs).await);
    // The app goes to the trash; a pod of the previous release takes the delivery: it reports
    // `suspended` / `trashed` and runs no binding hook.
    w.s.nodes.trash(&w.m(), app, None).await.unwrap();
    let report = |state, reason: Option<&str>| crate::providers::ProviderStatus {
        node_id: app,
        state,
        generation: (crate::now().unix_timestamp_nanos() / 1_000) as i64,
        observed_version_id: None,
        reason: reason.map(str::to_string),
        message: None,
        detail: None,
        export: None,
        at: crate::now(),
    };
    // Control: before the report the repair ends nothing.
    w.s.apps
        .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
        .await
        .unwrap();
    assert!(
        w.sees(app.0, w.docs).await,
        "the repair ended rows of an app it saw as live"
    );
    w.s.typed_nodes
        .report(
            w.team.id,
            &report(crate::providers::ProviderState::Suspended, Some("trashed")),
        )
        .await
        .unwrap();
    w.s.apps
        .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
        .await
        .unwrap();
    assert!(!w.sees(app.0, w.docs).await, "the live tuple stays");
    assert!(!w.sees(dep, w.docs).await, "the preview tuple stays");
    let rows = w
        .rows(BindingQuery {
            app: Some(app),
            ..Default::default()
        })
        .await;
    assert!(rows.iter().all(|b| !b.is_active()), "{rows:?}");
    let live_row = rows.iter().find(|b| b.principal_id == app.0).unwrap();
    assert_eq!(live_row.revoke_reason, Some(RevokeReason::AppTrashed));
    let revoked = w.entries(EventType::AppBindingRevoked);
    assert!(revoked.iter().any(|e| e.data["reason"] == "app_trashed"));
    assert!(revoked.iter().all(|e| e.actor.actor.id.0 == app.0));
    // A restore whose delivery has not run yet (the state still says `trashed`), then a
    // person's publish: the new rows were written after the report and stay.
    w.s.nodes
        .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    assert_eq!(w.publish(&w.m(), app, live).await, live);
    assert!(w.sees(app.0, w.docs).await);
    w.s.apps
        .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
        .await
        .unwrap();
    assert!(
        w.sees(app.0, w.docs).await,
        "the repair ended a grant made after the restore"
    );
}

#[tokio::test]
async fn an_agents_approval_names_the_added_bindings_as_app_bindings() {
    let w = world().await;
    let work = folder(&w.s, &w.m(), w.private, "Bot work").await;
    let inside = folder(&w.s, &w.m(), work, "Inside").await;
    let bot = w.agent(w.member, Some(work), Role::Manage).await;
    let app = w.app_in(&w.m(), work, "Bot app").await;
    let yaml = binding(&format!("node:{inside}"), "view");
    let dep = w.deploy(&bot, app, &yaml, work).await.unwrap();
    assert_eq!(
        w.settled(&bot, app, dep.id).await.state,
        DeploymentState::Ready
    );
    let v = match w
        .s
        .apps
        .publish_deployment(
            &bot,
            app,
            dep.id,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap()
    {
        Published::ApprovalRequired(v) => v,
        Published::Live(d) => panic!("an agent published without an approval: {d:?}"),
    };
    let changes = &v["approval"]["changes"];
    assert_eq!(changes["bindings_removed"], json!([]), "{changes}");
    let added = changes["bindings_added"].as_array().expect("an array");
    assert_eq!(added.len(), 1, "{changes}");
    // Every required field of `AppBinding` (contracts/openapi.yaml), with its type.
    let b = added[0]
        .as_object()
        .expect("an AppBinding object, not a name");
    for key in [
        "name",
        "kind",
        "target_node_id",
        "role",
        "api",
        "scopes",
        "granted_by",
    ] {
        assert!(b.contains_key(key), "AppBinding without {key}: {b:?}");
    }
    assert_eq!(b["name"], "docs");
    assert_eq!(b["kind"], "node");
    assert_eq!(b["target_node_id"], json!(inside));
    assert_eq!(b["role"], "view");
    assert_eq!(b["api"], Value::Null);
    assert_eq!(b["scopes"], json!([]));
    assert_eq!(b["granted_by"]["actor"]["kind"], "agent", "{b:?}");
    assert_eq!(b["granted_by"]["actor"]["id"], json!(bot.actor.actor.id));
    assert_eq!(b["granted_by"]["on_behalf_of"], json!(w.member));
    assert!(
        b["target_node_id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .is_ok()
    );
}

// ------------------------------------------------------------------ Kimi run 13 B-1

/// A world whose app service runs on a memory store that the test holds (for its fault
/// seam). No app exists yet when the service is replaced.
async fn world_with_store() -> (World, Arc<crate::apps::store::memory::MemoryAppStore>) {
    let mut w = world().await;
    let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(Some(
        w.journal.clone(),
    )));
    let mut parts = crate::apps::AppParts::memory(Some(w.journal.clone()));
    parts.store = store.clone();
    crate::apps::install(&mut w.s, parts).unwrap();
    (w, store)
}

/// The live deployment of `app`.
async fn live_of(w: &World, app: NodeId) -> Option<Uuid> {
    w.s.apps
        .store()
        .get_app(w.team.id, app)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id
}

/// A manifest with one node binding `name` (`view`) to `node`.
fn named_binding(name: &str, node: NodeId) -> String {
    format!("runtime: static\nbindings:\n  {name}:\n    node: \"node:{node}\"\n    role: view\n")
}

/// Writes an active row of the live principal of `app` (deployment `live`) that the live
/// manifest does not plan: what a release before the fix left when its sync failed.
async fn plant_live_row(w: &World, app: NodeId, live: Uuid, name: &str, target: NodeId) -> Uuid {
    let rows =
        w.s.apps
            .store()
            .grant_bindings(
                &w.o(),
                &*w.s.authz,
                vec![NewBinding {
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    deployment_id: live,
                    principal_id: app.0,
                    name: name.into(),
                    kind: BindingKind::Node,
                    target_node_id: target,
                    role: Some(Role::View),
                    api: None,
                    scopes: Vec::new(),
                    on_behalf_of_user: false,
                }],
            )
            .await
            .unwrap();
    assert!(w.sees(app.0, target).await);
    rows[0].id
}

async fn row(w: &World, id: Uuid) -> BindingRow {
    w.rows(BindingQuery::default())
        .await
        .into_iter()
        .find(|b| b.id == id)
        .expect("the row")
}

/// Kimi run 13 B-1, finding 1: a publish that drops the only binding while the revocation
/// fails. The revocation runs before the release, so the release does not happen and the old
/// version keeps serving with the grant it plans; the retry drops the grant for real.
#[tokio::test]
async fn a_failed_revocation_stops_the_release() {
    let (w, store) = world_with_store().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    assert!(w.sees(app.0, w.docs).await);
    let plain = w.ready(&w.o(), app, "runtime: static\n", w.projects).await;
    store.fail_revokes(RevokeReason::Dropped, 1);
    let r =
        w.s.apps
            .publish_deployment(
                &w.o(),
                app,
                plain,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await;
    assert!(
        r.is_err(),
        "the release committed although the dropped grant could not end"
    );
    assert_eq!(
        live_of(&w, app).await,
        Some(live),
        "the old version is live"
    );
    assert!(
        w.sees(app.0, w.docs).await,
        "the live version still plans it"
    );
    // The retry goes live and the grant ends.
    w.publish(&w.o(), app, plain).await;
    assert_ne!(live_of(&w, app).await, Some(live));
    assert!(!w.sees(app.0, w.docs).await);
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            ..Default::default()
        })
        .await;
    assert!(rows.iter().all(|b| !b.is_active()), "{rows:?}");
}

/// Kimi run 13 B-1, finding 1: a sync that fails after the release committed (here: the end
/// of a renamed binding's old row, whose tuple the new row keeps). A person's publish of the
/// live deployment compares the rows with the manifest, not only the names, and ends it; so
/// does the repair pass in another app.
#[tokio::test]
async fn a_failed_sync_after_the_release_is_set_right_by_a_republish_and_the_repair() {
    let (w, store) = world_with_store().await;
    let mut old_rows = Vec::new();
    let mut apps = Vec::new();
    for name in ["By publish", "By repair"] {
        let app = w.app_in(&w.m(), w.projects, name).await;
        let dep = w
            .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
            .await;
        w.publish(&w.m(), app, dep).await;
        let old = w
            .rows(BindingQuery {
                principal: Some(app.0),
                active_only: true,
                ..Default::default()
            })
            .await;
        assert_eq!(old.len(), 1);
        let renamed = w
            .ready(&w.m(), app, &named_binding("papers", w.docs), w.projects)
            .await;
        store.fail_revokes(RevokeReason::Dropped, 1);
        // The release is done; the failed end of the old row is logged.
        w.publish(&w.m(), app, renamed).await;
        assert!(
            row(&w, old[0].id).await.is_active(),
            "the fault did not hit"
        );
        assert!(w.sees(app.0, w.docs).await);
        old_rows.push(old[0].id);
        apps.push(app);
    }
    // A person publishes the live deployment again: the extra row ends.
    let live = live_of(&w, apps[0]).await.unwrap();
    assert_eq!(w.publish(&w.m(), apps[0], live).await, live);
    let ended = row(&w, old_rows[0]).await;
    assert_eq!(
        ended.revoke_reason,
        Some(RevokeReason::Dropped),
        "{ended:?}"
    );
    assert!(
        w.sees(apps[0].0, w.docs).await,
        "the renamed binding keeps its tuple"
    );
    // The repair pass ends the other app's extra row (the app as actor).
    w.s.apps
        .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
        .await
        .unwrap();
    let ended = row(&w, old_rows[1]).await;
    assert_eq!(
        ended.revoke_reason,
        Some(RevokeReason::Dropped),
        "{ended:?}"
    );
    assert!(
        w.sees(apps[1].0, w.docs).await,
        "the renamed binding keeps its tuple"
    );
    let last = w.entries(EventType::AppBindingRevoked).pop().unwrap();
    assert_eq!(last.actor.actor.id.0, apps[1].0);
}

/// Kimi run 13 B-1, finding 1: a live row that the live manifest does not plan at all (left
/// by a release before the fix, whose revocation failed). A manifest without bindings is not
/// "complete" while such a row is active: a person's publish of the live deployment ends it,
/// and so does the repair pass.
#[tokio::test]
async fn a_stale_live_grant_ends_by_a_republish_and_by_the_repair() {
    let w = world().await;
    let mut planted = Vec::new();
    let mut apps = Vec::new();
    for name in ["By publish", "By repair"] {
        let app = w.app_in(&w.m(), w.projects, name).await;
        let plain = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
        let live = w.publish(&w.m(), app, plain).await;
        planted.push(plant_live_row(&w, app, live, "docs", w.docs).await);
        apps.push((app, live));
    }
    // Each planted grant is real before (`plant_live_row` checks it).
    let (app, live) = apps[0];
    assert_eq!(w.publish(&w.m(), app, live).await, live);
    assert!(
        !w.sees(app.0, w.docs).await,
        "the republish kept a stale grant"
    );
    assert_eq!(
        row(&w, planted[0]).await.revoke_reason,
        Some(RevokeReason::Dropped)
    );
    let (app, _) = apps[1];
    w.s.apps
        .repair_bindings(w.team.id, None, REPAIR_TARGETS_PER_TENANT)
        .await
        .unwrap();
    assert!(
        !w.sees(app.0, w.docs).await,
        "the repair kept a stale grant"
    );
    assert_eq!(
        row(&w, planted[1]).await.revoke_reason,
        Some(RevokeReason::Dropped)
    );
}

/// Kimi re-check of the run 13 B-1 fixes, finding 1: a person's publish of the live
/// deployment L1 (incomplete after its row ended) waits for the live switch while another
/// person's release of L2 drops the binding. Once it holds the switch, L1 is no longer live:
/// it answers 409 and grants nothing, so L2's dropped grant does not come back. The tokio
/// lock is fair, so the release (queued first) runs before the republish.
#[tokio::test]
async fn a_republish_that_waited_for_a_newer_release_grants_nothing() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let l1 = w.publish(&w.m(), app, dep).await;
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(rows.len(), 1);
    // The row ends (as after a restore of the app): L1 is incomplete now.
    w.s.apps
        .store()
        .revoke_bindings(
            &app_ctx(w.team.id, app),
            &*w.s.authz,
            &[rows[0].id],
            RevokeReason::AppTrashed,
        )
        .await
        .unwrap();
    assert!(!w.sees(app.0, w.docs).await);
    let plain = w.ready(&w.o(), app, "runtime: static\n", w.projects).await;
    let held = w.s.apps.lock_live_switch(w.team.id, app).await.unwrap();
    let release = {
        let (apps, c) = (w.s.apps.clone(), w.o());
        tokio::spawn(async move {
            apps.publish_deployment(
                &c,
                app,
                plain,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let republish = {
        let (apps, c) = (w.s.apps.clone(), w.m());
        tokio::spawn(async move {
            apps.publish_deployment(
                &c,
                app,
                l1,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !release.is_finished() && !republish.is_finished(),
        "both wait for the switch"
    );
    drop(held);
    let l2 = match release.await.unwrap().unwrap() {
        Published::Live(d) => d.id,
        Published::ApprovalRequired(v) => panic!("an approval: {v}"),
    };
    let r = republish.await.unwrap();
    assert!(
        r.is_err(),
        "the republish of a deployment that is no longer live passed"
    );
    assert_eq!(live_of(&w, app).await, Some(l2));
    assert!(
        !w.sees(app.0, w.docs).await,
        "the republish of L1 granted again what L2 dropped"
    );
    let active = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert!(active.is_empty(), "{active:?}");
}

/// Kimi re-check of the run 13 B-1 fixes, finding 2: the repair finds a live row that the
/// live manifest (`papers`) does not plan (`docs`, left by a failed sync), and before it ends
/// the row a rollback to the `docs` version keeps that row and ends `papers`. The repair ends
/// stale rows under the live switch with the manifest read again, so the row the live
/// manifest plans now stays, with its tuple.
#[tokio::test]
async fn the_repair_keeps_a_stale_row_that_a_rollback_adopted_meanwhile() {
    let (w, store) = world_with_store().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let l1 = w.publish(&w.m(), app, dep).await;
    let old = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(old.len(), 1);
    let renamed = w
        .ready(&w.m(), app, &named_binding("papers", w.docs), w.projects)
        .await;
    store.fail_revokes(RevokeReason::Dropped, 1);
    w.publish(&w.m(), app, renamed).await;
    assert!(
        row(&w, old[0].id).await.is_active(),
        "the fault did not hit"
    );
    // The rollback runs after the repair found `docs` unplanned, before it ends it.
    let hook = {
        let (apps, c) = (w.s.apps.clone(), w.m());
        move |at: u8| {
            let (apps, c) = (apps.clone(), c.clone());
            Box::pin(async move {
                if at == 0 {
                    apps.publish_deployment(
                        &c,
                        app,
                        l1,
                        PublishDeployment::default(),
                        "https://ruum.test",
                    )
                    .await
                    .unwrap();
                }
            }) as futures::future::BoxFuture<'static, ()>
        }
    };
    w.s.apps
        .repair_target_with(w.team.id, w.docs, &hook)
        .await
        .unwrap();
    let docs = row(&w, old[0].id).await;
    assert!(
        docs.is_active(),
        "the repair ended the row that the rolled back version plans: {docs:?}"
    );
    assert!(
        w.sees(app.0, w.docs).await,
        "the live version lost its grant"
    );
    assert!(
        w.s.apps
            .live_bindings_complete(w.team.id, app, &live_manifest(&w, app).await)
            .await
            .unwrap()
    );
}

/// The manifest of the live deployment of `app`.
async fn live_manifest(w: &World, app: NodeId) -> Value {
    w.s.apps
        .live_manifest_of(w.team.id, app)
        .await
        .unwrap()
        .expect("a live manifest")
}

/// Kimi run 13 B-1, finding 2: a target with more active rows than one read returns. The
/// repair reads them all, so a principal past the first page keeps its tuple; a planted
/// tuple without a row still goes. When the target is gone, every row ends.
#[tokio::test]
async fn the_repair_reads_every_active_row_of_a_target() {
    let w = world().await;
    let big = folder(&w.s, &w.m(), w.projects, "Big").await;
    let app = w.app_in(&w.m(), w.projects, "Crowd").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let n = ROWS_PER_QUERY as usize + 20;
    let mut principals = Vec::new();
    for chunk in 0..n.div_ceil(30) {
        let rows: Vec<NewBinding> = (0..30.min(n - chunk * 30))
            .map(|_| {
                let p = Uuid::now_v7();
                principals.push(p);
                NewBinding {
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    deployment_id: dep,
                    principal_id: p,
                    name: "docs".into(),
                    kind: BindingKind::Node,
                    target_node_id: big,
                    role: Some(Role::View),
                    api: None,
                    scopes: Vec::new(),
                    on_behalf_of_user: false,
                }
            })
            .collect();
        w.s.apps
            .store()
            .grant_bindings(&w.m(), &*w.s.authz, rows)
            .await
            .unwrap();
    }
    assert_eq!(principals.len(), n);
    let planted = Relationship {
        object: ObjectRef::node(big),
        relation: "viewer".into(),
        subject: SubjectRef::object(ObjectRef::new("app", Uuid::now_v7())),
    };
    w.s.authz
        .write(vec![RelationshipUpdate::Touch(planted.clone())])
        .await
        .unwrap();
    let fixed =
        w.s.apps
            .repair_target_with(w.team.id, big, &|_| Box::pin(async {}))
            .await
            .unwrap();
    assert_eq!(fixed, 1, "only the planted tuple goes");
    let have = w.s.authz.read(&ObjectRef::node(big)).await.unwrap();
    assert!(!have.contains(&planted));
    for p in &principals[ROWS_PER_QUERY as usize - 1..] {
        assert!(
            w.sees(*p, big).await,
            "a principal past the first page lost its tuple"
        );
    }
    // The target is gone: every row ends, not only the first page.
    w.s.nodes.trash(&w.m(), big, None).await.unwrap();
    w.s.nodes.purge(&w.o(), big).await.unwrap();
    w.s.apps
        .repair_target_with(w.team.id, big, &|_| Box::pin(async {}))
        .await
        .unwrap();
    let left =
        w.s.apps
            .store()
            .list_bindings(
                w.team.id,
                &BindingQuery {
                    target: Some(big),
                    active_only: true,
                    limit: 10_000,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    assert!(
        left.is_empty(),
        "{} rows of a gone target stay active",
        left.len()
    );
}

/// Kimi run 13 B-1, finding 4: the purge of an app with a long binding history (more than
/// 10,000 rows, each preview its own principal) deletes every row and tuple in bounded
/// batches.
#[tokio::test]
async fn the_purge_of_a_long_binding_history_deletes_everything() {
    use crate::apps::provider::PurgeHook;
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Old app").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let n = 10_050;
    let mut last = Uuid::nil();
    for chunk in 0..n / 30 {
        let rows: Vec<NewBinding> = (0..30)
            .map(|i| {
                last = Uuid::now_v7();
                NewBinding {
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    deployment_id: dep,
                    principal_id: last,
                    name: format!("b{}", (chunk * 30 + i) % 30),
                    kind: BindingKind::Node,
                    target_node_id: w.docs,
                    role: Some(Role::View),
                    api: None,
                    scopes: Vec::new(),
                    on_behalf_of_user: false,
                }
            })
            .collect();
        let made =
            w.s.apps
                .store()
                .grant_bindings(&w.m(), &*w.s.authz, rows)
                .await
                .unwrap();
        // Part of the history is revoked (not the last chunk).
        if chunk % 10 == 1 {
            let ids: Vec<Uuid> = made.iter().map(|b| b.id).collect();
            w.s.apps
                .store()
                .revoke_bindings(
                    &app_ctx(w.team.id, app),
                    &*w.s.authz,
                    &ids,
                    RevokeReason::PreviewExpired,
                )
                .await
                .unwrap();
        }
    }
    assert!(w.sees(last, w.docs).await);
    w.s.apps
        .binding_hooks()
        .app_purged(w.team.id, app)
        .await
        .unwrap();
    assert!(
        w.s.apps
            .store()
            .list_bindings(
                w.team.id,
                &BindingQuery {
                    app: Some(app),
                    limit: 1,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!w.sees(last, w.docs).await);
    assert!(!w.sees(dep, w.docs).await);
}

/// Kimi re-check of the run 13 B-1 fixes: a target whose rows are all revoked is not in the
/// main pass any more, so the slow pass of the repair round deletes a tuple left there.
#[tokio::test]
async fn the_repair_round_deletes_a_tuple_on_a_target_whose_rows_are_all_revoked() {
    let w = world().await;
    let old = folder(&w.s, &w.m(), w.projects, "Old").await;
    let app = w.app_in(&w.m(), w.projects, "Gone app").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("old", old), w.projects)
        .await;
    let rows = w
        .rows(BindingQuery {
            target: Some(old),
            ..Default::default()
        })
        .await;
    assert_eq!(rows.len(), 1);
    w.s.apps
        .store()
        .revoke_bindings(
            &app_ctx(w.team.id, app),
            &*w.s.authz,
            &[rows[0].id],
            RevokeReason::PreviewExpired,
        )
        .await
        .unwrap();
    assert!(!w.sees(dep, old).await);
    // The tuple comes back (a crash, a stuck outbox, a manual write).
    w.s.authz
        .write(vec![RelationshipUpdate::Touch(
            binding_tuple(&rows[0]).unwrap(),
        )])
        .await
        .unwrap();
    assert!(w.sees(dep, old).await);
    assert!(
        !w.s.apps
            .store()
            .binding_targets(w.team.id, None, 1000)
            .await
            .unwrap()
            .contains(&old),
        "the main pass does not see the target"
    );
    w.s.apps.repair_bindings_round().await.unwrap();
    assert!(!w.sees(dep, old).await, "the orphaned tuple stays");
}

/// Kimi second re-check of the run 13 B-1 fixes: the slow pass reads one page of rows and
/// repairs at most its budget of revoked-only targets per call, then goes on from its cursor.
#[tokio::test]
async fn the_slow_repair_pass_is_bounded_and_goes_on_from_its_cursor() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Many old").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let mut granted = Vec::new();
    for i in 0..12 {
        let target = folder(&w.s, &w.m(), w.projects, &format!("Old {i}")).await;
        let row = NewBinding {
            id: Uuid::now_v7(),
            app_node_id: app,
            deployment_id: dep,
            principal_id: Uuid::now_v7(),
            name: "old".into(),
            kind: BindingKind::Node,
            target_node_id: target,
            role: Some(Role::View),
            api: None,
            scopes: Vec::new(),
            on_behalf_of_user: false,
        };
        granted.extend(
            w.s.apps
                .store()
                .grant_bindings(&w.m(), &*w.s.authz, vec![row])
                .await
                .unwrap(),
        );
    }
    let ids: Vec<Uuid> = granted.iter().map(|b| b.id).collect();
    w.s.apps
        .store()
        .revoke_bindings(
            &app_ctx(w.team.id, app),
            &*w.s.authz,
            &ids,
            RevokeReason::PreviewExpired,
        )
        .await
        .unwrap();
    let tuples: Vec<Relationship> = granted.iter().filter_map(binding_tuple).collect();
    w.s.authz
        .write(
            tuples
                .iter()
                .cloned()
                .map(RelationshipUpdate::Touch)
                .collect(),
        )
        .await
        .unwrap();
    let (fixed, next) =
        w.s.apps
            .repair_revoked_targets(w.team.id, None, 10)
            .await
            .unwrap();
    assert_eq!(fixed, 10, "one call repairs at most its budget");
    assert!(next.is_some(), "the next call goes on from a cursor");
    let (fixed, next) =
        w.s.apps
            .repair_revoked_targets(w.team.id, next, 10)
            .await
            .unwrap();
    assert_eq!((fixed, next), (2, None));
    for b in &granted {
        assert!(!w.sees(b.principal_id, b.target_node_id).await);
    }
    // The preview's active row on `Docs` is not the slow pass's.
    assert!(w.sees(dep, w.docs).await);
}

// ------------------------------------------------------- automatic rollback (card W-3c)

/// The app's own context, as the automatic rollback acts (`{kind: app}`, no person).
fn auto_ctx(w: &World, app: NodeId) -> Context {
    crate::apps::rollback::app_actor_context(w.team.id, app)
}

/// Review of W-3c, finding 5: the automatic rollback keeps only bindings that the live
/// principal holds now, and grants nothing with anyone's right. Each refusal is shown next to
/// the same check passing.
#[tokio::test]
async fn an_automatic_rollback_keeps_only_bindings_the_live_principal_holds_now() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let v1 = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    w.publish(&w.m(), app, v1).await;
    let v1_manifest = live_manifest(&w, app).await;

    // While the binding is held: kept, on the target the live principal holds.
    let kept =
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &v1_manifest)
            .await
            .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((kept[0].name.as_str(), kept[0].target), ("docs", w.docs));
    assert_eq!(kept[0].role, Some(Role::View));

    // The same binding with another role (or for another user) is not held: refused.
    let mut other_role = v1_manifest.clone();
    other_role["bindings"]["docs"]["role"] = json!("edit");
    let e =
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &other_role)
            .await
            .unwrap_err();
    not_allowed(&e, "docs");
    let mut for_user = v1_manifest.clone();
    for_user["bindings"]["docs"]["on_behalf_of_user"] = json!(true);
    let e =
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &for_user)
            .await
            .unwrap_err();
    not_allowed(&e, "docs");

    // An API binding is never granted by the app itself.
    let api = json!({ "bindings": { "orders": { "api": "orders", "scopes": ["read"] } } });
    let e =
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &api)
            .await
            .unwrap_err();
    not_allowed(&e, "orders");

    // The broken release dropped the binding: the rollback cannot bring it back, and no
    // grant is written.
    let plain = w.ready(&w.o(), app, "runtime: static\n", w.projects).await;
    w.publish(&w.o(), app, plain).await;
    assert!(!w.sees(app.0, w.docs).await);
    let granted_before = w.entries(EventType::AppBindingGranted).len();
    let e =
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &v1_manifest)
            .await
            .unwrap_err();
    not_allowed(&e, "docs");
    assert_eq!(
        w.entries(EventType::AppBindingGranted).len(),
        granted_before
    );
    assert!(!w.sees(app.0, w.docs).await);
}

/// A binding whose target is in the trash is refused even while its row is active.
#[tokio::test]
async fn an_automatic_rollback_refuses_a_binding_to_a_trashed_target() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let target = folder(&w.s, &w.m(), w.projects, "Soon in the trash").await;
    let v1 = w
        .ready(
            &w.m(),
            app,
            &binding("../Soon in the trash", "view"),
            w.projects,
        )
        .await;
    w.publish(&w.m(), app, v1).await;
    let manifest = live_manifest(&w, app).await;
    assert_eq!(
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &manifest)
            .await
            .unwrap()
            .len(),
        1
    );
    w.s.nodes.trash(&w.m(), target, None).await.unwrap();
    let e =
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(&w, app), app, &manifest)
            .await
            .unwrap_err();
    not_allowed(&e, "docs");
}

/// The world of T-771: `Caller` in `Guest work` binds an API of `Shop` in `Private`, which `Caller`
/// itself never sees. The guest got `manage` on both and publishes every version of `Caller`.
struct Bound {
    shop: NodeId,
    /// The guest's grant on `shop`.
    grant: crate::ids::GrantId,
    caller: NodeId,
    good: Uuid,
    bad: Uuid,
    manifest: Value,
}

async fn bound_to_a_hidden_app(w: &World, shop_manifest: &str) -> Bound {
    let shop = w.app_in(&w.o(), w.private, "Shop").await;
    let p = w.ready(&w.o(), shop, shop_manifest, w.private).await;
    w.publish(&w.o(), shop, p).await;
    let grant = manage(w, shop).await;
    let caller = w.app_in(&w.o(), w.guest_work, "Caller").await;
    manage(w, caller).await;
    let yaml = api_binding(shop, "orders", "[orders.read]");
    let mut live = Vec::new();
    for version in 0..3 {
        let d = w.ready(&w.g(), caller, &yaml, w.guest_work).await;
        let id = w.publish(&w.g(), caller, d).await;
        if version == 1 {
            let passed = w.s.apps.store().resolve_rollback_watch(
                w.team.id,
                id,
                None,
                crate::apps::store::RollbackWatchState::Passed,
                crate::now(),
                Some(crate::apps::rollback::PASSED_CLEAN),
                None,
                None,
            );
            assert!(passed.await.unwrap());
        }
        // Twenty people use it before the next version.
        let used = crate::apps::store::GatewayMetricSlot {
            tenant_id: w.team.id,
            app_node_id: caller,
            deployment_id: id,
            gateway_id: Uuid::now_v7(),
            slot_at: crate::now(),
            requests: 20,
            upstream_5xx: 0,
            gateway_5xx: 0,
            sources: 20,
            error_sources: 0,
            anonymous: false,
            anonymous_error: false,
            people: 20,
            error_people: 0,
        };
        let store = w.s.apps.store();
        let used = [used];
        let sent = store.record_gateway_metrics(w.team.id, &used, crate::now());
        assert_eq!(sent.await.unwrap(), 1);
        live.push(id);
    }
    Bound {
        shop,
        grant,
        caller,
        good: live[1],
        bad: live[2],
        manifest: live_manifest(w, caller).await,
    }
}

/// Gives the guest `manage` on `node`; the grant.
async fn manage(w: &World, node: NodeId) -> crate::ids::GrantId {
    let guest = Grantee::User { id: w.guest };
    w.s.sharing
        .add_grant(&w.o(), node, guest, Role::Manage)
        .await
        .unwrap()
        .value
        .id
}

impl Bound {
    async fn guest_gets(&self, w: &World, role: Role) {
        w.s.sharing
            .update_grant(&w.o(), self.shop, self.grant, role)
            .await
            .unwrap();
    }

    async fn kept(&self, w: &World) -> Result<Vec<Resolved>> {
        w.s.apps
            .check_auto_rollback_bindings(&auto_ctx(w, self.caller), self.caller, &self.manifest)
            .await
    }

    async fn refused(&self, w: &World) -> String {
        let e = self.kept(w).await.unwrap_err();
        not_allowed(&e, "shop");
        e.to_api().message
    }
}

/// T-771: a binding to an app that the app itself cannot see does not stop the automatic rollback,
/// while the person who gave it may still give it. Each way to lose that right stops it, with one
/// text that names neither the binding nor the other app.
#[tokio::test]
async fn an_automatic_rollback_checks_an_api_binding_as_the_person_who_gave_it() {
    let events = format!(
        "{}    topics:\n      orders.created: {{ scope: orders.read }}\n",
        API_MANIFEST.replace("protocol: http", "protocol: events")
    );
    for manifest in [API_MANIFEST, &events] {
        let w = world().await;
        w.s.apps.set_events_enabled(true);
        checks_the_giver(&w, manifest).await;
    }
}

async fn checks_the_giver(w: &World, shop_manifest: &str) {
    let b = bound_to_a_hidden_app(w, shop_manifest).await;
    assert!(
        !w.sees(b.caller.0, b.shop).await,
        "the app sees the other one"
    );
    let kept = b.kept(w).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((kept[0].target, kept[0].kind), (b.shop, ResolvedKind::Api));
    assert_eq!(kept[0].scopes, ["orders.read"]);

    // Fewer rights than the binding needs. The owner could still give it: that does not count.
    b.guest_gets(w, Role::View).await;
    let text = b.refused(w).await;
    for secret in ["shop", "Shop", "orders"] {
        assert!(!text.contains(secret), "{text}");
    }
    b.guest_gets(w, Role::Manage).await;
    assert!(b.kept(w).await.is_ok());

    // The bound app is in the trash.
    w.s.nodes.trash(&w.o(), b.shop, None).await.unwrap();
    assert_eq!(b.refused(w).await, text);
}

/// T-771: a person who left the space gives nothing any more, also while the binding is active.
#[tokio::test]
async fn an_automatic_rollback_refuses_a_binding_of_a_person_who_left() {
    let w = world().await;
    let b = bound_to_a_hidden_app(&w, API_MANIFEST).await;
    assert!(b.kept(&w).await.is_ok());
    w.s.tenants.remove_member(&w.o(), w.guest).await.unwrap();
    b.refused(&w).await;

    // Also when a right of theirs stayed behind: a person outside the space gives nothing.
    let left = crate::authz::tuples::grant(b.shop, Role::Manage, SubjectRef::user(w.guest));
    w.s.authz
        .write(vec![RelationshipUpdate::Touch(left)])
        .await
        .unwrap();
    b.refused(&w).await;
}

/// T-771 from the watcher to the release: with the right Ruum goes back and the binding stays; when
/// the person lost it, the broken version stays live and the issue says why.
#[tokio::test]
async fn the_watcher_goes_back_to_a_version_with_a_binding_to_a_hidden_app() {
    use crate::apps::rollback::{AutoRollbackConfig, evaluate_once};
    use crate::apps::store::{GatewayMetricSlot, RollbackWatchState};
    for may in [true, false] {
        let w = world().await;
        let b = bound_to_a_hidden_app(&w, API_MANIFEST).await;
        if !may {
            b.guest_gets(&w, Role::View).await;
        }
        let watch = w.watch(b.bad).await;
        let used = GatewayMetricSlot {
            tenant_id: w.team.id,
            app_node_id: b.caller,
            deployment_id: b.bad,
            gateway_id: Uuid::now_v7(),
            slot_at: crate::now(),
            requests: 20,
            upstream_5xx: 10,
            gateway_5xx: 0,
            sources: 20,
            error_sources: 10,
            anonymous: false,
            anonymous_error: false,
            people: 20,
            error_people: 10,
        };
        assert_eq!(watch.previous_deployment_id, b.good);
        let store = w.s.apps.store();
        let used = [used];
        let sent = store.record_gateway_metrics(w.team.id, &used, crate::now());
        assert_eq!(sent.await.unwrap(), 1);
        let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
            .await
            .unwrap();
        let ended = w.watch(b.bad).await;
        let rows = w
            .rows(BindingQuery {
                app: Some(b.caller),
                principal: Some(b.caller.0),
                active_only: true,
                ..Default::default()
            })
            .await;
        assert_eq!(rows.len(), 1, "may: {may}");
        if may {
            assert_eq!(round.rolled_back, 1, "{round:?} {:?}", ended.reason);
            assert_eq!(rows[0].granted_by.effective_user(), Some(w.guest));
        } else {
            assert_eq!(round.rollback_blocked, 1, "{round:?}");
            assert_eq!(ended.state, RollbackWatchState::RollbackBlocked);
            let issue = ended.issue_node_id.unwrap();
            let issue = w.s.issues.get(&w.s, &w.o(), issue).await.unwrap();
            let text = issue.content.body;
            assert!(text.contains("may not give it any more"), "{text}");
            assert!(!text.contains("Shop") && !text.contains(&b.shop.to_string()));
        }
    }
}

impl World {
    async fn watch(&self, deployment: Uuid) -> crate::apps::store::RollbackWatch {
        self.s
            .apps
            .store()
            .get_rollback_watch(self.team.id, deployment)
            .await
            .unwrap()
            .unwrap()
    }
}

/// A live-release hook that, once armed, waits in the next release until it is opened.
struct ReleaseGate {
    armed: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

impl ReleaseGate {
    fn armed() -> Arc<Self> {
        Arc::new(Self {
            armed: std::sync::atomic::AtomicBool::new(true),
            entered: tokio::sync::Notify::new(),
            open: tokio::sync::Notify::new(),
        })
    }
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for ReleaseGate {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &crate::actor::Actor,
    ) -> crate::error::Result<()> {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.open.notified().await;
        }
        Ok(())
    }
}

/// Kimi round 7, finding 2: a person who turns the automatic rollback off while an automatic
/// release runs (its hooks wait) never leaves the live version without its grants. The change
/// waits for the release (both take the live switch), so the release never stops after it
/// revoked the grants the old version does not plan: the old version goes live without them,
/// and only then is the setting off. Before the fix the store refused the release at its end
/// (`auto_rollback_disabled`), and the new version stayed live without its binding.
#[tokio::test]
async fn turning_the_setting_off_during_an_automatic_release_never_strips_the_live_grants() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let first = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
    w.publish(&w.m(), app, first).await;
    let v1 = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
    let v1 = w.publish(&w.m(), app, v1).await;
    let store = w.s.apps.store();
    assert!(
        store
            .resolve_rollback_watch(
                w.team.id,
                v1,
                None,
                crate::apps::store::RollbackWatchState::Passed,
                crate::now(),
                Some(crate::apps::rollback::PASSED_CLEAN),
                None,
                None
            )
            .await
            .unwrap()
    );
    let v2 = w
        .ready(&w.m(), app, &binding("../Docs", "view"), w.projects)
        .await;
    let v2 = w.publish(&w.m(), app, v2).await;
    assert!(w.sees(app.0, w.docs).await);

    let store = w.s.apps.store();
    let app_row = store.get_app(w.team.id, app).await.unwrap().unwrap();
    assert!(app_row.settings.auto_rollback.enabled);
    let prev = store
        .get_deployment(w.team.id, app, v1)
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let claim = store
        .claim_rollback_watches(now, now + crate::apps::rollback::WATCH_LEASE, 10, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|w| w.deployment_id == v2)
        .unwrap()
        .claim_token;
    let gate = ReleaseGate::armed();
    w.s.apps.add_live_hook(gate.clone());
    let release = {
        let s = w.s.clone();
        let tenant = w.team.id;
        tokio::spawn(async move {
            s.apps
                .go_live_as(
                    &auto_ctx_of(tenant, app),
                    &app_row,
                    &prev,
                    crate::apps::store::ReleaseKind::Rollback,
                    prev.version_id,
                    None,
                    false,
                    Some(crate::apps::store::RollbackDetails {
                        reason: crate::apps::store::RollbackReason::ErrorRate,
                        error_rate_before: Some(0.0),
                        error_rate_after: Some(0.5),
                        claim,
                    }),
                    0,
                )
                .await
        })
    };
    gate.entered.notified().await;
    let off = {
        let s = w.s.clone();
        let c = w.o();
        tokio::spawn(async move {
            s.apps
                .update_settings(
                    &c,
                    app,
                    crate::apps::settings::SettingsInput {
                        auto_rollback: Some(crate::apps::settings::RollbackInput {
                            enabled: Some(false),
                            error_rate_factor: None,
                        }),
                        ..Default::default()
                    },
                    None,
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!off.is_finished(), "the setting changed during the release");
    gate.open.notify_one();
    let released = release.await.unwrap().unwrap();
    off.await.unwrap().unwrap();

    let live = store
        .get_app(w.team.id, app)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id;
    assert_ne!(live, Some(v2), "the release stopped half way");
    assert_eq!(live, Some(released.deployment.id));
    assert!(!w.sees(app.0, w.docs).await);
    let after = store.get_app(w.team.id, app).await.unwrap().unwrap();
    assert!(!after.settings.auto_rollback.enabled);
}

fn auto_ctx_of(tenant: TenantId, app: NodeId) -> Context {
    crate::apps::rollback::app_actor_context(tenant, app)
}

/// Card PUBLISH-2 (RELIABILITY-1): a server that stopped between the release and its live grants
/// left the record of the release. The sweeper gives the grants with the publisher's rights of
/// now, never while a release of the app runs, and not for an agent, whose rights ended with its
/// request.
#[tokio::test]
async fn a_release_that_was_cut_off_gets_its_live_grants_from_the_sweeper() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    let store = w.s.apps.store();
    assert!(store.release_runs(10).await.unwrap().is_empty());
    let agent = w.agent(w.member, None, Role::Manage).await;
    let run = |deployment_id: Uuid, regrant_live: Option<Uuid>| NewReleaseRun {
        trash_seq: 0,
        app_node_id: app,
        deployment_id,
        regrant_live,
        migrations: Vec::new(),
        targets: RunTargets {
            release: [("docs".to_string(), w.docs)].into(),
            live: [("docs".to_string(), w.docs)].into(),
        },
    };
    let other = Uuid::now_v7();
    let told = Arc::new(Told::default());
    w.s.apps.set_cut_release_notice(told.clone());
    for (publisher, run, given) in [
        (agent, run(live, None), false),
        // An automatic rollback, with the app as actor.
        (auto_ctx_of(w.team.id, app), run(live, None), false),
        // It never went live, and the grants had ended before it began (a restore from the
        // trash): nobody asked for them.
        (w.m(), run(other, None), false),
        // Another version is live since, with a record of its own: this one says nothing about it.
        (w.m(), run(other, Some(Uuid::now_v7())), false),
        // It never went live, but it ended grants of the live version.
        (w.m(), run(other, Some(live)), true),
        (w.m(), run(live, None), true),
    ] {
        let id = run.deployment_id;
        let rows = w
            .rows(BindingQuery {
                principal: Some(app.0),
                active_only: true,
                ..Default::default()
            })
            .await;
        if !rows.is_empty() {
            w.s.apps
                .ends()
                .revoke(&w.m(), &rows, RevokeReason::Dropped)
                .await
                .unwrap();
        }
        assert!(!w.sees(app.0, w.docs).await);
        store.begin_release_run(&publisher, run).await.unwrap();
        // A release that runs now holds the live switch: its record is left alone.
        let held = w.s.apps.lock_live_switch(w.team.id, app).await.unwrap();
        w.s.apps.sweep_previews().await.unwrap();
        assert!(store.release_run(w.team.id, id).await.unwrap().is_some());
        assert!(!w.sees(app.0, w.docs).await);
        drop(held);
        w.s.apps.sweep_previews().await.unwrap();
        assert_eq!(w.sees(app.0, w.docs).await, given);
        assert!(store.release_runs(10).await.unwrap().is_empty());
    }
    let missing = CutRelease::AccessMissing(live);
    assert_eq!(
        *told.0.lock().unwrap(),
        [missing.clone(), missing],
        "an agent's release and an automatic rollback need a person"
    );
}

/// What the sweeper told.
#[derive(Default)]
struct Told(std::sync::Mutex<Vec<CutRelease>>);

#[async_trait::async_trait]
impl CutReleaseNotice for Told {
    async fn tell(&self, _: &crate::apps::store::ReleaseRun, what: &CutRelease) -> Result<()> {
        self.0.lock().unwrap().push(what.clone());
        Ok(())
    }
}

/// Card PUBLISH-2: the trash waits for a release or a repair that runs, so a grant that it wrote
/// after the first pass of the hook does not outlive the trash and come back with a restore.
#[tokio::test]
async fn the_trash_ends_a_grant_that_a_running_release_wrote_late() {
    use crate::apps::provider::LifecycleHook;
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    let manifest =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, live)
            .await
            .unwrap()
            .unwrap()
            .manifest
            .unwrap();
    let planned =
        w.s.apps
            .check_publish_bindings(&w.m(), app, live, &manifest)
            .await
            .unwrap();
    let held = w.s.apps.lock_live_switch(w.team.id, app).await.unwrap();
    let hooks = w.s.apps.binding_hooks();
    let tenant = w.team.id;
    let trash = tokio::spawn(async move { hooks.app_trashed(tenant, app).await });
    // The first pass ended the grant at once, without the switch.
    while w.sees(app.0, w.docs).await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    w.s.apps
        .sync_live_bindings(&w.m(), app, live, &planned, None)
        .await
        .unwrap();
    assert!(w.sees(app.0, w.docs).await);
    drop(held);
    trash.await.unwrap().unwrap();
    assert!(!w.sees(app.0, w.docs).await);
}

/// Card PUBLISH-2: a publish that waited for the live switch while the app went to the trash is
/// refused, for a new version and for the live one again; it gives no grant that a restore would
/// bring back.
#[tokio::test]
async fn a_publish_that_waited_while_the_app_was_trashed_is_refused() {
    use crate::apps::provider::LifecycleHook;
    for (again, restored) in [(false, false), (true, false), (false, true), (true, true)] {
        let w = world().await;
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let yaml = named_binding("docs", w.docs);
        let first = w.ready(&w.m(), app, &yaml, w.projects).await;
        let live = w.publish(&w.m(), app, first).await;
        let dep = if again {
            // The live version misses its grant, so publishing it again would give it.
            let rows = w
                .rows(BindingQuery {
                    principal: Some(app.0),
                    active_only: true,
                    ..Default::default()
                })
                .await;
            w.s.apps
                .ends()
                .revoke(&w.m(), &rows, RevokeReason::Dropped)
                .await
                .unwrap();
            live
        } else {
            w.ready(&w.m(), app, &yaml, w.projects).await
        };
        let held = w.s.apps.lock_live_switch(w.team.id, app).await.unwrap();
        let (s, m) = (w.s.clone(), w.m());
        let publish = tokio::spawn(async move {
            s.apps
                .publish_deployment(
                    &m,
                    app,
                    dep,
                    PublishDeployment::default(),
                    "https://ruum.test",
                )
                .await
        });
        // Until it waits for the switch: its own checks passed before the trash.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!publish.is_finished());
        w.s.nodes.trash(&w.m(), app, None).await.unwrap();
        if restored {
            // The whole trash passed while it waited (Kimi r11): nobody asked for a publish since.
            w.s.nodes
                .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
                .await
                .unwrap();
        }
        drop(held);
        let e = publish.await.unwrap().unwrap_err();
        assert!(e.to_string().contains("in the trash"), "{e:?}");
        w.s.apps
            .binding_hooks()
            .app_trashed(w.team.id, app)
            .await
            .unwrap();
        assert!(!w.sees(app.0, w.docs).await);
        assert!(w.s.apps.store().release_runs(10).await.unwrap().is_empty());
    }
}

/// Card PUBLISH-2 (RELIABILITY-3): the grants of a preview whose server stopped end with it.
#[tokio::test]
async fn an_interrupted_preview_loses_its_grants() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let store = w.s.apps.store();
    store
        .set_deployment_state(w.team.id, dep, DeploymentState::Running)
        .await
        .unwrap();
    store
        .renew_preview_run(w.team.id, dep, Duration::from_secs(60))
        .await
        .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert!(w.sees(dep, w.docs).await, "its runner still has the lease");
    store
        .renew_preview_run(w.team.id, dep, Duration::ZERO)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    w.s.apps.sweep_previews().await.unwrap();
    assert!(!w.sees(dep, w.docs).await);
    let failed = w.entries(EventType::AppDeploymentFailed).pop().unwrap();
    assert_eq!(failed.data["reason"], "interrupted");
    assert_eq!(failed.actor, app_ctx(w.team.id, app).actor);
}

/// Card PUBLISH-2 (review, 1): a trash hook that finds the live switch taken, in this process or by
/// another server, is delivered again: the delivery worker ends a trash delivery at a `409`. The
/// next delivery ends the grant that the release wrote meanwhile and reports the app as trashed.
#[tokio::test]
async fn a_trash_hook_that_finds_a_release_running_is_delivered_again() {
    use crate::apps::provider::LifecycleHook;
    use crate::providers::HookKind;
    use crate::providers::deliveries::{Backoff, DeliveryWorker, outcome_of};
    use crate::providers::store::DeliveryOutcome;
    use std::sync::atomic::Ordering::SeqCst;
    for elsewhere in [false, true] {
        let (w, store) = world_with_store().await;
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let dep = w
            .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
            .await;
        let live = w.publish(&w.m(), app, dep).await;
        let manifest = live_manifest(&w, app).await;
        let planned =
            w.s.apps
                .check_publish_bindings(&w.m(), app, live, &manifest)
                .await
                .unwrap();
        let held = if elsewhere {
            store.faults.switch_taken.store(true, SeqCst);
            None
        } else {
            Some(w.s.apps.lock_live_switch(w.team.id, app).await.unwrap())
        };
        w.s.nodes.trash(&w.m(), app, None).await.unwrap();
        let mut hooks = w.s.apps.binding_hooks();
        hooks.switch_wait = Duration::from_millis(50);
        let e = hooks.app_trashed(w.team.id, app).await.unwrap_err();
        let outcome = outcome_of(&e, HookKind::Trashed, 1, &Backoff::default());
        assert!(
            matches!(outcome, DeliveryOutcome::Retry { .. }),
            "elsewhere {elsewhere}: {outcome:?}"
        );
        assert!(
            !w.sees(app.0, w.docs).await,
            "the first pass waits for nobody"
        );
        w.s.apps
            .sync_live_bindings(&w.m(), app, live, &planned, None)
            .await
            .unwrap();
        assert!(w.sees(app.0, w.docs).await);
        drop(held);
        store.faults.switch_taken.store(false, SeqCst);
        DeliveryWorker::new(
            w.s.typed_nodes.clone(),
            w.s.providers.clone(),
            Backoff::default(),
        )
        .run_once(100)
        .await
        .unwrap();
        assert!(!w.sees(app.0, w.docs).await);
        let row = w.s.typed_nodes.get(w.team.id, app).await.unwrap().unwrap();
        assert_eq!(row.state, crate::providers::ProviderState::Suspended);
        assert_eq!(row.reason.as_deref(), Some("trashed"));
    }
}

/// Card PUBLISH-2 (Kimi r5, 1): a release that fails after it ended a grant of the live version
/// gives it back before it answers. When that fails too, its record stays and the sweeper does it.
/// For an agent an issue asks a person.
#[tokio::test]
async fn a_failed_release_gives_back_the_live_grants_that_it_ended() {
    use std::sync::atomic::Ordering::SeqCst;
    let (w, store) = world_with_store().await;
    let told = Arc::new(Told::default());
    w.s.apps.set_cut_release_notice(told.clone());
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    let plain = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
    for grant_fails in [false, true] {
        store.faults.releases.store(1, SeqCst);
        store.faults.grants.store(u32::from(grant_fails), SeqCst);
        w.s.apps
            .publish_deployment(
                &w.m(),
                app,
                plain,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap_err();
        assert_eq!(
            store.faults.releases.load(SeqCst),
            0,
            "the release was written"
        );
        assert_eq!(live_of(&w, app).await, Some(live));
        assert_eq!(w.sees(app.0, w.docs).await, !grant_fails);
        let left = w.s.apps.store().release_runs(10).await.unwrap().len();
        assert_eq!(left, usize::from(grant_fails));
        w.s.apps.sweep_previews().await.unwrap();
        assert!(w.sees(app.0, w.docs).await, "the live version lost access");
        assert!(w.s.apps.store().release_runs(10).await.unwrap().is_empty());
    }
    assert!(told.0.lock().unwrap().is_empty());
    // The rights of an agent end with its request.
    let row =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    let dep =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, plain)
            .await
            .unwrap()
            .unwrap();
    let agent = w.agent(w.member, None, Role::Manage).await;
    store.faults.releases.store(1, SeqCst);
    w.s.apps
        .go_live_as(
            &agent,
            &row,
            &dep,
            crate::apps::store::ReleaseKind::Publish,
            None,
            None,
            false,
            None,
            0,
        )
        .await
        .unwrap_err();
    assert!(!w.sees(app.0, w.docs).await);
    assert_eq!(
        *told.0.lock().unwrap(),
        [CutRelease::AccessMissing(live)],
        "nobody was asked for the access"
    );
}

/// Card PUBLISH-2 (review, note 1): the publisher of a cut release may not give its grants any
/// more. After a day an issue asks a person. The record stays until the app is right.
#[tokio::test]
async fn a_repair_that_fails_for_a_day_asks_a_person_for_the_access() {
    let (w, store) = world_with_store().await;
    let told = Arc::new(Told::default());
    w.s.apps.set_cut_release_notice(told.clone());
    let app = w.app_in(&w.o(), w.projects, "Planner").await;
    let dep = w
        .ready(
            &w.o(),
            app,
            &named_binding("private", w.private),
            w.projects,
        )
        .await;
    let live = w.publish(&w.o(), app, dep).await;
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    w.s.apps
        .ends()
        .revoke(&w.o(), &rows, RevokeReason::Dropped)
        .await
        .unwrap();
    // The guest has no right on the folder.
    let guest = ctx(w.team.id, w.guest);
    let runs = w.s.apps.store();
    runs.begin_release_run(
        &guest,
        NewReleaseRun {
            trash_seq: 0,
            app_node_id: app,
            deployment_id: live,
            regrant_live: None,
            migrations: Vec::new(),
            targets: RunTargets {
                release: [("private".to_string(), w.private)].into(),
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert_eq!(runs.release_runs(10).await.unwrap().len(), 1);
    assert!(told.0.lock().unwrap().is_empty());
    store.age_release_run(w.team.id, live, Duration::from_secs(25 * 3600));
    w.s.apps.sweep_previews().await.unwrap();
    assert!(!w.sees(app.0, w.private).await);
    assert_eq!(*told.0.lock().unwrap(), [CutRelease::AccessMissing(live)]);
    let run = runs.release_runs(10).await.unwrap().remove(0);
    // The owner does what the issue says.
    assert_eq!(w.publish(&w.o(), app, live).await, live);
    assert!(w.sees(app.0, w.private).await);
    // The access is there, so an error now is about something else.
    w.s.apps.tell_not_repaired(&run).await.unwrap();
    assert_eq!(
        told.0.lock().unwrap().last(),
        Some(&CutRelease::NotRepaired)
    );
    w.s.apps.sweep_previews().await.unwrap();
    assert!(runs.release_runs(10).await.unwrap().is_empty());
}

/// Card PUBLISH-2 (Kimi r6, 1): the live version kept a grant that an earlier version made on a path.
/// Another folder has the path now. A failed release gives the grant back on the first folder, and a
/// record that does not name the folder gives nothing: a person is asked.
#[tokio::test]
async fn a_grant_comes_back_on_the_same_node_when_its_path_names_another_one() {
    use std::sync::atomic::Ordering::SeqCst;
    let (w, store) = world_with_store().await;
    let told = Arc::new(Told::default());
    w.s.apps.set_cut_release_notice(told.clone());
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let yaml = binding("../Docs", "view");
    let mut live = Uuid::nil();
    for _ in 0..2 {
        let dep = w.ready(&w.m(), app, &yaml, w.projects).await;
        live = w.publish(&w.m(), app, dep).await;
    }
    let plain = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
    w.s.nodes
        .rename(&w.m(), w.docs, "Old docs".into(), OnConflict::Fail, None)
        .await
        .unwrap();
    let other = folder(&w.s, &w.m(), w.projects, "Docs").await;
    store.faults.releases.store(1, SeqCst);
    w.s.apps
        .publish_deployment(
            &w.m(),
            app,
            plain,
            PublishDeployment::default(),
            "https://ruum.test",
        )
        .await
        .unwrap_err();
    assert_eq!(live_of(&w, app).await, Some(live));
    assert!(w.sees(app.0, w.docs).await, "the live version lost access");
    assert!(!w.sees(app.0, other).await, "nobody gave this folder");
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    w.s.apps
        .ends()
        .revoke(&w.m(), &rows, RevokeReason::Dropped)
        .await
        .unwrap();
    let runs = w.s.apps.store();
    runs.begin_release_run(
        &w.m(),
        NewReleaseRun {
            trash_seq: 0,
            app_node_id: app,
            deployment_id: Uuid::now_v7(),
            regrant_live: Some(live),
            migrations: Vec::new(),
            targets: RunTargets::default(),
        },
    )
    .await
    .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert!(!w.sees(app.0, other).await && !w.sees(app.0, w.docs).await);
    assert_eq!(*told.0.lock().unwrap(), [CutRelease::AccessMissing(live)]);
}

/// Card PUBLISH-2 (Kimi r6, 2): a release lost its live switch without a sign, and another server took
/// its record over, or the trash ended it. The release then changes nothing on the live side any more.
#[tokio::test]
async fn a_release_whose_record_was_taken_writes_nothing_more() {
    for trash in [false, true] {
        let (w, faults) = world_with_store().await;
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let dep = w
            .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
            .await;
        let live = w.publish(&w.m(), app, dep).await;
        let plain = w.ready(&w.m(), app, "runtime: static\n", w.projects).await;
        let gate = ReleaseGate::armed();
        w.s.apps.add_live_hook(gate.clone());
        let (s, m) = (w.s.clone(), w.m());
        let publish = tokio::spawn(async move {
            s.apps
                .publish_deployment(
                    &m,
                    app,
                    plain,
                    PublishDeployment::default(),
                    "https://ruum.test",
                )
                .await
        });
        gate.entered.notified().await;
        let store = w.s.apps.store();
        let run = store.release_runs(10).await.unwrap().remove(0);
        if trash {
            store.end_release_run(w.team.id, app, None).await.unwrap();
            // The first request for a repair fails, and nobody else would look at the app.
            faults
                .faults
                .repairs
                .store(1, std::sync::atomic::Ordering::SeqCst);
        } else {
            let mine = store
                .take_release_run(w.team.id, run.deployment_id)
                .await
                .unwrap()
                .unwrap();
            assert_ne!(mine.fence(), run.fence());
        }
        gate.open.notify_one();
        let e = publish.await.unwrap().unwrap_err();
        assert_eq!(e.http_status(), 409, "{e:?}");
        assert_eq!(live_of(&w, app).await, Some(live));
        assert!(w.sees(app.0, w.docs).await, "it ended a grant");
        soon("the end", w.s.apps.background_idle()).await;
        // The other server's record is not the release's to end. Without one, the release asks for a
        // repair, because its last write (role flags, secret options) may be too late.
        let left = store.release_runs(10).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].regrant_live.is_none(), trash);
        assert_ne!(left[0].fence(), run.fence());
        w.s.apps.sweep_previews().await.unwrap();
        assert!(store.release_runs(10).await.unwrap().is_empty());
        assert!(w.sees(app.0, w.docs).await);
    }
}

/// Card PUBLISH-2 (Kimi r6, 6): the first sweep of a server that starts comes before anybody can be told.
/// The record waits for the next sweep.
#[tokio::test]
async fn a_record_waits_until_somebody_can_be_told() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    w.s.apps
        .ends()
        .revoke(&w.m(), &rows, RevokeReason::Dropped)
        .await
        .unwrap();
    let store = w.s.apps.store();
    store
        .begin_release_run(
            &auto_ctx_of(w.team.id, app),
            NewReleaseRun {
                trash_seq: 0,
                app_node_id: app,
                deployment_id: live,
                regrant_live: None,
                migrations: Vec::new(),
                targets: RunTargets::default(),
            },
        )
        .await
        .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert_eq!(store.release_runs(10).await.unwrap().len(), 1);
    let told = Arc::new(Told::default());
    w.s.apps.set_cut_release_notice(told.clone());
    w.s.apps.sweep_previews().await.unwrap();
    assert!(store.release_runs(10).await.unwrap().is_empty());
    assert_eq!(*told.0.lock().unwrap(), [CutRelease::AccessMissing(live)]);
}

/// Waits (10 s at most) until the stages that the test paused begin, or the work ends.
async fn soon(what: &str, f: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(10), f)
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen"));
}

/// Card PUBLISH-2 (Kimi r5, 3): the stages of a preview wait while the sweeper of another server
/// ends it. When they go on, no further stage runs, and what they wrote ends too.
#[tokio::test]
async fn stages_that_go_on_after_the_sweeper_ended_their_preview_leave_nothing() {
    use std::sync::atomic::Ordering::SeqCst;
    let (w, store) = world_with_store().await;
    store.faults.renewals.store(true, SeqCst);
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let pause = database::Pause::arm(&w.s.apps.pause_bindings_stage);
    let yaml = named_binding("docs", w.docs);
    let dep = w.deploy(&w.m(), app, &yaml, w.projects).await.unwrap().id;
    soon("the stage", pause.reached.notified()).await;
    store.expire_preview_lease(w.team.id, dep);
    assert_eq!(w.s.apps.sweep_previews().await.unwrap(), 1);
    pause.go.notify_one();
    soon("the end", w.s.apps.background_idle()).await;
    // The grant was written after the sweep.
    let rows = w
        .rows(BindingQuery {
            principal: Some(dep),
            ..Default::default()
        })
        .await;
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].is_active() && !w.sees(dep, w.docs).await);
    let index = w.s.apps.sites().read_index(w.team.id, dep).await.unwrap();
    assert!(index.is_none(), "a later stage ran for an ended preview");
    let failed = w.entries(EventType::AppDeploymentFailed);
    assert_eq!(failed.len(), 1, "it ended twice");
    let d = w.settled(&w.m(), app, dep).await;
    assert_eq!(d.state, DeploymentState::Failed);
}

/// Card PUBLISH-2 (Kimi r5, 3): a server that cannot renew the lease of a preview, or whose stages
/// run too long, stops them by itself, before a sweeper looks, also when a stage never ends. A
/// grant that is written then ends too.
#[tokio::test]
async fn a_lost_lease_stops_the_stages_of_a_preview() {
    use crate::apps::deployments::runs::LeaseTimes;
    use std::sync::atomic::Ordering::SeqCst;
    let ms = Duration::from_millis;
    for (renewals_fail, lease, run_max) in [
        (true, ms(400), Duration::from_secs(3600)),
        (false, Duration::from_secs(600), ms(300)),
    ] {
        let (w, store) = world_with_store().await;
        store.faults.renewals.store(renewals_fail, SeqCst);
        *w.s.apps.lease_times_override.lock().unwrap() = Some(LeaseTimes {
            lease,
            renew_every: ms(50),
            run_max,
        });
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let pause = database::Pause::arm(&w.s.apps.pause_bindings_stage);
        let yaml = named_binding("docs", w.docs);
        let dep = w.deploy(&w.m(), app, &yaml, w.projects).await.unwrap().id;
        soon("the stage", pause.reached.notified()).await;
        let mut d = None;
        soon("the end of the preview", async {
            d = Some(w.settled(&w.m(), app, dep).await);
        })
        .await;
        let d = d.unwrap();
        assert_eq!(d.state, DeploymentState::Failed);
        let failed = w.entries(EventType::AppDeploymentFailed).pop().unwrap();
        assert_eq!(failed.data["reason"], "interrupted");
        assert_eq!(failed.data["stage"], "bindings");
        // The stage itself ends late.
        pause.go.notify_one();
        soon("the end", w.s.apps.background_idle()).await;
        let rows = w
            .rows(BindingQuery {
                principal: Some(dep),
                ..Default::default()
            })
            .await;
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].is_active() && !w.sees(dep, w.docs).await);
    }
}

/// Card PUBLISH-2 (Kimi r8, 2): a sweep loses its live switch, and another one takes the record and ends
/// it. The role flags that the first sweep wrote may be of a version that is not live any more, so it
/// asks for one more repair.
#[tokio::test]
async fn a_sweep_whose_record_was_taken_asks_for_another_one() {
    /// The other sweep, at the first message.
    struct Other(Arc<dyn crate::apps::store::AppStore>, Told, bool);
    #[async_trait::async_trait]
    impl CutReleaseNotice for Other {
        async fn tell(
            &self,
            run: &crate::apps::store::ReleaseRun,
            what: &CutRelease,
        ) -> Result<()> {
            let taken = self
                .0
                .take_release_run(run.tenant_id, run.deployment_id)
                .await?;
            let fence = taken.map(|r| r.fence());
            self.0
                .end_release_run(run.tenant_id, run.app_node_id, fence)
                .await?;
            self.1.tell(run, what).await?;
            if self.2 {
                return Err(Error::Internal("the issue was not written".into()));
            }
            Ok(())
        }
    }
    // Also when the first sweep ends with an error.
    for fails in [false, true] {
        let w = world().await;
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let dep = w
            .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
            .await;
        let live = w.publish(&w.m(), app, dep).await;
        let rows = w
            .rows(BindingQuery {
                principal: Some(app.0),
                active_only: true,
                ..Default::default()
            })
            .await;
        w.s.apps
            .ends()
            .revoke(&w.m(), &rows, RevokeReason::Dropped)
            .await
            .unwrap();
        let store = w.s.apps.store();
        let other = Arc::new(Other(store.clone(), Told::default(), fails));
        w.s.apps.set_cut_release_notice(other.clone());
        store
            .begin_release_run(
                &auto_ctx_of(w.team.id, app),
                NewReleaseRun {
                    trash_seq: 0,
                    app_node_id: app,
                    deployment_id: live,
                    regrant_live: None,
                    migrations: Vec::new(),
                    targets: RunTargets::default(),
                },
            )
            .await
            .unwrap();
        w.s.apps.sweep_previews().await.unwrap();
        let left = store.release_runs(10).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_ne!(left[0].deployment_id, live);
        w.s.apps.sweep_previews().await.unwrap();
        assert!(store.release_runs(10).await.unwrap().is_empty());
        assert_eq!(other.1.0.lock().unwrap().len(), 1);
    }
}

/// Card PUBLISH-2 (Kimi r10, 1): a server of the release before ran the trash hook, so the record of a
/// cut release is still there after the trash and the restore. The sweep gives nothing back: after a
/// restore a person publishes again.
#[tokio::test]
async fn a_cut_release_from_before_a_trash_gives_nothing_back() {
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let live = w.publish(&w.m(), app, dep).await;
    let store = w.s.apps.store();
    let targets = [("docs".to_string(), w.docs)];
    store
        .begin_release_run(
            &w.m(),
            NewReleaseRun {
                trash_seq: 0,
                app_node_id: app,
                deployment_id: live,
                regrant_live: None,
                migrations: Vec::new(),
                targets: RunTargets {
                    release: targets.into(),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    w.s.nodes.trash(&w.m(), app, None).await.unwrap();
    let rows = w
        .rows(BindingQuery {
            principal: Some(app.0),
            active_only: true,
            ..Default::default()
        })
        .await;
    let as_app = app_ctx(w.team.id, app);
    w.s.apps
        .ends()
        .revoke(&as_app, &rows, RevokeReason::AppTrashed)
        .await
        .unwrap();
    w.s.nodes
        .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    w.s.apps.sweep_previews().await.unwrap();
    assert!(!w.sees(app.0, w.docs).await, "the restore gave access back");
    assert!(store.release_runs(10).await.unwrap().is_empty());
    assert_eq!(w.publish(&w.m(), app, live).await, live);
    assert!(w.sees(app.0, w.docs).await);
}

/// Card PUBLISH-2 (Kimi r16, 2): the trash hook comes late. The app is back, and a person gave the access
/// again: that stays. What is from before the trash ends.
#[tokio::test]
async fn a_late_trash_hook_leaves_what_a_person_gave_after_the_restore() {
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    let w = world().await;
    let app = w.app_in(&w.m(), w.projects, "Planner").await;
    let dep = w
        .ready(&w.m(), app, &named_binding("docs", w.docs), w.projects)
        .await;
    let first = w.publish(&w.m(), app, dep).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    w.s.nodes.trash(&w.m(), app, None).await.unwrap();
    w.s.nodes
        .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    // Another binding, so its row is new.
    let next = w
        .ready(
            &w.m(),
            app,
            &named_binding("work", w.guest_work),
            w.projects,
        )
        .await;
    assert_ne!(w.publish(&w.m(), app, next).await, first);
    assert!(w.sees(dep, w.docs).await, "a preview from before the trash");
    DeliveryWorker::new(
        w.s.typed_nodes.clone(),
        w.s.providers.clone(),
        Backoff::default(),
    )
    .run_once(100)
    .await
    .unwrap();
    assert!(!w.sees(dep, w.docs).await);
    assert!(w.sees(app.0, w.guest_work).await, "the new access is gone");
}

/// Card PUBLISH-2 (Kimi r19, 2): the stages of a preview wait while its app goes to the trash and comes
/// back. The preview then gets no grant, whether the trash hook came before or comes after.
#[tokio::test]
async fn a_preview_from_before_a_trash_gets_no_grant_after_the_restore() {
    use crate::providers::deliveries::{Backoff, DeliveryWorker};
    for hook_first in [true, false] {
        let w = world().await;
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let pause = database::Pause::arm(&w.s.apps.pause_bindings_stage);
        let yaml = named_binding("docs", w.docs);
        let dep = w.deploy(&w.m(), app, &yaml, w.projects).await.unwrap().id;
        soon("the stage", pause.reached.notified()).await;
        w.s.nodes.trash(&w.m(), app, None).await.unwrap();
        w.s.nodes
            .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
            .await
            .unwrap();
        let worker = DeliveryWorker::new(
            w.s.typed_nodes.clone(),
            w.s.providers.clone(),
            Backoff::default(),
        );
        if hook_first {
            worker.run_once(100).await.unwrap();
        }
        pause.go.notify_one();
        let d = w.settled(&w.m(), app, dep).await;
        assert_eq!(d.state, DeploymentState::Failed);
        worker.run_once(100).await.unwrap();
        assert!(!w.sees(dep, w.docs).await, "hook first: {hook_first}");
        // A new preview gets it.
        let next = w.ready(&w.m(), app, &yaml, w.projects).await;
        assert!(w.sees(next, w.docs).await);
    }
}

/// Card PUBLISH-2 (Kimi, third review, 3): the whole trash passes right after the first read of the app,
/// before anything else of the request ran. A publish, a publish of the live version again, a rollback, a
/// restored version and a deploy all give nothing: nobody asked for them after the restore.
#[tokio::test]
async fn a_trash_right_after_the_first_read_ends_the_request() {
    use crate::apps::provider::LifecycleHook;
    for way in ["publish", "again", "rollback", "restore", "deploy"] {
        let w = world().await;
        let app = w.app_in(&w.m(), w.projects, "Planner").await;
        let yaml = named_binding("docs", w.docs);
        let first = w.ready(&w.m(), app, &yaml, w.projects).await;
        let first = w.publish(&w.m(), app, first).await;
        let next = w.ready(&w.m(), app, &yaml, w.projects).await;
        let dep = match way {
            "publish" => next,
            "again" => {
                // The live version misses its grant, so publishing it again would give it.
                w.s.apps
                    .binding_hooks()
                    .app_trashed(w.team.id, app)
                    .await
                    .unwrap();
                first
            }
            _ => {
                w.publish(&w.m(), app, next).await;
                first
            }
        };
        let version =
            w.s.apps
                .store()
                .get_deployment(w.team.id, app, first)
                .await
                .unwrap()
                .unwrap()
                .version_id
                .unwrap();
        let pause = database::Pause::arm(&w.s.apps.pause_after_entry);
        let m = w.m();
        let asked = async {
            match way {
                "deploy" => w.deploy(&m, app, &yaml, w.projects).await.map(|d| d.id),
                "restore" => {
                    let r = w.s.apps.restore_version(&m, app, version).await;
                    r.map(|_| Uuid::nil())
                }
                _ => {
                    let req = PublishDeployment::default();
                    let url = "https://ruum.test";
                    let r = w.s.apps.publish_deployment(&m, app, dep, req, url).await;
                    r.map(|_| Uuid::nil())
                }
            }
        };
        let (done, ()) = tokio::join!(asked, async {
            soon("the first read", pause.reached.notified()).await;
            w.s.nodes.trash(&w.m(), app, None).await.unwrap();
            w.s.nodes
                .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
                .await
                .unwrap();
            // The hook of the trash, late or not, ended what was there before.
            w.s.apps
                .binding_hooks()
                .app_trashed(w.team.id, app)
                .await
                .unwrap();
            pause.go.notify_one();
        });
        if way == "deploy" {
            let dep = done.unwrap();
            let d = w.settled(&w.m(), app, dep).await;
            assert_eq!(d.state, DeploymentState::Failed);
            assert!(!w.sees(dep, w.docs).await);
        } else {
            let e = done.unwrap_err();
            assert!(e.to_string().contains("in the trash"), "{way}: {e:?}");
        }
        assert!(!w.sees(app.0, w.docs).await, "{way}");
        assert!(w.s.apps.store().release_runs(10).await.unwrap().is_empty());
    }
}
