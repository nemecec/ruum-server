//! Tests of [`require`], [`effective_role`] and [`subject_of`] on the fixture tree of the
//! security harness (`crates/ruum-testkit/src/fixtures.rs`), with the in-memory engine.

use super::memory::MemoryAuthz;
use super::*;
use crate::actor::{Actor, PrincipalRef};
use crate::error::ErrorCode;
use crate::ids::PrincipalId;
use uuid::Uuid;

use super::testing::TreeNodes;

struct World {
    authz: MemoryAuthz,
    nodes: TreeNodes,
    tenant: TenantId,
    root: NodeId,
    projects: NodeId,
    plan: NodeId,
    archive: NodeId,
    private: NodeId,
    owner: UserId,
    member: UserId,
    guest: UserId,
    guest_view: UserId,
    guest_edit: UserId,
    guest_manage: UserId,
    link: ShareLinkId,
}

use crate::ids::ShareLinkId;
use crate::sharing::ShareLinkRole;

async fn world(members_can_share: bool) -> World {
    let w = World {
        authz: MemoryAuthz::default(),
        nodes: TreeNodes::default(),
        tenant: TenantId::new(),
        root: NodeId::new(),
        projects: NodeId::new(),
        plan: NodeId::new(),
        archive: NodeId::new(),
        private: NodeId::new(),
        owner: UserId::new(),
        member: UserId::new(),
        guest: UserId::new(),
        guest_view: UserId::new(),
        guest_edit: UserId::new(),
        guest_manage: UserId::new(),
        link: ShareLinkId::new(),
    };
    for (n, p) in [
        (w.projects, w.root),
        (w.plan, w.projects),
        (w.archive, w.projects),
        (w.private, w.root),
    ] {
        w.nodes.add(n, p);
    }
    let mut rels = vec![
        tuples::tenant_role(w.tenant, "owner", w.owner),
        tuples::tenant_role(w.tenant, "member", w.owner),
        tuples::tenant_role(w.tenant, "member", w.member),
        tuples::tenant_role(w.tenant, "guest", w.guest),
        tuples::node_tenant(w.root, w.tenant),
        tuples::node_parent(w.projects, w.root),
        tuples::node_parent(w.plan, w.projects),
        tuples::node_parent(w.archive, w.projects),
        tuples::node_parent(w.private, w.root),
        tuples::grant(w.projects, Role::View, SubjectRef::user(w.guest_view)),
        tuples::grant(w.projects, Role::Edit, SubjectRef::user(w.guest_edit)),
        tuples::grant(w.projects, Role::Manage, SubjectRef::user(w.guest_manage)),
        tuples::share_link(w.projects, w.link, ShareLinkRole::View),
    ];
    rels.extend(tuples::team_root(w.root, w.tenant));
    let mut updates: Vec<RelationshipUpdate> =
        rels.into_iter().map(RelationshipUpdate::Touch).collect();
    updates.extend(tuples::editors_can_share(w.archive, Some(false)));
    updates.push(tuples::members_can_share(w.tenant, members_can_share));
    w.authz.write(updates).await.unwrap();
    w
}

fn user_ctx(w: &World, u: UserId) -> Context {
    Context {
        tenant: w.tenant,
        actor: Actor::user(u),
        scope: None,
        idempotency_key: None,
    }
}

fn agent_ctx(w: &World, u: UserId, subtree: Option<NodeId>, max_role: Role) -> Context {
    Context {
        tenant: w.tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: PrincipalId(Uuid::now_v7()),
            },
            on_behalf_of: Some(u),
        },
        scope: Some(Scope {
            subtree,
            max_role,
            expires_at: None,
        }),
        idempotency_key: None,
    }
}

fn link_ctx(w: &World) -> Context {
    Context {
        tenant: w.tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::ShareLink,
                id: PrincipalId(w.link.0),
            },
            on_behalf_of: None,
        },
        scope: Some(Scope {
            subtree: Some(w.projects),
            max_role: Role::View,
            expires_at: None,
        }),
        idempotency_key: None,
    }
}

