//! The role operations on the in-memory services: the active flags in one engine write (also on
//! a rollback), who may grant, the grantee rules, `effective_roles` for each kind of principal,
//! the holders of a role and the cost of a holder page, and an email grant that binds.

use super::*;
use crate::actor::PrincipalRef;
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::store::{Archive, DeploymentSource, DeploymentState, Environment, NewDeployment};
use crate::apps::{AppDeps, CreateApp};
use crate::authz::ConsistencyToken;
use crate::identity::VerifiedLogin;
use crate::ids::VersionId;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::tenants::Tenant;
use crate::{Services, UserId};
use serde_json::json;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const ROLES: &str = r#"{ "runtime": "static", "roles": {
    "member": { "description": "Can use the planner", "default": true },
    "approver": { "description": "Can approve orders" },
    "admin": { "description": "Can grant app roles", "grants_roles": true } } }"#;
const NO_ADMIN: &str = r#"{ "runtime": "static", "roles": {
    "member": { "description": "Can use the planner", "default": true },
    "approver": { "description": "Can approve orders" } } }"#;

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

/// A team of `owner` with `member`, `viewer` (a member with the content role `view`), `guest`
/// (no grant anywhere) and the app `Planner` in `Projects`, live with [`ROLES`].
struct World {
    s: Services,
    authz: Arc<crate::authz::memory::MemoryAuthz>,
    team: Tenant,
    owner: UserId,
    member: UserId,
    viewer: UserId,
    guest: UserId,
    app: NodeId,
}

async fn user(s: &Services, team: &Tenant, owner: UserId, role: MemberRole) -> (UserId, String) {
    let u = s
        .identity
        .upsert_from_login(&login("person"))
        .await
        .unwrap();
    let (_, token) = s
        .tenants
        .invite(&ctx(team.id, owner), u.email.clone(), role, None)
        .await
        .unwrap();
    s.tenants
        .accept_invitation(&Actor::user(u.id), &token)
        .await
        .unwrap();
    (u.id, u.email)
}