async fn outcome(
    w: &World,
    ctx: &Context,
    node: NodeId,
    p: impl Into<Permission> + Send,
) -> &'static str {
    match require(&w.authz, &w.nodes, ctx, node, p).await {
        Ok(()) => "ok",
        Err(Error::Api(e)) => match e.code {
            ErrorCode::NotFound => "404",
            ErrorCode::PermissionDenied => "403",
            ErrorCode::ScopeExceeded => "scope",
            _ => "other",
        },
        Err(_) => "err",
    }
}

#[tokio::test]
async fn users_follow_the_graph() {
    let w = world(true).await;
    let gv = user_ctx(&w, w.guest_view);
    assert_eq!(outcome(&w, &gv, w.plan, Role::View).await, "ok");
    assert_eq!(outcome(&w, &gv, w.plan, Role::Edit).await, "403");
    assert_eq!(outcome(&w, &gv, w.private, Role::View).await, "404");
    assert_eq!(outcome(&w, &gv, w.root, Role::View).await, "404");
    assert_eq!(outcome(&w, &gv, w.projects, Permission::Share).await, "403");

    let ge = user_ctx(&w, w.guest_edit);
    assert_eq!(outcome(&w, &ge, w.projects, Permission::Share).await, "ok");
    assert_eq!(outcome(&w, &ge, w.archive, Permission::Share).await, "403");
    assert_eq!(outcome(&w, &ge, w.archive, Role::Edit).await, "ok");
    assert_eq!(outcome(&w, &ge, w.archive, Role::Manage).await, "403");

    let gm = user_ctx(&w, w.guest_manage);
    assert_eq!(outcome(&w, &gm, w.archive, Permission::Share).await, "ok");

    let g = user_ctx(&w, w.guest);
    assert_eq!(outcome(&w, &g, w.projects, Role::View).await, "404");

    let m = user_ctx(&w, w.member);
    assert_eq!(outcome(&w, &m, w.private, Role::Manage).await, "ok");
    assert_eq!(outcome(&w, &m, w.private, Permission::Share).await, "ok");
    let o = user_ctx(&w, w.owner);
    assert_eq!(outcome(&w, &o, w.archive, Permission::Share).await, "ok");
}

#[tokio::test]
async fn members_share_only_with_the_policy() {
    let w = world(false).await;
    let m = user_ctx(&w, w.member);
    assert_eq!(outcome(&w, &m, w.private, Role::Manage).await, "ok");
    assert_eq!(outcome(&w, &m, w.private, Permission::Share).await, "403");
    let o = user_ctx(&w, w.owner);
    assert_eq!(outcome(&w, &o, w.private, Permission::Share).await, "ok");
}

#[tokio::test]
async fn agents_get_the_intersection() {
    let w = world(true).await;
    // The narrow agent of member: scope Projects, view.
    let a = agent_ctx(&w, w.member, Some(w.projects), Role::View);
    assert_eq!(outcome(&w, &a, w.plan, Role::View).await, "ok");
    assert_eq!(outcome(&w, &a, w.plan, Role::Edit).await, "scope");
    assert_eq!(
        outcome(&w, &a, w.projects, Permission::Share).await,
        "scope"
    );
    assert_eq!(outcome(&w, &a, w.root, Role::View).await, "404");
    assert_eq!(outcome(&w, &a, w.private, Role::View).await, "404");
    // agent_out: scope Private, manage.
    let a = agent_ctx(&w, w.member, Some(w.private), Role::Manage);
    assert_eq!(outcome(&w, &a, w.private, Permission::Share).await, "ok");
    assert_eq!(outcome(&w, &a, w.plan, Role::View).await, "404");
    // The agent of guest_view with a wide scope never gets more than view.
    let a = agent_ctx(&w, w.guest_view, None, Role::Manage);
    assert_eq!(outcome(&w, &a, w.plan, Role::View).await, "ok");
    assert_eq!(outcome(&w, &a, w.plan, Role::Edit).await, "403");
    assert_eq!(outcome(&w, &a, w.private, Role::View).await, "404");
    // max_role edit: shares only where the user shares and editors_can_share is true.
    let a = agent_ctx(&w, w.member, None, Role::Edit);
    assert_eq!(outcome(&w, &a, w.projects, Permission::Share).await, "ok");
    assert_eq!(outcome(&w, &a, w.archive, Permission::Share).await, "scope");
    let a = agent_ctx(&w, w.guest_edit, None, Role::Edit);
    assert_eq!(outcome(&w, &a, w.archive, Permission::Share).await, "403");
    // An expired scope sees nothing.
    let mut a = agent_ctx(&w, w.member, None, Role::Manage);
    a.scope.as_mut().unwrap().expires_at = Some(crate::now() - time::Duration::minutes(1));
    assert_eq!(outcome(&w, &a, w.plan, Role::View).await, "404");
}

#[tokio::test]
async fn share_links_read_and_never_share() {
    let w = world(true).await;
    let l = link_ctx(&w);
    assert_eq!(subject_of(&l).object.object_type, "share_link");
    assert_eq!(outcome(&w, &l, w.plan, Role::View).await, "ok");
    assert_eq!(outcome(&w, &l, w.plan, Role::Edit).await, "403");
    assert_eq!(outcome(&w, &l, w.private, Role::View).await, "404");
    assert_eq!(outcome(&w, &l, w.projects, Permission::Share).await, "403");
}

#[tokio::test]
async fn roles_and_settings_for_node_responses() {
    let w = world(true).await;
    let a = agent_ctx(&w, w.member, Some(w.projects), Role::View);
    assert_eq!(
        role_on(&w.authz, &w.nodes, &a, w.plan).await.unwrap(),
        Some(Role::View)
    );
    assert_eq!(role_on(&w.authz, &w.nodes, &a, w.root).await.unwrap(), None);
    let ge = user_ctx(&w, w.guest_edit);
    assert_eq!(
        role_on(&w.authz, &w.nodes, &ge, w.archive).await.unwrap(),
        Some(Role::Edit)
    );
    assert!(
        can_share(&w.authz, &w.nodes, &ge, w.projects)
            .await
            .unwrap()
    );
    assert!(!can_share(&w.authz, &w.nodes, &ge, w.archive).await.unwrap());
    assert!(
        editors_can_share_effective(&w.authz, w.projects)
            .await
            .unwrap()
    );
    assert!(
        !editors_can_share_effective(&w.authz, w.archive)
            .await
            .unwrap()
    );
}

#[test]
fn effective_role_is_the_intersection() {
    let now = crate::now();
    let scope = |max_role, expires_at| Scope {
        subtree: None,
        max_role,
        expires_at,
    };
    assert_eq!(
        effective_role(Some(Role::Edit), None, false, now),
        Some(Role::Edit)
    );
    assert_eq!(effective_role(None, None, true, now), None);
    let s = scope(Role::View, None);
    assert_eq!(
        effective_role(Some(Role::Manage), Some(&s), true, now),
        Some(Role::View)
    );
    assert_eq!(
        effective_role(Some(Role::Manage), Some(&s), false, now),
        None
    );
    let s = scope(Role::Manage, None);
    assert_eq!(
        effective_role(Some(Role::Comment), Some(&s), true, now),
        Some(Role::Comment)
    );
    let s = scope(Role::Manage, Some(now - time::Duration::seconds(1)));
    assert_eq!(effective_role(Some(Role::Edit), Some(&s), true, now), None);
    let s = scope(Role::Manage, Some(now + time::Duration::hours(1)));
    assert_eq!(
        effective_role(Some(Role::Edit), Some(&s), true, now),
        Some(Role::Edit)
    );
}

#[test]
fn subject_is_the_user_also_for_an_agent() {
    let user = UserId::new();
    let ctx = Context {
        tenant: TenantId::new(),
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: PrincipalId(Uuid::now_v7()),
            },
            on_behalf_of: Some(user),
        },
        scope: None,
        idempotency_key: None,
    };
    assert_eq!(subject_of(&ctx), SubjectRef::user(user));
}

#[test]
fn relationships_round_trip_as_text() {
    for s in [
        "node:a#viewer@user:b",
        "node:r#manager@tenant:t#administer",
        "node:s#editors_share_off@user:*",
    ] {
        let r: Relationship = s.parse().unwrap();
        assert_eq!(r.to_string(), s);
    }
    assert!("node:a@user:b".parse::<Relationship>().is_err());
}