async fn world() -> World {
    let (s, h) = Services::in_memory_with_handles();
    let owner = s
        .identity
        .upsert_from_login(&login("owner"))
        .await
        .unwrap()
        .id;
    let team = s
        .tenants
        .create_team(&Actor::user(owner), "Garden Club".into())
        .await
        .unwrap();
    let (member, _) = user(&s, &team, owner, MemberRole::Member).await;
    let (viewer, _) = user(&s, &team, owner, MemberRole::Member).await;
    s.tenants
        .update_member(
            &ctx(team.id, owner),
            viewer,
            MemberRole::Member,
            Some(Role::View),
        )
        .await
        .unwrap();
    let (guest, _) = user(&s, &team, owner, MemberRole::Guest).await;
    let o = ctx(team.id, owner);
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
    let app = s
        .apps
        .create(
            &ctx(team.id, member),
            CreateApp {
                reuse_retired_address: false,
                parent_id: folder,
                name: "Planner".into(),
                settings: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    let w = World {
        s,
        authz: h.authz,
        team,
        owner,
        member,
        viewer,
        guest,
        app,
    };
    w.release(ROLES).await;
    w
}

impl World {
    fn c(&self, u: UserId) -> Context {
        ctx(self.team.id, u)
    }

    /// A new live release with `manifest` (through the store, as a publish records it), then
    /// the live-release hook.
    async fn release(&self, manifest: &str) {
        self.s
            .apps
            .store()
            .insert_deployment(
                &self.c(self.member),
                NewDeployment {
                    image_digest: None,
                    id: Uuid::now_v7(),
                    app_node_id: self.app,
                    environment: Environment::Live,
                    state: DeploymentState::Live,
                    short_id: crate::apps::slugs::short_id(),
                    label: None,
                    draft: None,
                    source: DeploymentSource {
                        kind: "file".into(),
                        node_id: Some(NodeId::new()),
                        version_id: Some(VersionId::new()),
                        files: None,
                    },
                    archive: Archive {
                        content_hash: [1; 32],
                        size: 3,
                        chunks: vec![1],
                    },
                    manifest: Some(serde_json::from_str(manifest).unwrap()),
                    stages: json!([]),
                    migrations: json!([]),
                    published_from: None,
                    expires_at: None,
                    new_chunks: Vec::new(),
                },
            )
            .await
            .unwrap();
        self.s
            .apps
            .sync_active_roles(self.team.id, self.app)
            .await
            .unwrap();
    }

    async fn grant(&self, by: &Context, role: &str, to: UserId) -> Result<Written<RoleGrant>> {
        self.s
            .apps
            .add_app_role_grant(
                by,
                self.app,
                AddRoleGrant {
                    role: role.into(),
                    grantee: Grantee::User { id: to },
                    notify: false,
                },
            )
            .await
    }

    async fn agent(&self, user: UserId, max_role: Role) -> Context {
        let agent = self
            .s
            .agents
            .register(
                &self.c(user),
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
                on_behalf_of: Some(user),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    async fn roles_of(&self, u: Option<UserId>) -> Vec<String> {
        self.s
            .apps
            .effective_roles(self.team.id, self.app, u)
            .await
            .unwrap()
    }
}

fn code(r: Result<impl std::fmt::Debug>) -> (u16, String) {
    match r {
        Ok(v) => panic!("expected a refusal, got {v:?}"),
        Err(e) => (e.http_status(), e.to_api().code.as_str().to_string()),
    }
}

// ------------------------------------------------------------------ the engine write

/// An engine that records every write of an inner engine.
struct Recording {
    inner: Arc<dyn Authz>,
    writes: Mutex<Vec<Vec<RelationshipUpdate>>>,
}

#[async_trait]
impl Authz for Recording {
    async fn check(
        &self,
        s: &SubjectRef,
        p: &str,
        o: &ObjectRef,
        t: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        self.inner.check(s, p, o, t).await
    }
    async fn check_bulk(&self, s: &SubjectRef, p: &str, o: &[ObjectRef]) -> Result<Vec<bool>> {
        self.inner.check_bulk(s, p, o).await
    }
    async fn write(&self, u: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
        self.writes.lock().unwrap().push(u.clone());
        self.inner.write(u).await
    }
    async fn read(&self, o: &ObjectRef) -> Result<Vec<Relationship>> {
        self.inner.read(o).await
    }
    async fn find(
        &self,
        object_type: &str,
        object_id: Option<&str>,
        relation: &str,
        subject: &SubjectRef,
        limit: u32,
    ) -> Result<Vec<Relationship>> {
        self.inner
            .find(object_type, object_id, relation, subject, limit)
            .await
    }
}

fn touches(w: &[RelationshipUpdate], r: &Relationship) -> bool {
    w.contains(&RelationshipUpdate::Touch(r.clone()))
}

fn deletes(w: &[RelationshipUpdate], r: &Relationship) -> bool {
    w.contains(&RelationshipUpdate::Delete(r.clone()))
}

/// Each live change is one engine write with both tuples of every active role, and the
/// deletes of the roles that left; a rollback writes them again in one write.
#[tokio::test]
async fn active_flags_are_one_write_also_on_rollback() {
    let w = world().await;
    let rec = Arc::new(Recording {
        inner: w.authz.clone(),
        writes: Mutex::new(Vec::new()),
    });
    let hook = ActiveRoles::new(rec.clone(), w.s.apps.roles().clone());
    let rec = |_: &ActiveRoles| rec.writes.lock().unwrap().clone();
    let no_admin: Value = serde_json::from_str(NO_ADMIN).unwrap();
    let roles: Value = serde_json::from_str(ROLES).unwrap();
    hook.sync(w.team.id, w.app, None, Some(&no_admin))
        .await
        .unwrap();
    let writes = rec(&hook);
    assert_eq!(writes.len(), 1, "one engine write per live change");
    let first = &writes[0];
    for r in ["member", "approver"] {
        assert!(touches(first, &active_tuple(w.app, r)), "{r} active");
        assert!(
            touches(first, &active_role_tuple(w.app, r)),
            "{r} active_role"
        );
    }
    assert!(deletes(first, &active_tuple(w.app, "admin")));
    assert!(deletes(first, &active_role_tuple(w.app, "admin")));
    assert!(deletes(first, &granter_tuple(w.app, "member", "admin")));
    hook.sync(w.team.id, w.app, None, Some(&roles))
        .await
        .unwrap();
    let writes = rec(&hook);
    assert_eq!(writes.len(), 2, "the rollback is one write too");
    let back = &writes[1];
    assert!(touches(back, &active_tuple(w.app, "admin")));
    assert!(touches(back, &active_role_tuple(w.app, "admin")));
    assert!(touches(back, &granter_tuple(w.app, "approver", "admin")));
    hook.sync(w.team.id, w.app, None, None).await.unwrap();
    let writes = rec(&hook);
    let none = &writes[2];
    for r in ["member", "approver", "admin"] {
        assert!(deletes(none, &active_tuple(w.app, r)));
        assert!(deletes(none, &active_role_tuple(w.app, r)));
    }
}

/// The pure part: unchanged roles are touched again, the granter moves with `grants_roles`.
#[test]
fn active_updates_follow_the_manifest() {
    let app = NodeId::new();
    let now = ActiveState {
        active: ["admin", "member"].iter().map(|s| s.to_string()).collect(),
        granters: [("member", "admin"), ("admin", "admin")]
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
    };
    let after = manifest_roles(&json!({ "roles": {
        "member": { "description": "m", "grants_roles": true } } }));
    let u = active_updates(app, &now, &after);
    assert!(touches(&u, &active_tuple(app, "member")));
    assert!(touches(&u, &granter_tuple(app, "member", "member")));
    assert!(deletes(&u, &active_tuple(app, "admin")));
    assert!(deletes(&u, &granter_tuple(app, "member", "admin")));
    assert!(deletes(&u, &granter_tuple(app, "admin", "admin")));
    assert!(
        !u.iter()
            .any(|x| matches!(x, RelationshipUpdate::Delete(r) if r.relation == "app"))
    );
}

// ------------------------------------------------------------------ who may grant

#[tokio::test]
async fn share_holders_and_grants_roles_holders_grant() {
    let w = world().await;
    // The member made the app (manage on it): share.
    let g = w.grant(&w.c(w.member), "admin", w.guest).await.unwrap();
    assert_eq!(g.value.granted_by, w.c(w.member).actor);
    // The guest has no grant on any node; admin (grants_roles) lets it grant any role.
    let a = w.grant(&w.c(w.guest), "approver", w.viewer).await.unwrap();
    // The viewer (view, no share, holds approver) may not.
    assert_eq!(
        code(w.grant(&w.c(w.viewer), "approver", w.owner).await),
        (403, "permission_denied".into())
    );
    assert_eq!(
        code(
            w.s.apps
                .remove_app_role_grant(&w.c(w.viewer), w.app, a.value.id)
                .await
        ),
        (403, "permission_denied".into())
    );
    // A role outside the live manifest: 422 also for a share holder.
    assert_eq!(
        code(w.grant(&w.c(w.member), "auditor", w.guest).await),
        (422, "validation_failed".into())
    );
    w.s.apps
        .remove_app_role_grant(&w.c(w.guest), w.app, a.value.id)
        .await
        .unwrap();
    w.s.apps
        .remove_app_role_grant(&w.c(w.member), w.app, g.value.id)
        .await
        .unwrap();
    // Without its admin grant the guest cannot see the app: 404.
    assert_eq!(
        code(w.grant(&w.c(w.guest), "approver", w.viewer).await).0,
        404
    );
}

/// `app_role#grant` is `share`, not `edit`: an editor of the app without `share` (the node
/// setting `editors_can_share` is false) cannot change grants.
#[tokio::test]
async fn an_editor_without_share_cannot_grant() {
    let w = world().await;
    let (editor, _) = user(&w.s, &w.team, w.owner, MemberRole::Member).await;
    w.s.tenants
        .update_member(&w.c(w.owner), editor, MemberRole::Member, Some(Role::Edit))
        .await
        .unwrap();
    let g = w.grant(&w.c(editor), "approver", w.guest).await.unwrap();
    w.s.sharing
        .update_node_sharing(&w.c(w.owner), w.app, Some(false), None)
        .await
        .unwrap();
    assert_eq!(
        code(w.grant(&w.c(editor), "approver", w.viewer).await),
        (403, "permission_denied".into())
    );
    assert_eq!(
        code(
            w.s.apps
                .remove_app_role_grant(&w.c(editor), w.app, g.value.id)
                .await
        ),
        (403, "permission_denied".into())
    );
    let left =
        w.s.apps
            .list_app_role_grants(&w.c(w.member), w.app, None, PageRequest::default())
            .await
            .unwrap();
    assert_eq!(left.items.len(), 1, "a refusal changes nothing");
}

#[tokio::test]
async fn a_removed_role_keeps_its_grants_and_gives_nothing() {
    let w = world().await;
    w.grant(&w.c(w.member), "admin", w.guest).await.unwrap();
    assert_eq!(w.roles_of(Some(w.guest)).await, ["admin"]);
    w.release(NO_ADMIN).await;
    let list =
        w.s.apps
            .list_app_roles(&w.c(w.member), w.app)
            .await
            .unwrap();
    let admin = list.iter().find(|r| r.name == "admin").unwrap();
    assert!(!admin.active && admin.holders == 1 && !admin.grants_roles);
    assert_eq!(
        admin.description, "Can grant app roles",
        "from the older release"
    );
    // Neither grant nor use.
    assert_eq!(
        code(w.grant(&w.c(w.guest), "approver", w.viewer).await).0,
        404
    );
    assert_eq!(
        code(w.grant(&w.c(w.member), "admin", w.viewer).await),
        (422, "validation_failed".into())
    );
    assert!(w.roles_of(Some(w.guest)).await.is_empty());
    let subject = SubjectRef::user(w.guest);
    assert!(
        !w.s.authz
            .check(&subject, "use", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    // The grant gives no `has` in the graph either (so no `app_role#grant`, no token role).
    assert!(
        !w.s.authz
            .check(&subject, "has", &role_object(w.app, "admin"), None)
            .await
            .unwrap()
    );
    // A rollback makes it active again with the same grant.
    w.release(ROLES).await;
    assert_eq!(w.roles_of(Some(w.guest)).await, ["admin"]);
    assert!(
        w.s.authz
            .check(&subject, "use", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    w.grant(&w.c(w.guest), "approver", w.viewer).await.unwrap();
}

#[tokio::test]
async fn agents_grant_with_their_users_right_and_scope() {
    let w = world().await;
    let narrow = w.agent(w.member, Role::View).await;
    assert_eq!(
        code(w.grant(&narrow, "approver", w.guest).await),
        (403, "permission_denied".into())
    );
    let wide = w.agent(w.member, Role::Manage).await;
    let g = w.grant(&wide, "approver", w.guest).await.unwrap();
    assert_eq!(g.value.granted_by, wide.actor);
    // An agent of a grants_roles holder grants only within its scope.
    w.grant(&w.c(w.member), "admin", w.viewer).await.unwrap();
    let viewer_view = w.agent(w.viewer, Role::View).await;
    assert_eq!(
        code(w.grant(&viewer_view, "approver", w.owner).await).0,
        403
    );
    let viewer_manage = w.agent(w.viewer, Role::Manage).await;
    w.grant(&viewer_manage, "approver", w.owner).await.unwrap();
}

#[tokio::test]
async fn grantees_follow_add_grant() {
    let w = world().await;
    let m = w.c(w.member);
    let stranger = UserId::new();
    assert_eq!(code(w.grant(&m, "approver", stranger).await).0, 404);
    let everyone =
        w.s.apps
            .add_app_role_grant(
                &m,
                w.app,
                AddRoleGrant {
                    role: "approver".into(),
                    grantee: Grantee::TenantMembers,
                    notify: false,
                },
            )
            .await
            .unwrap();
    assert_eq!(everyone.value.grantee, Grantee::TenantMembers);
    assert_eq!(w.roles_of(Some(w.owner)).await, ["approver"]);
    assert!(
        w.roles_of(Some(w.guest)).await.is_empty(),
        "guests are not tenant#member"
    );
    w.grant(&m, "approver", w.guest).await.unwrap();
    assert_eq!(code(w.grant(&m, "approver", w.guest).await).0, 409);
}

// ------------------------------------------------------------------ effective roles

#[tokio::test]
async fn effective_roles_of_each_kind_of_principal() {
    let w = world().await;
    let m = w.c(w.member);
    // Viewers without an explicit role get the default role.
    assert_eq!(w.roles_of(Some(w.viewer)).await, ["member"]);
    assert_eq!(w.roles_of(Some(w.owner)).await, ["member"]);
    // An explicit role replaces the default one.
    w.grant(&m, "approver", w.viewer).await.unwrap();
    assert_eq!(w.roles_of(Some(w.viewer)).await, ["approver"]);
    // An app role alone, without view: that role only.
    w.grant(&m, "approver", w.guest).await.unwrap();
    assert_eq!(w.roles_of(Some(w.guest)).await, ["approver"]);
    // Nobody: no view, no role.
    assert!(w.roles_of(Some(UserId::new())).await.is_empty());
    // Anonymous visitors and partners.
    assert!(w.roles_of(None).await.is_empty());
}

// ------------------------------------------------------------------ member removal

/// `use` of the app for `u` in the graph.
async fn uses(w: &World, u: UserId) -> bool {
    w.s.authz
        .check(&SubjectRef::user(u), "use", &ObjectRef::node(w.app), None)
        .await
        .unwrap()
}

/// A member who is removed and a guest who leaves keep no app role grant, no `holder` tuple
/// and no `use` of the app; the member's agent can no longer use the member's `grants_roles`
/// role; the grants of others stay (backlog S-43; the mutation
/// `apps-roles-member-removal-keeps-grants` skips the delete).
#[tokio::test]
async fn a_removed_member_keeps_no_app_role() {
    let w = world().await;
    let m = w.c(w.member);
    w.grant(&m, "admin", w.viewer).await.unwrap();
    w.grant(&m, "approver", w.viewer).await.unwrap();
    w.grant(&m, "approver", w.guest).await.unwrap();
    w.grant(&m, "approver", w.owner).await.unwrap();
    let agent = w.agent(w.viewer, Role::Manage).await;
    assert!(
        uses(&w, w.guest).await,
        "the guest uses the app through approver"
    );
    assert_eq!(w.roles_of(Some(w.viewer)).await, ["admin", "approver"]);
    // The agent of the viewer grants through the viewer's admin role.
    let by_agent = w.grant(&agent, "approver", w.member).await.unwrap();

    w.s.tenants
        .remove_member(&w.c(w.owner), w.viewer)
        .await
        .unwrap();
    w.s.tenants
        .remove_member(&w.c(w.guest), w.guest)
        .await
        .unwrap();

    for gone in [w.viewer, w.guest] {
        assert!(
            w.roles_of(Some(gone)).await.is_empty(),
            "{gone} has no role"
        );
        assert!(!uses(&w, gone).await, "{gone} has no use");
        for r in ["approver", "admin"] {
            assert!(
                !w.s.authz
                    .check(&SubjectRef::user(gone), "has", &role_object(w.app, r), None)
                    .await
                    .unwrap(),
                "{gone} holds {r}"
            );
        }
    }
    let left: Vec<Grantee> =
        w.s.apps
            .list_app_role_grants(&m, w.app, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|g| g.grantee)
            .collect();
    assert_eq!(
        left,
        [
            Grantee::User { id: w.owner },
            Grantee::User { id: w.member }
        ],
        "only the grants to the people who stay are left"
    );
    assert!(
        role_tuples(&w).await.iter().all(|r| r.relation != "holder"
            || (r.subject.object.object_id != w.viewer.to_string()
                && r.subject.object.object_id != w.guest.to_string())),
        "no holder tuple of a person who left"
    );
    // The agent of the removed viewer grants nothing more.
    assert!(w.grant(&agent, "approver", w.owner).await.is_err());
    assert_eq!(by_agent.value.grantee, Grantee::User { id: w.member });
    assert_eq!(w.roles_of(Some(w.owner)).await, ["approver"]);
    assert!(uses(&w, w.owner).await);
}

// ------------------------------------------------------------------ holders and their cost

/// An engine that counts its calls.
struct Counting {
    inner: Arc<dyn Authz>,
    calls: AtomicUsize,
}

#[async_trait]
impl Authz for Counting {
    async fn check(
        &self,
        s: &SubjectRef,
        p: &str,
        o: &ObjectRef,
        t: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.check(s, p, o, t).await
    }
    async fn check_bulk(&self, s: &SubjectRef, p: &str, o: &[ObjectRef]) -> Result<Vec<bool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.check_bulk(s, p, o).await
    }
    async fn write(&self, u: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.write(u).await
    }
    async fn read(&self, o: &ObjectRef) -> Result<Vec<Relationship>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.read(o).await
    }
    async fn find(
        &self,
        object_type: &str,
        object_id: Option<&str>,
        relation: &str,
        subject: &SubjectRef,
        limit: u32,
    ) -> Result<Vec<Relationship>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner
            .find(object_type, object_id, relation, subject, limit)
            .await
    }
}

/// A role store that counts its calls.
struct CountingRoles {
    inner: Arc<dyn RoleStore>,
    calls: AtomicUsize,
}

#[async_trait]
impl RoleStore for CountingRoles {
    async fn add(&self, c: &Context, a: &dyn Authz, g: NewRoleGrant) -> Result<Written<RoleGrant>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.add(c, a, g).await
    }
    async fn add_checked(
        &self,
        c: &Context,
        a: &dyn Authz,
        g: NewRoleGrant,
    ) -> Result<Written<RoleGrant>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.add_checked(c, a, g).await
    }
    async fn get(&self, t: TenantId, app: NodeId, id: Uuid) -> Result<Option<RoleGrant>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.get(t, app, id).await
    }
    async fn remove(
        &self,
        c: &Context,
        a: &dyn Authz,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<Written<RoleGrant>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.remove(c, a, app, id).await
    }
    async fn list(
        &self,
        t: TenantId,
        app: NodeId,
        role: Option<&str>,
        page: PageRequest,
    ) -> Result<Page<RoleGrant>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.list(t, app, role, page).await
    }
    async fn counts(&self, t: TenantId, app: NodeId) -> Result<BTreeMap<String, u32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.counts(t, app).await
    }
    async fn bind_email(&self, c: &Context, a: &dyn Authz, e: &str, u: UserId) -> Result<usize> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.bind_email(c, a, e, u).await
    }
    async fn remove_user(&self, c: &Context, a: &dyn Authz, u: UserId) -> Result<usize> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.remove_user(c, a, u).await
    }
    async fn remove_app(
        &self,
        t: TenantId,
        a: &dyn Authz,
        app: NodeId,
        also: Vec<RelationshipUpdate>,
    ) -> Result<usize> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.remove_app(t, a, app, also).await
    }
}