/// Card PRIV-1 (finding PV-1): `viewer@user:*` of a `signed_in` publication opens an app to use, not
/// to see. Only a right of the person's own shows the node, in every form a right can have.
#[tokio::test]
async fn a_wildcard_on_an_app_shows_the_node_to_nobody() {
    let w = world(true).await;
    let app = NodeId::new();
    w.nodes.add(app, w.private);
    let object = ObjectRef::node(app);
    w.authz
        .write(vec![
            RelationshipUpdate::Touch(tuples::node_parent(app, w.private)),
            RelationshipUpdate::Touch(tuples::public_viewer(app, SubjectRef::any_user())),
        ])
        .await
        .unwrap();
    let use_of = |u: UserId| {
        let (w, object) = (&w, object.clone());
        async move {
            w.authz
                .check(&SubjectRef::user(u), "use", &object, None)
                .await
                .unwrap()
        }
    };
    assert!(use_of(w.guest).await, "the publication lets a guest use it");
    let ctx = user_ctx(&w, w.guest);
    let hidden = require(&w.authz, &w.nodes, &ctx, app, Role::View).await;
    assert!(matches!(hidden, Err(Error::Api(a)) if a.code == ErrorCode::NotFound));
    // Also not told apart from a missing node when more is asked.
    let hidden = require(&w.authz, &w.nodes, &ctx, app, Role::Edit).await;
    assert!(matches!(hidden, Err(Error::Api(a)) if a.code == ErrorCode::NotFound));
    assert_eq!(role_on(&w.authz, &w.nodes, &ctx, app).await.unwrap(), None);
    let agent = agent_ctx(&w, w.guest, None, Role::Manage);
    assert_eq!(
        role_on(&w.authz, &w.nodes, &agent, app).await.unwrap(),
        None
    );

    // Members see it through the team root, whatever their content role is.
    let viewer = UserId::new();
    w.authz
        .write(vec![
            RelationshipUpdate::Touch(tuples::tenant_role(w.tenant, "member", viewer)),
            RelationshipUpdate::Touch(tuples::tenant_role(w.tenant, "content_viewer", viewer)),
        ])
        .await
        .unwrap();
    for (who, role) in [
        (w.owner, Role::Manage),
        (w.member, Role::Manage),
        (viewer, Role::View),
    ] {
        let ctx = user_ctx(&w, who);
        assert_eq!(
            role_on(&w.authz, &w.nodes, &ctx, app).await.unwrap(),
            Some(role)
        );
    }

    // A right of their own: a direct grant, a group, a grant on the parent, a member link
    // (including a guest who owns the source folder of a member link, backlog P-199).
    let [direct, grouped, above, linked, linked_owner, stranger] =
        std::array::from_fn(|_| UserId::new());
    let folder = NodeId::new();
    let owned_folder = NodeId::new();
    let touch = |r: &str| RelationshipUpdate::Touch(r.parse().unwrap());
    w.authz
        .write(vec![
            touch(&format!("node:{app}#viewer@user:{direct}")),
            touch(&format!("group:friends#member@user:{grouped}")),
            touch(&format!("node:{app}#viewer@group:friends#member")),
            touch(&format!("node:{}#viewer@user:{above}", w.private)),
            touch(&format!("node:{app}#collection@node:{folder}")),
            touch(&format!("node:{folder}#viewer@user:{linked}")),
            touch(&format!("node:{app}#collection@node:{owned_folder}")),
            touch(&format!("node:{owned_folder}#owner@user:{linked_owner}")),
        ])
        .await
        .unwrap();
    let nodes = [object.clone(), ObjectRef::node(w.plan)];
    for (who, sees) in [
        (direct, true),
        (grouped, true),
        (above, true),
        (linked, true),
        (linked_owner, true),
        (stranger, false),
        (w.guest, false),
        (w.guest_view, false),
    ] {
        let subject = SubjectRef::user(who);
        assert_eq!(own_view(&w.authz, &subject, app).await.unwrap(), sees);
        let bulk = own_view_bulk(&w.authz, &subject, &nodes).await.unwrap();
        assert_eq!(bulk, [sees, who == w.guest_view], "bulk and single agree");
    }

    // A wildcard above the app (which no code writes) gives nobody a right of their own.
    w.authz
        .write(vec![RelationshipUpdate::Touch(tuples::public_viewer(
            w.private,
            SubjectRef::any_user(),
        ))])
        .await
        .unwrap();
    let subject = SubjectRef::user(w.guest);
    assert!(!own_view(&w.authz, &subject, app).await.unwrap());
}