/// The calls of one holder page of `role` with `limit`: (engine calls, role store calls,
/// holders on the page).
async fn page_cost(w: &World, role: &str, limit: u32) -> (usize, usize, usize) {
    let counting = Arc::new(Counting {
        inner: w.s.authz.clone(),
        calls: AtomicUsize::new(0),
    });
    let roles = Arc::new(CountingRoles {
        inner: w.s.apps.roles().clone(),
        calls: AtomicUsize::new(0),
    });
    let deps = AppDeps {
        authz: counting.clone(),
        roles: roles.clone(),
        ..w.s.apps.deps().clone()
    };
    let svc = AppService::new(deps);
    let page = svc
        .role_holders(
            &w.c(w.owner),
            w.app,
            role,
            PageRequest {
                cursor: None,
                limit: Some(limit),
            },
        )
        .await
        .unwrap();
    (
        counting.calls.load(Ordering::SeqCst),
        roles.calls.load(Ordering::SeqCst),
        page.items.len(),
    )
}

#[tokio::test]
async fn holders_page_and_the_default_role_costs_one_page() {
    let w = world().await;
    let m = w.c(w.member);
    w.grant(&m, "approver", w.viewer).await.unwrap();
    w.grant(&m, "approver", w.guest).await.unwrap();
    // Explicit role: the grants, paged.
    let first =
        w.s.apps
            .role_holders(
                &w.c(w.owner),
                w.app,
                "approver",
                PageRequest {
                    cursor: None,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
    assert_eq!(first.items, [Holder::User(w.viewer)]);
    let second =
        w.s.apps
            .role_holders(
                &w.c(w.owner),
                w.app,
                "approver",
                PageRequest {
                    cursor: first.next_cursor.clone(),
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
    assert_eq!(second.items, [Holder::User(w.guest)]);
    assert!(second.next_cursor.is_none());
    // The default role: viewers without an explicit role (owner and member), never the
    // approvers, never the guest (no view).
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let p =
            w.s.apps
                .role_holders(
                    &w.c(w.owner),
                    w.app,
                    "member",
                    PageRequest {
                        cursor,
                        limit: Some(2),
                    },
                )
                .await
                .unwrap();
        all.extend(p.items);
        match p.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    all.sort_by_key(|h| format!("{h:?}"));
    let mut want = vec![Holder::User(w.owner), Holder::User(w.member)];
    want.sort_by_key(|h| format!("{h:?}"));
    assert_eq!(all, want);
    assert_eq!(
        code(
            w.s.apps
                .role_holders(&w.c(w.owner), w.app, "auditor", PageRequest::default())
                .await
        )
        .0,
        404
    );
    // The cost of one page does not grow with the viewers beyond the page.
    let small = page_cost(&w, "member", 5).await;
    for _ in 0..20 {
        user(&w.s, &w.team, w.owner, MemberRole::Member).await;
    }
    let large = page_cost(&w, "member", 5).await;
    assert!(
        (1..=5).contains(&large.2),
        "one page of viewers: {}",
        large.2
    );
    assert!(
        large.0 <= 2 * 5 + 2,
        "engine calls of one page: {}",
        large.0
    );
    assert!(
        large.1 == 1 && small.1 == 1,
        "the first page of the default role reads one page of its own grants (none here)"
    );
    assert!(large.0 >= small.0);
    for _ in 0..40 {
        user(&w.s, &w.team, w.owner, MemberRole::Member).await;
    }
    assert_eq!(page_cost(&w, "member", 5).await.0, large.0);
    let explicit = page_cost(&w, "approver", 5).await;
    assert!(
        explicit.0 == 0 && explicit.1 == 1,
        "explicit roles: one list call {explicit:?}"
    );
}

// ------------------------------------------------------------------ email grants

#[tokio::test]
async fn an_email_grant_binds_at_sign_in() {
    let w = world().await;
    let fern =
        w.s.identity
            .upsert_from_login(&login("fern"))
            .await
            .unwrap();
    let g =
        w.s.apps
            .add_app_role_grant(
                &w.c(w.member),
                w.app,
                AddRoleGrant {
                    role: "approver".into(),
                    grantee: Grantee::Email {
                        email: fern.email.clone(),
                    },
                    notify: false,
                },
            )
            .await
            .unwrap();
    assert!(
        matches!(&g.value.grantee, Grantee::Email { .. }),
        "fern is not in the tenant: an email grant"
    );
    assert!(w.roles_of(Some(fern.id)).await.is_empty());
    let n =
        w.s.apps
            .roles()
            .bind_email(&w.c(fern.id), &*w.s.authz, &fern.email, fern.id)
            .await
            .unwrap();
    assert_eq!(n, 1);
    assert_eq!(w.roles_of(Some(fern.id)).await, ["approver"]);
}

/// The services register the hook: a publish (here: the hook called as the publish calls it)
/// changes the active flags.
#[tokio::test]
async fn the_services_register_the_live_release_hook() {
    let w = world().await;
    w.grant(&w.c(w.member), "admin", w.guest).await.unwrap();
    let hooks = w.s.apps.live_hooks();
    assert_eq!(hooks.len(), 1);
    let roles: Value = serde_json::from_str(ROLES).unwrap();
    let no_admin: Value = serde_json::from_str(NO_ADMIN).unwrap();
    hooks[0]
        .live_changed(
            w.team.id,
            w.app,
            Some(&roles),
            &no_admin,
            &w.c(w.member).actor,
        )
        .await
        .unwrap();
    let subject = SubjectRef::user(w.guest);
    assert!(
        !w.s.authz
            .check(&subject, "has", &role_object(w.app, "admin"), None)
            .await
            .unwrap()
    );
    hooks[0]
        .live_changed(
            w.team.id,
            w.app,
            Some(&no_admin),
            &roles,
            &w.c(w.member).actor,
        )
        .await
        .unwrap();
    assert!(
        w.s.authz
            .check(&subject, "has", &role_object(w.app, "admin"), None)
            .await
            .unwrap()
    );
}

// ------------------------------------------------------------------ review fixes

/// An engine whose reads see nothing (a stale read on another server) and that records its
/// writes.
struct Blind {
    inner: Arc<dyn Authz>,
    writes: Mutex<Vec<Vec<RelationshipUpdate>>>,
}

#[async_trait]
impl Authz for Blind {
    async fn check(
        &self,
        s: &SubjectRef,
        p: &str,
        o: &ObjectRef,
        t: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        self.inner.check(s, p, o, t).await
    }
    async fn check_bulk(&self, s: &SubjectRef, p: &str, o: &[ObjectRef]) -> Result<Vec<bool>> {
        self.inner.check_bulk(s, p, o).await
    }
    async fn write(&self, u: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
        self.writes.lock().unwrap().push(u.clone());
        self.inner.write(u).await
    }
    async fn read(&self, _: &ObjectRef) -> Result<Vec<Relationship>> {
        Ok(Vec::new())
    }
    async fn find(
        &self,
        object_type: &str,
        object_id: Option<&str>,
        relation: &str,
        subject: &SubjectRef,
        limit: u32,
    ) -> Result<Vec<Relationship>> {
        self.inner
            .find(object_type, object_id, relation, subject, limit)
            .await
    }
}

/// A stale graph read does not keep a removed role active: the roles of `before` and of the
/// grant rows are switched off too, in the one write, with no update named twice.
#[tokio::test]
async fn a_stale_read_still_switches_off_the_roles_that_left() {
    let w = world().await;
    w.grant(&w.c(w.member), "admin", w.guest).await.unwrap();
    let blind = Arc::new(Blind {
        inner: w.authz.clone(),
        writes: Mutex::new(Vec::new()),
    });
    let hook = ActiveRoles::new(blind.clone(), w.s.apps.roles().clone());
    let roles: Value = serde_json::from_str(ROLES).unwrap();
    let no_admin: Value = serde_json::from_str(NO_ADMIN).unwrap();
    super::super::deployments::LiveReleaseHook::live_changed(
        &hook,
        w.team.id,
        w.app,
        Some(&roles),
        &no_admin,
        &w.c(w.member).actor,
    )
    .await
    .unwrap();
    let writes = blind.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 1, "one engine write");
    let one = &writes[0];
    assert!(deletes(one, &active_tuple(w.app, "admin")));
    assert!(deletes(one, &active_role_tuple(w.app, "admin")));
    assert!(deletes(one, &granter_tuple(w.app, "member", "admin")));
    assert!(deletes(one, &granter_tuple(w.app, "approver", "admin")));
    for (i, u) in one.iter().enumerate() {
        assert!(!one[i + 1..].contains(u), "{u:?} is named twice");
    }
    let subject = SubjectRef::user(w.guest);
    assert!(
        !w.authz
            .check(&subject, "has", &role_object(w.app, "admin"), None)
            .await
            .unwrap(),
        "the removed role gives nothing"
    );
    // Without `before` (a repair), the grant rows still name the role.
    hook.sync(w.team.id, w.app, None, Some(&roles))
        .await
        .unwrap();
    hook.sync(w.team.id, w.app, None, Some(&no_admin))
        .await
        .unwrap();
    let writes = blind.writes.lock().unwrap().clone();
    assert!(deletes(&writes[2], &active_tuple(w.app, "admin")));
}

/// An explicit grant of the default role is listed among its holders (it gives `use` and the
/// role on its own); the implicit holders follow, without repeats.
#[tokio::test]
async fn explicit_grants_of_the_default_role_are_holders() {
    let w = world().await;
    let m = w.c(w.member);
    w.grant(&m, "member", w.guest).await.unwrap();
    w.grant(&m, "member", w.viewer).await.unwrap();
    assert_eq!(w.roles_of(Some(w.guest)).await, ["member"]);
    let walk = |limit: u32| {
        let w = &w;
        async move {
            let mut all = Vec::new();
            let mut cursor = None;
            loop {
                let p =
                    w.s.apps
                        .role_holders(
                            &w.c(w.owner),
                            w.app,
                            "member",
                            PageRequest {
                                cursor,
                                limit: Some(limit),
                            },
                        )
                        .await
                        .unwrap();
                all.extend(p.items);
                match p.next_cursor {
                    Some(c) => cursor = Some(c),
                    None => break,
                }
            }
            all
        }
    };
    for limit in [1, 2, 50] {
        let mut all = walk(limit).await;
        all.sort_by_key(|h| format!("{h:?}"));
        let mut want = vec![
            Holder::User(w.guest),
            Holder::User(w.viewer),
            Holder::User(w.owner),
            Holder::User(w.member),
        ];
        want.sort_by_key(|h| format!("{h:?}"));
        assert_eq!(all, want, "limit {limit}");
    }
    // A `tenant_members` grant of the default role is everybody, never the member list.
    w.s.apps
        .add_app_role_grant(
            &m,
            w.app,
            AddRoleGrant {
                role: "member".into(),
                grantee: Grantee::TenantMembers,
                notify: false,
            },
        )
        .await
        .unwrap();
    let mut all = walk(50).await;
    all.sort_by_key(|h| format!("{h:?}"));
    let mut want = vec![
        Holder::User(w.guest),
        Holder::User(w.viewer),
        Holder::Everyone,
    ];
    want.sort_by_key(|h| format!("{h:?}"));
    assert_eq!(all, want);
    // A cursor of an explicit role is not one of the default role's members.
    let bad = holder_cursor("m", "");
    assert_eq!(
        code(
            w.s.apps
                .role_holders(
                    &w.c(w.owner),
                    w.app,
                    "approver",
                    PageRequest {
                        cursor: Some(bad),
                        limit: None,
                    },
                )
                .await
        )
        .0,
        400
    );
}

/// While the tenant does not allow guests, an email that resolves to a guest is refused as
/// the guest's user ID is: for a person and for their agent.
#[tokio::test]
async fn an_email_of_a_guest_is_refused_while_guests_are_off() {
    let w = world().await;
    let (_, guest_email) = user(&w.s, &w.team, w.owner, MemberRole::Guest).await;
    w.s.tenants
        .update(
            &w.c(w.owner),
            None,
            Some(crate::tenants::TenantPolicyChange {
                allow_guests: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    let by_email = |c: Context| {
        let w = &w;
        let email = guest_email.clone();
        async move {
            w.s.apps
                .add_app_role_grant(
                    &c,
                    w.app,
                    AddRoleGrant {
                        role: "approver".into(),
                        grantee: Grantee::Email { email },
                        notify: false,
                    },
                )
                .await
        }
    };
    assert_eq!(code(by_email(w.c(w.member)).await).0, 403);
    let agent = w.agent(w.member, Role::Manage).await;
    assert_eq!(code(by_email(agent.clone()).await).0, 403);
    assert_eq!(
        code(w.grant(&w.c(w.member), "approver", w.guest).await).0,
        403
    );
    assert_eq!(code(w.grant(&agent, "approver", w.guest).await).0, 403);
    // Two layers say so, each by itself: the service before anything else, and the store under its
    // lock, for a policy that changes in between (card PEOPLE, integration of run 48).
    let c = w.c(w.member);
    let email = Grantee::Email {
        email: guest_email.clone(),
    };
    assert_eq!(code(w.s.apps.checked_grantee(&c, email).await).0, 403);
    let direct = NewRoleGrant {
        id: Uuid::now_v7(),
        app_id: w.app,
        role: "approver".into(),
        grantee: Grantee::User { id: w.guest },
    };
    let direct = w.s.apps.roles().add_checked(&c, &*w.s.authz, direct);
    assert_eq!(code(direct.await).0, 403);
    assert!(
        w.s.apps
            .roles()
            .counts(w.team.id, w.app)
            .await
            .unwrap()
            .is_empty(),
        "nothing was granted"
    );
    // A member's email still becomes a user grant.
    let (fern, fern_email) = user(&w.s, &w.team, w.owner, MemberRole::Member).await;
    let g =
        w.s.apps
            .add_app_role_grant(
                &w.c(w.member),
                w.app,
                AddRoleGrant {
                    role: "approver".into(),
                    grantee: Grantee::Email { email: fern_email },
                    notify: false,
                },
            )
            .await
            .unwrap();
    assert_eq!(g.value.grantee, Grantee::User { id: fern });
}

/// Every relation of the role objects of `app` and the node's `active_role` tuples.
async fn role_tuples(w: &World) -> Vec<Relationship> {
    let mut out = Vec::new();
    for r in ["member", "approver", "admin"] {
        out.extend(w.authz.read(&role_object(w.app, r)).await.unwrap());
    }
    out.extend(
        w.authz
            .read(&ObjectRef::node(w.app))
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.relation == "active_role"),
    );
    out
}

/// The purge of an app with a user grant, a `tenant_members` grant and an email grant succeeds
/// and leaves no grant row and no tuple of its roles.
#[tokio::test]
async fn the_purge_of_an_app_deletes_its_role_grants_and_tuples() {
    let w = world().await;
    let m = w.c(w.member);
    w.grant(&m, "approver", w.guest).await.unwrap();
    for grantee in [
        Grantee::TenantMembers,
        Grantee::Email {
            email: "fern@example.test".into(),
        },
    ] {
        w.s.apps
            .add_app_role_grant(
                &m,
                w.app,
                AddRoleGrant {
                    role: "admin".into(),
                    grantee,
                    notify: false,
                },
            )
            .await
            .unwrap();
    }
    assert!(!role_tuples(&w).await.is_empty());
    let o = w.c(w.owner);
    w.s.nodes.trash(&o, w.app, None).await.unwrap();
    w.s.nodes.purge(&o, w.app).await.unwrap();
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
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .is_none(),
        "the purge finished"
    );
    assert!(
        w.s.apps
            .roles()
            .counts(w.team.id, w.app)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(role_tuples(&w).await, Vec::<Relationship>::new());
}

/// A hook that makes another release live while a publish is under way (the publish that wins
/// the compare-and-set), once.
struct Winner {
    store: Arc<dyn crate::apps::AppStore>,
    ctx: Context,
    manifest: Value,
    fired: Mutex<bool>,
}

#[async_trait]
impl crate::apps::deployments::LiveReleaseHook for Winner {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        if std::mem::replace(&mut *self.fired.lock().unwrap(), true) {
            return Ok(());
        }
        self.store
            .insert_deployment(
                &self.ctx,
                NewDeployment {
                    image_digest: None,
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    environment: Environment::Live,
                    state: DeploymentState::Live,
                    short_id: crate::apps::slugs::short_id(),
                    label: None,
                    draft: None,
                    source: DeploymentSource {
                        kind: "file".into(),
                        node_id: Some(NodeId::new()),
                        version_id: Some(VersionId::new()),
                        files: None,
                    },
                    archive: Archive {
                        content_hash: [2; 32],
                        size: 3,
                        chunks: vec![1],
                    },
                    manifest: Some(self.manifest.clone()),
                    stages: json!([]),
                    migrations: json!([]),
                    published_from: None,
                    expires_at: None,
                    new_chunks: Vec::new(),
                },
            )
            .await
            .map(|_| ())
    }
}

/// Two publishes race: the loser's hook has written the flags of its manifest, then its live
/// switch fails. The service writes the flags of the real live manifest again, so a role that
/// only the loser declares is not active afterwards.
#[tokio::test]
async fn the_loser_of_a_publish_race_leaves_no_role_active() {
    let w = world().await;
    let m = w.c(w.member);
    w.grant(&m, "admin", w.guest).await.unwrap();
    w.release(NO_ADMIN).await;
    let has_admin = || async {
        w.authz
            .check(
                &SubjectRef::user(w.guest),
                "has",
                &role_object(w.app, "admin"),
                None,
            )
            .await
            .unwrap()
    };
    assert!(!has_admin().await);
    // A preview whose manifest declares `admin` again.
    let folder =
        w.s.nodes
            .create(
                &m,
                NewNode {
                    parent_id: w.team.root_node_id,
                    name: "site".into(),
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
    let yaml: &[u8] = b"runtime: static\nroles:\n  member:\n    description: Can use the planner\n    default: true\n  approver:\n    description: Can approve orders\n  admin:\n    description: Can grant app roles\n    grants_roles: true\n";
    for (name, data) in [
        ("app.yaml", yaml),
        ("index.html", b"<!doctype html><h1>Plants</h1>\n".as_slice()),
    ] {
        let node =
            w.s.nodes
                .create(
                    &m,
                    NewNode {
                        parent_id: folder,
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
        w.s.transfers
            .put_content(&m, node, bytes::Bytes::copy_from_slice(data), None, None)
            .await
            .unwrap();
    }
    let preview =
        w.s.apps
            .create_deployment(
                &m,
                w.app,
                crate::apps::deployments::CreateDeployment {
                    source: crate::apps::deployments::SourceRequest {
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
    let mut ready = false;
    for _ in 0..200 {
        let d =
            w.s.apps
                .get_deployment(&m, w.app, preview.id, std::time::Duration::from_millis(200))
                .await
                .unwrap();
        if !d.state.is_moving() {
            assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
            ready = true;
            break;
        }
    }
    assert!(ready, "the preview settled");
    w.s.apps.add_live_hook(Arc::new(Winner {
        store: w.s.apps.store().clone(),
        ctx: m.clone(),
        manifest: serde_json::from_str(NO_ADMIN).unwrap(),
        fired: Mutex::new(false),
    }));
    let lost =
        w.s.apps
            .publish_deployment(
                &m,
                w.app,
                preview.id,
                crate::apps::deployments::PublishDeployment::default(),
                "https://ruum.test",
            )
            .await;
    assert!(lost.is_err(), "the other publish won the switch");
    assert!(
        !has_admin().await,
        "the loser's manifest declared admin, the live one does not"
    );
}

// ------------------------------------------------------------------ public role (PUBROLE-1)

/// Decision 0010 (card PUBROLE-1): on an `access: public` app with platform approval, visitors
/// who are not members (anonymous visitors, signed-in outsiders, unshared guests) get the
/// explicit `public_role` if active, or empty `roles` (never the `default` role). Members keep
/// their normal roles. Removing the role from the live manifest or revoking public approval
/// drops it (fail closed).
#[tokio::test]
async fn effective_roles_public_role_for_anonymous_outsider_and_member() {
    use crate::apps::settings::{Access, SettingsInput};
    use crate::apps::store::ApprovalChange;

    const WITH_VISITOR: &str = r#"{ "runtime": "static", "roles": {
        "member": { "description": "Can use the planner", "default": true },
        "approver": { "description": "Can approve orders" },
        "visitor": { "description": "Can browse the public view" } } }"#;

    let w = world().await;
    w.release(WITH_VISITOR).await;
    let m = w.c(w.member);
    let o = w.c(w.owner);
    w.grant(&m, "approver", w.viewer).await.unwrap();

    // Approve public apps and open the app to everyone, with default `public_role: None`.
    w.s.apps
        .set_tenant_approval(
            w.team.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: None,
                by: "admin".into(),
            },
        )
        .await
        .unwrap();
    w.s.apps
        .update_settings(
            &o,
            w.app,
            SettingsInput {
                access: Some(Access::Public),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    let outsider = UserId::new();

    // No `public_role` set: anonymous, outsider, and unshared guest get `[]` (never `default`).
    assert!(w.roles_of(None).await.is_empty());
    assert!(w.roles_of(Some(outsider)).await.is_empty());
    assert!(w.roles_of(Some(w.guest)).await.is_empty());
    // Members keep their normal roles (default or explicit).
    assert_eq!(w.roles_of(Some(w.owner)).await, ["member"]);
    assert_eq!(w.roles_of(Some(w.viewer)).await, ["approver"]);

    // Set `public_role: "visitor"`.
    w.s.apps
        .update_settings(
            &m,
            w.app,
            SettingsInput {
                public_role: Some(Some("visitor".into())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    // Anonymous, outsider, and unshared guest get exactly `["visitor"]`.
    assert_eq!(w.roles_of(None).await, ["visitor"]);
    assert_eq!(w.roles_of(Some(outsider)).await, ["visitor"]);
    assert_eq!(w.roles_of(Some(w.guest)).await, ["visitor"]);
    // Members still keep their normal roles (NOT `visitor`).
    assert_eq!(w.roles_of(Some(w.owner)).await, ["member"]);
    assert_eq!(w.roles_of(Some(w.viewer)).await, ["approver"]);

    // A new release drops `visitor` from the manifest -> fail closed (`[]`), rollback restores it.
    w.release(ROLES).await;
    assert!(w.roles_of(None).await.is_empty());
    assert!(w.roles_of(Some(outsider)).await.is_empty());
    assert_eq!(w.roles_of(Some(w.owner)).await, ["member"]);

    w.release(WITH_VISITOR).await;
    assert_eq!(w.roles_of(None).await, ["visitor"]);
    assert_eq!(w.roles_of(Some(outsider)).await, ["visitor"]);

    // Revoking public-apps approval stops giving `public_role` (fail closed).
    w.s.apps
        .set_tenant_approval(
            w.team.id,
            ApprovalChange {
                public_apps: Some(false),
                custom_domains: None,
                by: "admin".into(),
            },
        )
        .await
        .unwrap();
    assert!(w.roles_of(None).await.is_empty());
    assert!(w.roles_of(Some(outsider)).await.is_empty());
    assert_eq!(w.roles_of(Some(w.owner)).await, ["member"]);

    // Re-approve, then switch `access` back to `platform`: `public_role` does not apply.
    w.s.apps
        .set_tenant_approval(
            w.team.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: None,
                by: "admin".into(),
            },
        )
        .await
        .unwrap();
    w.s.apps
        .update_settings(
            &o,
            w.app,
            SettingsInput {
                access: Some(Access::Platform),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(w.roles_of(None).await.is_empty());
    assert!(w.roles_of(Some(outsider)).await.is_empty());

    // Even with a `signed_in` `viewer@user:*` tuple in the graph, an outsider never gets `default`.
    w.authz
        .write(vec![RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::node(w.app),
            relation: "viewer".into(),
            subject: SubjectRef::any_user(),
        })])
        .await
        .unwrap();
    assert!(
        w.roles_of(Some(outsider)).await.is_empty(),
        "an outsider on a signed_in publication must not get the default role"
    );
    assert_eq!(w.roles_of(Some(w.owner)).await, ["member"]);

    // Kimi's review finding 1: with `user:*` in the graph, a guest without a share of their own
    // gets no default role, and a guest with a direct share on the app keeps it.
    assert!(
        w.roles_of(Some(w.guest)).await.is_empty(),
        "an unshared guest on a signed_in publication must not get the default role"
    );
    // The holders of the default role agree (Kimi's re-check): not the unshared guest.
    assert!(!default_holders(&w).await.contains(&Holder::User(w.guest)));
    w.authz
        .write(vec![RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::node(w.app),
            relation: "viewer".into(),
            subject: SubjectRef::user(w.guest),
        })])
        .await
        .unwrap();
    assert_eq!(
        w.roles_of(Some(w.guest)).await,
        ["member"],
        "a guest with their own share keeps the default role on a signed_in publication"
    );
    assert!(default_holders(&w).await.contains(&Holder::User(w.guest)));
}

/// Every holder of the default role `member` of the world's app (all pages).
async fn default_holders(w: &World) -> Vec<Holder> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page =
            w.s.apps
                .role_holders(
                    &w.c(w.owner),
                    w.app,
                    "member",
                    PageRequest {
                        cursor,
                        limit: Some(100),
                    },
                )
                .await
                .unwrap();
        all.extend(page.items);
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => return all,
        }
    }
}

/// Kimi's re-reviews of PUBROLE-1, finding 1: a guest whose own access is a member link (to the
/// app's parent folder) gets the same role with or without a `signed_in` publication (`user:*`
/// on the app): the default role, as every person with their own `view`. A guest whose only
/// `view` is the wildcard gets none (`effective_roles_public_role_for_anonymous_outsider_and_member`).
/// The holders of the default role agree.
#[tokio::test]
async fn a_member_link_gives_a_guest_the_same_role_with_or_without_a_signed_in_publication() {
    let w = world().await;
    w.release(ROLES).await;
    let parent = w
        .authz
        .read(&ObjectRef::node(w.app))
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.relation == "parent")
        .expect("the app has a parent folder")
        .subject
        .object;
    let shared =
        w.s.nodes
            .create(
                &w.c(w.owner),
                NewNode {
                    parent_id: w.team.root_node_id,
                    name: "Shared with the guest".into(),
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
    let touch = |object: ObjectRef, relation: &str, subject: SubjectRef| {
        RelationshipUpdate::Touch(Relationship {
            object,
            relation: relation.into(),
            subject,
        })
    };
    let guest = SubjectRef::user(w.guest);
    // No access yet: no role, also with `user:*` on the app.
    assert!(w.roles_of(Some(w.guest)).await.is_empty());
    w.authz
        .write(vec![touch(
            ObjectRef::node(w.app),
            "viewer",
            SubjectRef::any_user(),
        )])
        .await
        .unwrap();
    assert!(
        w.authz
            .check(&guest, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    assert!(
        w.roles_of(Some(w.guest)).await.is_empty(),
        "the wildcard alone is not the guest's own access"
    );
    assert!(!default_holders(&w).await.contains(&Holder::User(w.guest)));

    // The guest's own grant on a folder elsewhere, and a member link from that folder to the
    // app's parent folder (the graph form: `parent#collection@shared`).
    w.authz
        .write(vec![
            touch(ObjectRef::node(shared), "viewer", guest.clone()),
            touch(
                parent.clone(),
                "collection",
                SubjectRef::object(ObjectRef::node(shared)),
            ),
        ])
        .await
        .unwrap();
    assert_eq!(
        w.roles_of(Some(w.guest)).await,
        ["member"],
        "a member link is the guest's own access on a signed_in publication"
    );
    assert!(default_holders(&w).await.contains(&Holder::User(w.guest)));

    // Without the publication the answer is the same.
    w.authz
        .write(vec![RelationshipUpdate::Delete(Relationship {
            object: ObjectRef::node(w.app),
            relation: "viewer".into(),
            subject: SubjectRef::any_user(),
        })])
        .await
        .unwrap();
    assert_eq!(w.roles_of(Some(w.guest)).await, ["member"]);
    assert!(default_holders(&w).await.contains(&Holder::User(w.guest)));
}

/// Backlog P-199: a guest who owns the source folder of a member link (`owner` tuple) gets the
/// default role on a `signed_in` (`user:*`) publication, the same as without the publication.
#[tokio::test]
async fn a_guest_owning_a_member_link_source_gets_default_role_with_wildcard() {
    let w = world().await;
    w.release(ROLES).await;
    let owned = NodeId::new();
    let touch = |object: ObjectRef, relation: &str, subject: SubjectRef| {
        RelationshipUpdate::Touch(Relationship {
            object,
            relation: relation.into(),
            subject,
        })
    };
    w.authz
        .write(vec![
            touch(ObjectRef::node(w.app), "viewer", SubjectRef::any_user()),
            touch(
                ObjectRef::node(w.app),
                "collection",
                SubjectRef::object(ObjectRef::node(owned)),
            ),
            touch(ObjectRef::node(owned), "owner", SubjectRef::user(w.guest)),
        ])
        .await
        .unwrap();
    assert_eq!(w.roles_of(Some(w.guest)).await, ["member"]);
    assert!(default_holders(&w).await.contains(&Holder::User(w.guest)));
}

/// Backlog S-44 (in-memory): an app role given to an email address binds automatically at the
/// person's first verified sign-in (even with no other share), at a later web-session bind check,
/// and when accepting an invitation; never for an unverified email and never while `allow_guests`
/// is off. Each bind writes `member.added` and `email_grants.bound` audit entries.
#[tokio::test]
async fn email_app_role_grant_binds_at_first_sign_in_without_other_shares() {
    let w = world().await;
    let m = w.c(w.member);

    // 1. First sign-in with an unverified email never binds.
    let unverified_email = format!("unverified-{}@example.test", Uuid::now_v7().simple());
    w.s.apps
        .add_app_role_grant(
            &m,
            w.app,
            AddRoleGrant {
                role: "approver".into(),
                grantee: Grantee::Email {
                    email: unverified_email.clone(),
                },
                notify: false,
            },
        )
        .await
        .unwrap();
    let mut unverified_login = login("unverified");
    unverified_login.email = Some(unverified_email.clone());
    unverified_login.email_verified = false;
    let unverified =
        w.s.identity
            .upsert_from_login(&unverified_login)
            .await
            .unwrap();
    assert_eq!(
        w.s.tenants.role_of(w.team.id, unverified.id).await.unwrap(),
        None,
        "an unverified email never becomes a guest"
    );
    assert!(w.roles_of(Some(unverified.id)).await.is_empty());
    assert!(!uses(&w, unverified.id).await);

    // 2. First sign-in with a verified email binds automatically, with no node share at all.
    let first_email = format!("first-{}@example.test", Uuid::now_v7().simple());
    let grant =
        w.s.apps
            .add_app_role_grant(
                &m,
                w.app,
                AddRoleGrant {
                    role: "approver".into(),
                    grantee: Grantee::Email {
                        email: first_email.to_uppercase(),
                    },
                    notify: false,
                },
            )
            .await
            .unwrap();
    let mut first_login = login("first");
    first_login.email = Some(first_email.clone());
    first_login.email_verified = true;
    let newcomer = w.s.identity.upsert_from_login(&first_login).await.unwrap();
    assert_eq!(
        w.s.tenants.role_of(w.team.id, newcomer.id).await.unwrap(),
        Some(MemberRole::Guest)
    );
    assert_eq!(w.roles_of(Some(newcomer.id)).await, ["approver"]);
    assert!(uses(&w, newcomer.id).await);
    let audit =
        w.s.audit
            .list(
                &w.c(w.owner),
                crate::audit::AuditQuery {
                    page: PageRequest {
                        cursor: None,
                        limit: Some(100),
                    },
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .items;
    let target_id = newcomer.id.to_string();
    let added = audit
        .iter()
        .find(|e| e.action == "member.added" && e.target_id.as_deref() == Some(target_id.as_str()))
        .expect("member.added audited");
    assert_eq!(added.data["via"], "email_grant");
    assert_eq!(
        added.data["app_role_grant_ids"][0],
        grant.value.id.to_string()
    );
    let bound_audit = audit
        .iter()
        .find(|e| {
            e.action == "email_grants.bound" && e.target_id.as_deref() == Some(target_id.as_str())
        })
        .expect("email_grants.bound audited");
    assert_eq!(bound_audit.data["app_role_grants_bound"], 1);

    // 3. An existing verified user given an email app role grant binds on web-session check.
    let existing =
        w.s.identity
            .upsert_from_login(&login("existing"))
            .await
            .unwrap();
    let (session, _) =
        w.s.identity
            .create_session(existing.id, None)
            .await
            .unwrap();
    w.s.apps
        .add_app_role_grant(
            &m,
            w.app,
            AddRoleGrant {
                role: "approver".into(),
                grantee: Grantee::Email {
                    email: existing.email.clone(),
                },
                notify: false,
            },
        )
        .await
        .unwrap();
    assert!(w.roles_of(Some(existing.id)).await.is_empty());
    assert_eq!(
        w.s.identity
            .bind_email_grants(existing.id, session.id, true)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        w.s.tenants.role_of(w.team.id, existing.id).await.unwrap(),
        Some(MemberRole::Guest)
    );
    assert_eq!(w.roles_of(Some(existing.id)).await, ["approver"]);

    // 4. Accepting an invitation also binds pending email app role grants for that email.
    let invited_user =
        w.s.identity
            .upsert_from_login(&login("invited"))
            .await
            .unwrap();
    w.s.apps
        .add_app_role_grant(
            &m,
            w.app,
            AddRoleGrant {
                role: "approver".into(),
                grantee: Grantee::Email {
                    email: invited_user.email.clone(),
                },
                notify: false,
            },
        )
        .await
        .unwrap();
    let (_, inv_token) =
        w.s.tenants
            .invite(
                &w.c(w.owner),
                invited_user.email.clone(),
                MemberRole::Member,
                None,
            )
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(invited_user.id), &inv_token)
        .await
        .unwrap();
    assert_eq!(w.roles_of(Some(invited_user.id)).await, ["approver"]);

    // 5. While `allow_guests` is false, a verified first sign-in binds nothing and makes no guest.
    let blocked_email = format!("blocked-{}@example.test", Uuid::now_v7().simple());
    w.s.apps
        .add_app_role_grant(
            &m,
            w.app,
            AddRoleGrant {
                role: "approver".into(),
                grantee: Grantee::Email {
                    email: blocked_email.clone(),
                },
                notify: false,
            },
        )
        .await
        .unwrap();
    w.s.tenants
        .update(
            &w.c(w.owner),
            None,
            Some(crate::tenants::TenantPolicyChange {
                allow_guests: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    let mut blocked_login = login("blocked");
    blocked_login.email = Some(blocked_email);
    blocked_login.email_verified = true;
    let blocked =
        w.s.identity
            .upsert_from_login(&blocked_login)
            .await
            .unwrap();
    assert_eq!(
        w.s.tenants.role_of(w.team.id, blocked.id).await.unwrap(),
        None
    );
    assert!(w.roles_of(Some(blocked.id)).await.is_empty());
    assert!(!uses(&w, blocked.id).await);
}

/// Backlog P-133: `AppPermissions.manage_roles` is computed by the server from `share` or the
/// live manifest's `grants_roles` role (after an agent's scope).
#[tokio::test]
async fn manage_roles_in_app_permissions() {
    let w = world().await;
    let m = w.c(w.member);
    let as_member = w.s.apps.get(&m, w.app).await.unwrap();
    assert!(as_member.my_permissions.unwrap().manage_roles);

    let as_viewer = w.s.apps.get(&w.c(w.viewer), w.app).await.unwrap();
    let vp = as_viewer.my_permissions.unwrap();
    assert!(!vp.share);
    assert!(!vp.manage_roles);

    // Granting the live `grants_roles` role (`admin`) turns `manage_roles` on without `share`.
    w.grant(&m, "admin", w.viewer).await.unwrap();
    let as_viewer = w.s.apps.get(&w.c(w.viewer), w.app).await.unwrap();
    let vp = as_viewer.my_permissions.unwrap();
    assert!(!vp.share);
    assert!(vp.manage_roles);

    // An agent of that admin whose scope cannot share gets `manage_roles = false`.
    let view_agent = w.agent(w.viewer, Role::View).await;
    let as_agent = w.s.apps.get(&view_agent, w.app).await.unwrap();
    assert!(!as_agent.my_permissions.unwrap().manage_roles);

    // Once a new release drops `admin`, `manage_roles` turns off again.
    w.release(NO_ADMIN).await;
    let as_viewer = w.s.apps.get(&w.c(w.viewer), w.app).await.unwrap();
    assert!(!as_viewer.my_permissions.unwrap().manage_roles);
}

/// Backlog S-53 (in-memory): an app role grant or node grant that races `removeMember` never
/// leaves the removed member with a grant or access.
#[tokio::test]
async fn memory_grants_race_with_remove_member() {
    let w = world().await;
    let (tid, owner, target, app) = (w.team.id, w.owner, w.viewer, w.app);
    let hold = w.s.tenants.hold_limits(tid).await.unwrap();
    let tenants = w.s.tenants.clone();
    let remove = tokio::spawn(async move { tenants.remove_member(&ctx(tid, owner), target).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let apps = w.s.apps.clone();
    let role_grant = tokio::spawn(async move {
        apps.add_app_role_grant(
            &ctx(tid, owner),
            app,
            AddRoleGrant {
                role: "approver".into(),
                grantee: Grantee::User { id: target },
                notify: false,
            },
        )
        .await
    });
    let sharing = w.s.sharing.clone();
    let node_grant = tokio::spawn(async move {
        sharing
            .share(
                &ctx(tid, owner),
                app,
                crate::sharing::NewGrant {
                    grantee: Grantee::User { id: target },
                    role: Role::View,
                    notify: false,
                    message: None,
                },
            )
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(hold);

    remove.await.unwrap().unwrap();
    let _ = role_grant.await.unwrap();
    let _ = node_grant.await.unwrap();

    assert!(w.roles_of(Some(target)).await.is_empty());
    assert!(!uses(&w, target).await);
    assert!(
        !w.s.authz
            .check(
                &SubjectRef::user(target),
                "view",
                &ObjectRef::node(app),
                None
            )
            .await
            .unwrap()
    );
    let left_roles =
        w.s.apps
            .list_app_role_grants(&w.c(owner), app, None, PageRequest::default())
            .await
            .unwrap()
            .items;
    assert!(
        !left_roles
            .iter()
            .any(|g| g.grantee == Grantee::User { id: target }),
        "removed member has no app role grant"
    );
    let left_grants =
        w.s.sharing
            .list_grants(&w.c(owner), app, PageRequest::default())
            .await
            .unwrap()
            .items;
    assert!(
        !left_grants
            .iter()
            .any(|g| g.grantee == Grantee::User { id: target }),
        "removed member has no node grant"
    );
}

/// Card PEOPLE, rules 1 and 5 (in memory): a removal ends what waits for the person's verified
/// address, and only the same address, verified now, binds.
#[tokio::test]
async fn a_removal_ends_what_waits_and_only_the_same_address_binds() {
    let w = world().await;
    let oc = w.c(w.owner);
    let give = |email: &str| {
        let req = AddRoleGrant {
            role: "approver".into(),
            grantee: Grantee::Email {
                email: email.to_string(),
            },
            notify: false,
        };
        let (apps, oc, app) = (w.s.apps.clone(), oc.clone(), w.app);
        async move { apps.add_app_role_grant(&oc, app, req).await.unwrap() }
    };
    let share = |email: &str| {
        let req = crate::sharing::NewGrant {
            grantee: Grantee::Email {
                email: email.to_string(),
            },
            role: Role::View,
            notify: false,
            message: None,
        };
        let (sharing, oc, app) = (w.s.sharing.clone(), oc.clone(), w.app);
        async move { sharing.share(&oc, app, req).await.unwrap() }
    };
    let waiting = || async {
        let roles =
            w.s.apps
                .list_app_role_grants(&oc, w.app, None, PageRequest::default())
                .await
                .unwrap()
                .items;
        roles
            .into_iter()
            .filter(|g| matches!(g.grantee, Grantee::Email { .. }))
            .count()
    };

    // The rights came while the person was outside; they join by an invitation to another
    // address, so the rights still wait.
    let gone =
        w.s.identity
            .upsert_from_login(&login("gone"))
            .await
            .unwrap();
    let (_, token) =
        w.s.tenants
            .invite(&oc, "other@example.test".into(), MemberRole::Member, None)
            .await
            .unwrap();
    give(&gone.email).await;
    share(&gone.email).await;
    w.s.tenants
        .accept_invitation(&Actor::user(gone.id), &token)
        .await
        .unwrap();
    assert_eq!(waiting().await, 1);
    w.s.tenants.remove_member(&oc, gone.id).await.unwrap();
    assert_eq!(waiting().await, 0);
    let (session, _) = w.s.identity.create_session(gone.id, None).await.unwrap();
    let bind = || w.s.identity.bind_email_grants(gone.id, session.id, true);
    assert_eq!(bind().await.unwrap(), 0);
    assert_eq!(w.s.tenants.role_of(w.team.id, gone.id).await.unwrap(), None);
    give(&gone.email).await;
    assert_eq!(bind().await.unwrap(), 1, "a new grant counts");

    // A look-alike (the Kelvin sign), and a person whose address at the provider changed.
    let kate = format!("kate-{}@example.test", Uuid::now_v7().simple());
    give(&kate).await;
    let mut alike = login("alike");
    alike.email = Some(kate.replacen('k', "\u{212a}", 1));
    alike.email_verified = true;
    let alike = w.s.identity.upsert_from_login(&alike).await.unwrap();
    let mut moves = login("mover");
    moves.email_verified = true;
    let mover = w.s.identity.upsert_from_login(&moves).await.unwrap();
    moves.email = Some(kate.clone());
    w.s.identity.upsert_from_login(&moves).await.unwrap();
    give(&mover.email).await;
    for u in [alike.id, mover.id] {
        let (session, _) = w.s.identity.create_session(u, None).await.unwrap();
        let bound = w.s.identity.bind_email_grants(u, session.id, true).await;
        assert_eq!(bound.unwrap(), 0);
        assert_eq!(w.s.tenants.role_of(w.team.id, u).await.unwrap(), None);
    }
    assert_eq!(waiting().await, 2);
}

/// Card PEOPLE (in memory): a grant to an address and a share link wait for the limit lock, so a
/// removal that came first is seen; and an address that the person no longer has at the provider
/// decides nothing.
#[tokio::test]
async fn memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing() {
    let w = world().await;
    let (tid, oc, app) = (w.team.id, w.c(w.owner), w.app);
    let to = |email: &str| Grantee::Email {
        email: email.to_string(),
    };
    let view = |grantee: Grantee| crate::sharing::NewGrant {
        grantee,
        role: Role::View,
        notify: false,
        message: None,
    };
    let role = |grantee: Grantee| AddRoleGrant {
        role: "approver".into(),
        grantee,
        notify: false,
    };

    let hold = w.s.tenants.hold_limits(tid).await.unwrap();
    let (sharing, c, req) = (w.s.sharing.clone(), oc.clone(), view(to("a@example.test")));
    let grant = tokio::spawn(async move { sharing.share(&c, app, req).await });
    let (apps, c, req) = (w.s.apps.clone(), oc.clone(), role(to("a@example.test")));
    let role_grant = tokio::spawn(async move { apps.add_app_role_grant(&c, app, req).await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!grant.is_finished() && !role_grant.is_finished());
    drop(hold);
    let others = grant.await.unwrap().unwrap().written.value.id;
    role_grant.await.unwrap().unwrap();

    // The member may share the app; the removal comes first, then the link.
    let hold = w.s.tenants.hold_limits(tid).await.unwrap();
    let (tenants, c, member) = (w.s.tenants.clone(), oc.clone(), w.member);
    let remove = tokio::spawn(async move { tenants.remove_member(&c, member).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (sharing, c) = (w.s.sharing.clone(), w.c(w.member));
    let link = tokio::spawn(async move {
        let link = crate::sharing::NewShareLink {
            role: crate::sharing::ShareLinkRole::View,
            expires_at: None,
            password: None,
        };
        sharing.create_share_link(&c, app, link).await
    });
    // The same for grants to their own address (Kimi's PEOPLE-R2-1).
    let own = w.s.identity.get_user(w.member).await.unwrap().email;
    let (sharing, c, req) = (w.s.sharing.clone(), w.c(w.member), view(to(&own)));
    let own_grant = tokio::spawn(async move { sharing.share(&c, app, req).await });
    let (roles, authz, c) = (w.s.apps.roles().clone(), w.s.authz.clone(), w.c(w.member));
    let req = crate::apps::roles::NewRoleGrant {
        id: Uuid::now_v7(),
        app_id: app,
        role: "approver".into(),
        grantee: to(&own),
    };
    let own_role = tokio::spawn(async move { roles.add_checked(&c, &*authz, req).await });
    // And for a change of another person's grant.
    let (sharing, c) = (w.s.sharing.clone(), w.c(w.member));
    let raise =
        tokio::spawn(async move { sharing.update_grant(&c, app, others, Role::Edit).await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!link.is_finished() && !own_grant.is_finished() && !own_role.is_finished());
    assert!(!raise.is_finished());
    drop(hold);
    remove.await.unwrap().unwrap();
    assert!(link.await.unwrap().is_err(), "no link of a removed person");
    assert!(own_grant.await.unwrap().is_err(), "no grant to themselves");
    assert!(own_role.await.unwrap().is_err(), "no role for themselves");
    // The answer of the Postgres store: the caller is not in the space, whatever the graph says.
    let raised = raise.await.unwrap().unwrap_err().to_api();
    assert_eq!(raised.message, "tenant not found");

    let mut moves = login("moves");
    moves.email_verified = true;
    let person = w.s.identity.upsert_from_login(&moves).await.unwrap();
    let old = person.email.clone();
    let (_, token) =
        w.s.tenants
            .invite(&oc, old.clone(), MemberRole::Member, None)
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(person.id), &token)
        .await
        .unwrap();
    let known = w.s.tenants.verified_person(tid, &old).await.unwrap();
    assert_eq!(known, Some(person.id));
    moves.email = Some("moved@example.test".into());
    w.s.identity.upsert_from_login(&moves).await.unwrap();
    assert_eq!(w.s.tenants.verified_person(tid, &old).await.unwrap(), None);
    let is_member = w.s.tenants.is_verified_member_email(tid, &old).await;
    assert!(!is_member.unwrap());
    let req = role(to(&old));
    let waiting = w.s.apps.add_app_role_grant(&oc, app, req).await.unwrap();
    assert_eq!(waiting.value.grantee, to(&old));
    w.s.tenants
        .remove_member(&w.c(person.id), person.id)
        .await
        .unwrap();
    let left =
        w.s.apps
            .list_app_role_grants(&oc, app, None, PageRequest::default())
            .await
            .unwrap();
    assert!(left.items.iter().any(|g| g.id == waiting.value.id));

    // The address comes back: what waited before the removal does not bind to them, what is given
    // now does (Kimi's PEOPLE-R3-1). A blank makes another address (PEOPLE-R3-2).
    let share = w.s.sharing.share(&oc, app, view(to(&old))).await.unwrap();
    moves.email = Some(old.clone());
    w.s.tenants
        .remove_member(&oc, person.id)
        .await
        .expect_err("they are out");
    w.s.identity.upsert_from_login(&moves).await.unwrap();
    let mut odd = login("odd");
    odd.email = Some(format!(" {old}"));
    odd.email_verified = true;
    let odd = w.s.identity.upsert_from_login(&odd).await.unwrap();
    assert!(!odd.email_verified);
    assert_eq!(w.s.tenants.role_of(tid, odd.id).await.unwrap(), None);
    let (session, _) = w.s.identity.create_session(person.id, None).await.unwrap();
    let bind = || w.s.identity.bind_email_grants(person.id, session.id, true);
    assert_eq!(
        bind().await.unwrap(),
        1,
        "the share is new, the role is old"
    );
    let grants =
        w.s.sharing
            .list_grants(&oc, app, PageRequest::default())
            .await
            .unwrap();
    let share = share.written.value.id;
    let bound = grants.items.iter().find(|g| g.id == share).unwrap();
    assert_eq!(bound.grantee, Grantee::User { id: person.id });
    let list =
        w.s.apps
            .list_app_role_grants(&oc, app, None, PageRequest::default());
    let roles = list.await.unwrap().items;
    let old_role = roles.iter().find(|g| g.id == waiting.value.id).unwrap();
    assert_eq!(old_role.grantee, to(&old), "it still waits");
}

/// Card PEOPLE (in memory, as `an_email_grant_in_the_trash_does_not_bind` in Postgres; Kimi's
/// PEOPLE-R2-2): what waits on an app in the trash binds only after the restore, and an app in
/// the trash takes no new role grant.
#[tokio::test]
async fn memory_grants_in_the_trash_wait_for_the_restore() {
    let w = world().await;
    let (oc, app) = (w.c(w.owner), w.app);
    let mut newcomer = login("newcomer");
    newcomer.email_verified = true;
    let email = newcomer.email.clone().unwrap();
    let to = Grantee::Email { email };
    let role = |grantee: Grantee| AddRoleGrant {
        role: "approver".into(),
        grantee,
        notify: false,
    };
    let req = role(to.clone());
    w.s.apps.add_app_role_grant(&oc, app, req).await.unwrap();
    let share = crate::sharing::NewGrant {
        grantee: to,
        role: Role::View,
        notify: false,
        message: None,
    };
    w.s.sharing.share(&oc, app, share).await.unwrap();
    w.s.nodes.trash(&oc, app, None).await.unwrap();

    let person = w.s.identity.upsert_from_login(&newcomer).await.unwrap().id;
    let role_of = || w.s.tenants.role_of(w.team.id, person);
    assert_eq!(role_of().await.unwrap(), None);
    let grant = crate::apps::roles::NewRoleGrant {
        id: Uuid::now_v7(),
        app_id: app,
        role: "approver".into(),
        grantee: Grantee::User { id: w.member },
    };
    let refused = w.s.apps.roles().add_checked(&oc, &*w.s.authz, grant).await;
    assert!(refused.is_err());

    let back = crate::nodes::RestoreRequest::default();
    w.s.nodes.restore(&oc, app, back).await.unwrap();
    let (session, _) = w.s.identity.create_session(person, None).await.unwrap();
    let bound =
        w.s.identity
            .bind_email_grants(person, session.id, true)
            .await;
    assert_eq!(bound.unwrap(), 2);
    assert_eq!(role_of().await.unwrap(), Some(MemberRole::Guest));
}

/// A purge leaves the rows of the in-memory sharing store; none of them binds (Kimi's
/// PEOPLE-R3-3).
#[tokio::test]
async fn a_memory_grant_on_a_purged_node_does_not_bind() {
    let w = world().await;
    let oc = w.c(w.owner);
    let folder = NewNode {
        parent_id: w.team.root_node_id,
        name: "Gone soon".into(),
        kind: NodeKind::Folder,
        node_type: None,
        link: None,
        on_conflict: OnConflict::Fail,
    };
    let folder = w.s.nodes.create(&oc, folder).await.unwrap().value.id;
    let mut newcomer = login("newcomer");
    newcomer.email_verified = true;
    let share = crate::sharing::NewGrant {
        grantee: Grantee::Email {
            email: newcomer.email.clone().unwrap(),
        },
        role: Role::View,
        notify: false,
        message: None,
    };
    w.s.sharing.share(&oc, folder, share).await.unwrap();
    w.s.nodes.trash(&oc, folder, None).await.unwrap();
    w.s.nodes.purge(&oc, folder).await.unwrap();
    let person = w.s.identity.upsert_from_login(&newcomer).await.unwrap().id;
    assert_eq!(w.s.tenants.role_of(w.team.id, person).await.unwrap(), None);
}

/// Kimi's PEOPLE-R5-1 and R5-3 (in memory): a bind that waits sees an address that changed and a
/// role grant that was removed meanwhile.
#[tokio::test]
async fn a_memory_bind_sees_what_changed_while_it_waited() {
    let w = world().await;
    let (tid, oc, app) = (w.team.id, w.c(w.owner), w.app);
    let give = |email: String| {
        let req = AddRoleGrant {
            role: "approver".into(),
            grantee: Grantee::Email { email },
            notify: false,
        };
        let (apps, oc) = (w.s.apps.clone(), oc.clone());
        async move { apps.add_app_role_grant(&oc, app, req).await.unwrap() }
    };
    let bind = |user: UserId, session: Uuid| {
        let identity = w.s.identity.clone();
        tokio::spawn(async move { identity.bind_email_grants(user, session, true).await })
    };
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(100));

    let mut moves = login("moves");
    moves.email_verified = true;
    let person = w.s.identity.upsert_from_login(&moves).await.unwrap();
    give(person.email.clone()).await;
    let share = crate::sharing::NewGrant {
        grantee: Grantee::Email {
            email: person.email.clone(),
        },
        role: Role::View,
        notify: false,
        message: None,
    };
    w.s.sharing.share(&oc, app, share).await.unwrap();
    let (session, _) = w.s.identity.create_session(person.id, None).await.unwrap();
    let hold = w.s.tenants.hold_limits(tid).await.unwrap();
    let waits = bind(person.id, session.id);
    pause().await;
    moves.email = Some("moved@example.test".into());
    w.s.identity.upsert_from_login(&moves).await.unwrap();
    assert!(!waits.is_finished());
    drop(hold);
    assert_eq!(waits.await.unwrap().unwrap(), 0);

    let mut other = login("other");
    other.email_verified = true;
    let other = w.s.identity.upsert_from_login(&other).await.unwrap();
    let grant = give(other.email.clone()).await.value.id;
    let (session, _) = w.s.identity.create_session(other.id, None).await.unwrap();
    let nodes = w.s.nodes.hold_writes().await;
    assert!(nodes.is_some());
    let waits = bind(other.id, session.id);
    pause().await;
    assert!(!waits.is_finished());
    w.s.apps
        .remove_app_role_grant(&oc, app, grant)
        .await
        .unwrap();
    drop(nodes);
    assert_eq!(waits.await.unwrap().unwrap(), 0);
    assert_eq!(w.s.tenants.role_of(tid, other.id).await.unwrap(), None);
}