/// An engine that answers bulk checks with `more` answers more (or less) than it was asked for.
struct Miscounts<'a> {
    inner: &'a MemoryAuthz,
    more: isize,
}

#[async_trait]
impl Authz for Miscounts<'_> {
    async fn check(
        &self,
        s: &SubjectRef,
        p: &str,
        o: &ObjectRef,
        at: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        self.inner.check(s, p, o, at).await
    }
    async fn check_bulk(&self, s: &SubjectRef, p: &str, o: &[ObjectRef]) -> Result<Vec<bool>> {
        let mut answers = self.inner.check_bulk(s, p, o).await?;
        answers.resize(answers.len().saturating_add_signed(self.more), true);
        Ok(answers)
    }
    async fn write(&self, u: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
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

/// Card HEAVYMOVE: a bulk check answers every question. Another number of answers is an error of
/// the server, never a check that is left out.
#[tokio::test]
async fn a_bulk_check_answers_every_question() {
    use crate::nodes::rules::{caller_view, require_share_targets};
    let w = world(true).await;
    // The member may share the first two; `private` is the last one, and the guest may not see it.
    let ids = [w.projects, w.plan, w.private];
    let objects = ids.map(ObjectRef::node);
    let guest = user_ctx(&w, w.guest_manage);
    let member = user_ctx(&w, w.member);
    for more in [-1, 0, 1] {
        let engine = Miscounts {
            inner: &w.authz,
            more,
        };
        let wrong = |r: Result<()>| match r {
            Err(Error::Internal(_)) => true,
            Ok(()) => false,
            Err(e) => panic!("{e:?}"),
        };
        let subject = subject_of(&member);
        let each = check_each(&engine, &subject, "share", &objects).await;
        assert_eq!(wrong(each.map(drop)), more != 0);
        let own = own_view_bulk(&engine, &subject, &objects).await;
        assert_eq!(wrong(own.map(drop)), more != 0);
        let views = caller_view(&engine, &w.nodes, &member, &ids).await;
        assert_eq!(wrong(views.map(drop)), more != 0);
        let may = require_share_targets(&engine, &w.nodes, &member, &ids).await;
        assert_eq!(wrong(may), more != 0);
        // The target that is refused stays refused, also when its answer is the missing one.
        let may = require_share_targets(&engine, &w.nodes, &guest, &ids).await;
        assert!(may.is_err());
    }
}

/// Counts the calls and the tuples that [`own_view_bulk`] costs. `read` must not be called: it has
/// no limit.
struct Costs<'a> {
    inner: &'a MemoryAuthz,
    calls: std::sync::atomic::AtomicUsize,
    tuples: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Authz for Costs<'_> {
    async fn check(
        &self,
        _: &SubjectRef,
        _: &str,
        _: &ObjectRef,
        _: Option<&ConsistencyToken>,
    ) -> Result<bool> {
        panic!("own_view asks in bulk")
    }
    async fn check_bulk(&self, s: &SubjectRef, p: &str, o: &[ObjectRef]) -> Result<Vec<bool>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.check_bulk(s, p, o).await
    }
    async fn write(&self, _: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
        panic!("own_view writes nothing")
    }
    async fn read(&self, _: &ObjectRef) -> Result<Vec<Relationship>> {
        panic!("a read of every tuple of a node has no limit")
    }
    async fn find(
        &self,
        object_type: &str,
        object_id: Option<&str>,
        relation: &str,
        subject: &SubjectRef,
        limit: u32,
    ) -> Result<Vec<Relationship>> {
        let found = self
            .inner
            .find(object_type, object_id, relation, subject, limit)
            .await?;
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.tuples
            .fetch_add(found.len(), std::sync::atomic::Ordering::SeqCst);
        Ok(found)
    }
}

/// Kimi's second review of PRIV-1, finding 2: neither a full page of published apps nor an app with
/// many grants makes `own_view` read more.
#[tokio::test]
async fn own_view_costs_the_same_for_many_nodes_and_many_grants() {
    use std::sync::atomic::Ordering::SeqCst;
    let w = world(true).await;
    let touch = |r: String| RelationshipUpdate::Touch(r.parse().unwrap());
    let apps: Vec<NodeId> = (0..1000).map(|_| NodeId::new()).collect();
    let mut updates = Vec::new();
    for app in &apps {
        updates.push(RelationshipUpdate::Touch(tuples::node_parent(
            *app, w.private,
        )));
        updates.push(touch(format!("node:{app}#viewer@user:*")));
    }
    // The first app has many grants; the guest has one on the second, a nested group on the third.
    for _ in 0..3000 {
        updates.push(touch(format!(
            "node:{}#viewer@user:{}",
            apps[0],
            UserId::new()
        )));
    }
    updates.push(touch(format!("node:{}#viewer@user:{}", apps[1], w.guest)));
    updates.push(touch(format!("group:inner#member@user:{}", w.guest)));
    updates.push(touch("group:outer#member@group:inner#member".into()));
    updates.push(touch(format!("node:{}#viewer@group:outer#member", apps[2])));
    w.authz.write(updates).await.unwrap();

    let costs = |inner| Costs {
        inner,
        calls: Default::default(),
        tuples: Default::default(),
    };
    let objects: Vec<ObjectRef> = apps.iter().map(|a| ObjectRef::node(*a)).collect();
    let guest = SubjectRef::user(w.guest);
    let c = costs(&w.authz);
    let sees = own_view_bulk(&c, &guest, &objects).await.unwrap();
    let shown: Vec<usize> = (0..sees.len()).filter(|i| sees[*i]).collect();
    assert_eq!(shown, [1, 2]);
    assert!(c.calls.load(SeqCst) <= 14, "{}", c.calls.load(SeqCst));
    assert!(c.tuples.load(SeqCst) <= 8, "{}", c.tuples.load(SeqCst));

    let c = costs(&w.authz);
    assert!(!own_view(&c, &guest, apps[0]).await.unwrap());
    assert!(c.calls.load(SeqCst) <= 14 && c.tuples.load(SeqCst) <= 8);

    // A member sees all of them through the team, with no read of a tuple.
    let c = costs(&w.authz);
    let member = SubjectRef::user(w.member);
    let sees = own_view_bulk(&c, &member, &objects).await.unwrap();
    assert!(sees.iter().all(|s| *s));
    assert!(c.calls.load(SeqCst) <= 4 && c.tuples.load(SeqCst) == 0);

    // More direct grants than one read gives: the rest is asked one by one, within the limit.
    let many: Vec<NodeId> = (0..VIEWER_ROWS + 500).map(|_| NodeId::new()).collect();
    let grants = many
        .iter()
        .map(|n| touch(format!("node:{n}#viewer@user:{}", w.guest)));
    w.authz.write(grants.collect()).await.unwrap();
    let c = costs(&w.authz);
    let sees = own_view_bulk(&c, &guest, &objects[1..11]).await.unwrap();
    assert_eq!(&sees[..3], [true, true, false]);
    let c = costs(&w.authz);
    own_view_bulk(&c, &guest, &objects).await.unwrap();
    assert!(c.calls.load(SeqCst) <= 5 + VIEWER_READS);
}

/// Card PRIV-1: `public_user` (the relation that replaces the wildcard one release later) gives
/// `use` and nothing else, so this release already serves an app that the next one published.
#[tokio::test]
async fn public_user_gives_use_and_never_view() {
    let w = world(true).await;
    let object = ObjectRef::node(w.plan);
    let r: Relationship = format!("node:{}#public_user@user:*", w.plan)
        .parse()
        .unwrap();
    w.authz
        .write(vec![RelationshipUpdate::Touch(r)])
        .await
        .unwrap();
    let guest = SubjectRef::user(w.guest);
    let has = |p: &'static str| {
        let (w, guest, object) = (&w, guest.clone(), object.clone());
        async move { w.authz.check(&guest, p, &object, None).await.unwrap() }
    };
    assert!(has("use").await);
    for p in [
        "view",
        "comment",
        "edit",
        "open_preview",
        "read_public_schema",
    ] {
        assert!(!has(p).await, "{p}");
    }
}
