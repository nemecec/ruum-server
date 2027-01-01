//! The conformance suite of [`NodeStore`], [`crate::tags::TagStore`] and
//! [`crate::search::Search`]: the same checks against the in-memory and the Postgres stores.
//! Both use the in-memory engine; the Postgres stores reach it through the outbox.
//!
//! The world: team tenant A (plan `team`: trash 30 days, admins 60) with `owner`, `member` and
//! the guests `guest` and `viewer`, and tenant B with `owner_b`. Each test builds its tree
//! through the store under test.

use super::*;
use crate::actor::{Actor, Context};
use crate::authz::memory::MemoryAuthz;
use crate::authz::testing::TestTenants;
use crate::authz::{Authz, ObjectRef, RelationshipUpdate, Role, SubjectRef, tuples};
use crate::error::{Error, ErrorCode};
use crate::ids::TagId;
use crate::journal::memory::MemoryJournal;
use crate::search::{Search, SearchQuery};
use crate::tags::{TagInput, TagStore};
use crate::tenants::{MemberRole, Plan, RootCreated, Tenant, TenantKind, TenantPolicy};
use sqlx::PgPool;
use std::sync::Arc;

mod committed;
mod races;

struct World {
    authz: Arc<MemoryAuthz>,
    tenants: Arc<TestTenants>,
    a: TenantId,
    b: TenantId,
    root: NodeId,
    root_b: NodeId,
    owner: UserId,
    member: UserId,
    guest: UserId,
    viewer: UserId,
    owner_b: UserId,
}

impl World {
    fn new() -> Self {
        Self {
            authz: Arc::new(MemoryAuthz::default()),
            tenants: Arc::new(TestTenants::default()),
            a: TenantId::new(),
            b: TenantId::new(),
            root: NodeId::new(),
            root_b: NodeId::new(),
            owner: UserId::new(),
            member: UserId::new(),
            guest: UserId::new(),
            viewer: UserId::new(),
            owner_b: UserId::new(),
        }
    }

    async fn seed(&self) {
        {
            let mut roles = self.tenants.roles.write().unwrap();
            roles.insert((self.a, self.owner), MemberRole::Owner);
            roles.insert((self.a, self.member), MemberRole::Member);
            roles.insert((self.a, self.guest), MemberRole::Guest);
            roles.insert((self.a, self.viewer), MemberRole::Guest);
            roles.insert((self.b, self.owner_b), MemberRole::Owner);
        }
        let mut rels = vec![
            tuples::tenant_role(self.a, "owner", self.owner),
            tuples::tenant_role(self.a, "member", self.owner),
            tuples::tenant_role(self.a, "member", self.member),
            tuples::tenant_role(self.a, "guest", self.guest),
            tuples::tenant_role(self.a, "guest", self.viewer),
            tuples::node_tenant(self.root, self.a),
            tuples::tenant_role(self.b, "owner", self.owner_b),
            tuples::tenant_role(self.b, "member", self.owner_b),
            tuples::node_tenant(self.root_b, self.b),
        ];
        rels.extend(tuples::team_root(self.root, self.a));
        rels.extend(tuples::team_root(self.root_b, self.b));
        let mut updates: Vec<RelationshipUpdate> =
            rels.into_iter().map(RelationshipUpdate::Touch).collect();
        updates.push(tuples::members_can_share(self.a, true));
        self.authz.write(updates).await.unwrap();
    }

    fn user(&self, u: UserId) -> Context {
        self.in_tenant(if u == self.owner_b { self.b } else { self.a }, u)
    }

    fn in_tenant(&self, t: TenantId, u: UserId) -> Context {
        Context {
            tenant: t,
            actor: Actor::user(u),
            scope: None,
            idempotency_key: None,
        }
    }

    async fn grant(&self, node: NodeId, role: Role, user: UserId) {
        self.authz
            .write(vec![RelationshipUpdate::Touch(tuples::grant(
                node,
                role,
                SubjectRef::user(user),
            ))])
            .await
            .unwrap();
    }

    async fn revoke(&self, node: NodeId, role: Role, user: UserId) {
        self.authz
            .write(vec![RelationshipUpdate::Delete(tuples::grant(
                node,
                role,
                SubjectRef::user(user),
            ))])
            .await
            .unwrap();
    }

    async fn sees(&self, user: UserId, node: NodeId) -> bool {
        self.authz
            .check(
                &SubjectRef::user(user),
                "view",
                &ObjectRef::node(node),
                None,
            )
            .await
            .unwrap()
    }
}

#[async_trait]
trait Backend: Send + Sync {
    fn nodes(&self) -> &dyn NodeStore;
    fn tags(&self) -> &dyn TagStore;
    fn search(&self) -> &dyn Search;
    /// The event types of the journal of tenant A, oldest first.
    async fn events(&self, w: &World) -> Vec<String>;
    /// The `typed_nodes` row of a node.
    fn typed(&self) -> &dyn crate::providers::store::TypedNodeStore;
    /// The hooks that the node store has (card P-3).
    fn hooks(&self) -> &SuiteHooks;
    /// Sets the store's trash scan page (card LIM-1).
    fn set_trash_scan_page(&self, n: usize);
    /// Sets the tag store's `nodes_with` scan page.
    fn set_tag_scan_page(&self, n: usize);
    /// Sets the search store's scan page.
    fn set_search_scan_page(&self, n: usize);
    /// Sets the store's bound on member links checked by move and restore.
    fn set_max_move_member_links(&self, n: usize);
    /// The store's limit of large moves, restores and copies.
    fn large_turns(&self) -> &large::LargeTurns;
    /// Sets the times of a root of the trash of tenant A, and of what went with it.
    async fn set_trash_times(
        &self,
        w: &World,
        root: NodeId,
        trashed_at: OffsetDateTime,
        purge_after: OffsetDateTime,
    );
    /// The purge of one root as the sweep of the expired trash calls it.
    async fn purge_expired_root(&self, w: &World, root: NodeId) -> Result<ChangeInfo>;
}

fn code<T: std::fmt::Debug>(r: Result<T>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(Error::Api(e)) => match e.code {
            ErrorCode::NotFound => "404",
            ErrorCode::PermissionDenied | ErrorCode::ScopeExceeded | ErrorCode::UserRequired => {
                "403"
            }
            ErrorCode::NameTaken | ErrorCode::Conflict => "409",
            ErrorCode::PreconditionFailed => "412",
            ErrorCode::ValidationFailed => "422",
            ErrorCode::BadRequest => "400",
            ErrorCode::RateLimited => "429",
            other => panic!("unexpected code {other:?}"),
        },
        Err(e) => panic!("unexpected error {e:?}"),
    }
}

fn folder(parent: NodeId, name: &str) -> NewNode {
    NewNode {
        parent_id: parent,
        name: name.to_string(),
        kind: NodeKind::Folder,
        node_type: None,
        link: None,
        on_conflict: OnConflict::Fail,
    }
}

fn file(parent: NodeId, name: &str) -> NewNode {
    NewNode {
        kind: NodeKind::File,
        node_type: Some("text/plain".into()),
        ..folder(parent, name)
    }
}

fn link(parent: NodeId, name: &str, kind: LinkKind, target: NodeId) -> NewNode {
    NewNode {
        kind: NodeKind::Link,
        link: Some(LinkSpec { kind, target }),
        ..folder(parent, name)
    }
}

async fn mk(b: &dyn Backend, ctx: &Context, req: NewNode) -> Node {
    b.nodes().create(ctx, req).await.unwrap().value
}

async fn names(b: &dyn Backend, ctx: &Context, parent: NodeId) -> Vec<String> {
    b.nodes()
        .list_children(ctx, parent, ChildOrder::Name, PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|n| n.name)
        .collect()
}

async fn run(w: &World, b: &dyn Backend) {
    names_and_tree(w, b).await;
    rename_move_copy(w, b).await;
    trash_and_restore(w, b).await;
    trash_by_type(w, b).await;
    trash_by_type_pages(w, b).await;
    expired_trash(w, b).await;
    links(w, b).await;
    member_link_loops(w, b).await;
    isolation(w, b).await;
    tags(w, b).await;
    search(w, b).await;
    sealed_cursors_and_bounded_paging(w, b).await;
    typed_nodes(w, b).await;
    typed_rules(w, b).await;
    member_link_share_on_move_and_restore(w, b).await;
    large_operations_have_a_limit(w, b).await;
    inside_answers_for_many_nodes(w, b).await;
    long_writes_and_twin_links(w, b).await;
    let events = b.events(w).await;
    for e in [
        "node.created",
        "version.created",
        "node.renamed",
        "node.moved",
        "node.copied",
        "node.trashed",
        "node.restored",
        "node.purged",
        "tag.attached",
        "tag.detached",
    ] {
        assert!(events.iter().any(|x| x == e), "no {e} in {events:?}");
    }
}

/// Typed nodes come only through `create_typed` (card D-1): the node, its first manifest version
/// and its `typed_nodes` row in one unit; `createNode` refuses the kind `typed`.
async fn typed_nodes(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let dbs = mk(b, &m, folder(w.root, "Typed")).await;
    let manifest =
        serde_json::json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" });
    let req = |name: &str, on_conflict| NewTyped {
        parent_id: dbs.id,
        name: name.to_string(),
        node_type: "database".into(),
        provider: "ruum.database".into(),
        manifest: manifest.clone(),
        on_conflict,
    };
    let before = b.events(w).await.len();
    let w1 = s
        .create_typed(&m, req("Garden", OnConflict::Fail))
        .await
        .unwrap();
    let node = w1.value;
    assert_eq!(node.kind, NodeKind::Typed);
    assert_eq!(node.node_type.as_deref(), Some("database"));
    assert_eq!(node.parent_id, Some(dbs.id));
    let version = node
        .head_version
        .expect("the first manifest version is the head");
    let events = b.events(w).await;
    assert_eq!(&events[before..], ["node.created", "version.created"]);
    assert!(w1.change.seq.is_some());
    let row = b
        .typed()
        .get(w.a, node.id)
        .await
        .unwrap()
        .expect("the typed_nodes row");
    assert_eq!(row.provider, "ruum.database");
    assert_eq!(row.type_name, "database");
    assert_eq!(row.desired_version, version);
    assert_eq!(row.observed_version, None);
    assert_eq!(row.state, crate::providers::ProviderState::Provisioning);
    // The node reads like any other; tenant B finds neither the node nor the row.
    assert_eq!(s.get(&m, node.id).await.unwrap().kind, NodeKind::Typed);
    assert!(b.typed().get(w.b, node.id).await.unwrap().is_none());
    assert_eq!(code(s.get(&w.user(w.owner_b), node.id).await), "404");
    // The name rules of the folder hold.
    assert_eq!(
        code(s.create_typed(&m, req("garden", OnConflict::Fail)).await),
        "409"
    );
    let renamed = s
        .create_typed(&m, req("garden", OnConflict::Rename))
        .await
        .unwrap()
        .value;
    assert_eq!(renamed.name, "garden (2)");
    // `create_typed_as` (card ADDR-1): the node gets the caller's ID; the same ID again makes
    // nothing new, also with `rename`.
    let chosen = NodeId::new();
    let named = s
        .create_typed_as(&m, chosen, req("Chosen", OnConflict::Fail))
        .await
        .unwrap()
        .value;
    assert_eq!(named.id, chosen);
    assert_eq!(s.get(&m, chosen).await.unwrap().name, "Chosen");
    assert!(b.typed().get(w.a, chosen).await.unwrap().is_some());
    assert!(
        s.create_typed_as(&m, chosen, req("Chosen again", OnConflict::Rename))
            .await
            .is_err()
    );
    assert_eq!(s.get(&m, chosen).await.unwrap().name, "Chosen");
    // `discard_created` (card REPORT-4, backlog T-231): a type's own service removes a node it
    // made with `create_typed_checked` and could not finish, with no role (an app as actor),
    // through the trash and the purge; any node that someone else made or changed stays.
    let app_ctx = |app: NodeId| Context {
        tenant: w.a,
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::App,
                id: crate::ids::PrincipalId(app.0),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    };
    let (app1, app2) = (app_ctx(NodeId::new()), app_ctx(NodeId::new()));
    let made = |c: Context, name: &'static str| {
        let req = req(name, OnConflict::Fail);
        async move {
            s.create_typed_checked(&c, NodeId::new(), req, w.member)
                .await
                .unwrap()
                .value
                .id
        }
    };
    let gone = made(app1.clone(), "Unfinished").await;
    let before = b.events(w).await.len();
    // Another actor, a person with `manage` included, cannot discard it.
    assert_eq!(code(s.discard_created(&app2, gone).await), "409");
    assert_eq!(code(s.discard_created(&w.user(w.owner), gone).await), "409");
    assert_eq!(
        code(s.discard_created(&w.user(w.owner_b), gone).await),
        "404"
    );
    s.discard_created(&app1, gone).await.unwrap();
    assert_eq!(code(s.get(&m, gone).await), "404");
    let events = b.events(w).await;
    assert_eq!(&events[before..], ["node.trashed", "node.purged"]);
    // Gone already: nothing more.
    assert!(s.discard_created(&app1, gone).await.is_err());
    // A node that a person changed (renamed) stays.
    let renamed = made(app1.clone(), "Touched").await;
    s.rename(
        &w.user(w.owner),
        renamed,
        "Touched by a person".into(),
        OnConflict::Fail,
        None,
    )
    .await
    .unwrap();
    assert_eq!(code(s.discard_created(&app1, renamed).await), "409");
    assert_eq!(
        s.get(&m, renamed).await.unwrap().name,
        "Touched by a person"
    );
    // A node that a person tagged (a journal entry of the node by someone else) stays.
    let tagged = made(app1.clone(), "Tagged").await;
    let tag = b
        .tags()
        .create(&m, "Discard check".into(), None)
        .await
        .unwrap()
        .value;
    b.tags().attach(&m, tagged, tag.id).await.unwrap();
    assert_eq!(code(s.discard_created(&app1, tagged).await), "409");
    assert!(s.get(&m, tagged).await.unwrap().trashed_at.is_none());
    // A node in the trash (someone trashed it) is not purged by a discard.
    let trashed = made(app1.clone(), "Trashed").await;
    s.trash(&w.user(w.owner), trashed, None).await.unwrap();
    assert_eq!(code(s.discard_created(&app1, trashed).await), "409");
    assert!(
        s.get(&w.user(w.owner), trashed)
            .await
            .unwrap()
            .trashed_at
            .is_some()
    );
    // Not a typed node: a folder the same actor would not have made this way.
    assert_eq!(code(s.discard_created(&m, dbs.id).await), "409");
    assert!(s.get(&m, dbs.id).await.is_ok());
    // The hooks of the discards and of the trash above go out now, not into later checks.
    let _ = drain(b).await;
    // `edit` on the parent folder: a guest without a grant does not see it; another tenant
    // neither; a viewer gets 403.
    assert_eq!(
        code(
            s.create_typed(&w.user(w.guest), req("g", OnConflict::Fail))
                .await
        ),
        "404"
    );
    assert_eq!(
        code(
            s.create_typed(&w.user(w.owner_b), req("b", OnConflict::Fail))
                .await
        ),
        "404"
    );
    w.grant(dbs.id, Role::View, w.viewer).await;
    assert_eq!(
        code(
            s.create_typed(&w.user(w.viewer), req("v", OnConflict::Fail))
                .await
        ),
        "403"
    );
    // A typed node is not a folder: nothing is made inside it.
    let inside = NewTyped {
        parent_id: node.id,
        ..req("inner", OnConflict::Fail)
    };
    assert_eq!(code(s.create_typed(&m, inside).await), "422");
    // The public create refuses the kind `typed`.
    let public = NewNode {
        kind: NodeKind::Typed,
        node_type: Some("database".into()),
        ..folder(dbs.id, "public")
    };
    assert_eq!(code(s.create(&m, public).await), "422");
}

/// The [`TypedHooks`] of the suite: every hook of the type `database` goes to `ruum.database`;
/// guests make typed nodes only while `guests_may` is set.
#[derive(Default)]
struct SuiteHooks {
    guests_may: std::sync::atomic::AtomicBool,
    guests: Vec<UserId>,
}

#[async_trait]
impl TypedHooks for SuiteHooks {
    fn provider_for(&self, type_name: &str, _hook: crate::providers::HookKind) -> Option<String> {
        (type_name == "database").then(|| "ruum.database".to_string())
    }

    async fn check_new_typed(&self, ctx: &Context, type_name: &str) -> Result<()> {
        let guest = ctx
            .actor
            .effective_user()
            .is_some_and(|u| self.guests.contains(&u));
        if guest && !self.guests_may.load(std::sync::atomic::Ordering::SeqCst) {
            Err(crate::providers::hooks::guests_may_not_create(type_name))
        } else {
            Ok(())
        }
    }
}

/// Takes every due delivery of the store and answers "delivered".
struct Recorder(std::sync::Mutex<Vec<crate::providers::store::PendingDelivery>>);

#[async_trait]
impl crate::providers::store::Deliver for Recorder {
    async fn deliver(
        &self,
        d: &crate::providers::store::PendingDelivery,
    ) -> crate::providers::store::DeliveryOutcome {
        self.0.lock().unwrap().push(d.clone());
        crate::providers::store::DeliveryOutcome::Delivered
    }
}

/// The deliveries that are due now (tenant A), in the order the worker takes them; each one is
/// delivered.
async fn drain(b: &dyn Backend) -> Vec<crate::providers::HookDelivery> {
    let rec = Recorder(std::sync::Mutex::new(Vec::new()));
    while b.typed().deliver_next(&rec).await.unwrap().is_some() {}
    rec.0
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|d| d.hook)
        .collect()
}

/// Card P-3 (decisions 0004-6, 0004-7 and 0004-18): a typed node is not a folder; a copy of a
/// typed node is a new typed node with a `copied` delivery and the data the caller may have; a
/// copy does not descend into a typed node; trash, restore, rename and purge write one
/// delivery per typed node, in the transaction of the journal entry; a purged typed node is
/// gone for everyone, and its row goes when the provider took `purged`.
async fn typed_rules(w: &World, b: &dyn Backend) {
    use crate::providers::{HookKind, ProviderState};
    let m = w.user(w.member);
    let g = w.user(w.guest);
    let s = b.nodes();
    let _ = drain(b).await;
    let area = mk(b, &m, folder(w.root, "P-3")).await;
    let manifest =
        serde_json::json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" });
    let db = s
        .create_typed(
            &m,
            NewTyped {
                parent_id: area.id,
                name: "Plants".into(),
                node_type: "database".into(),
                provider: "ruum.database".into(),
                manifest: manifest.clone(),
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;
    let plan = mk(b, &m, file(area.id, "plan.txt")).await;
    let other = mk(b, &m, folder(area.id, "Other")).await;

    // Nothing goes inside a typed node: 409, and nothing lands there.
    for req in [folder(db.id, "inside"), file(db.id, "inside.txt")] {
        assert_eq!(code(s.create(&m, req).await), "409");
    }
    let into = |parent| MoveRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Fail,
        if_revision: None,
    };
    assert_eq!(code(s.move_node(&m, plan.id, into(db.id)).await), "409");
    let copy_to = |parent| CopyRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Rename,
    };
    assert_eq!(code(s.copy(&m, plan.id, copy_to(db.id)).await), "409");
    assert!(
        drain(b).await.is_empty(),
        "a refused change wrote a delivery"
    );
    // A typed node lists only the children its type makes: none here.
    assert!(names(b, &m, db.id).await.is_empty());

    // A rename writes `renamed` with the journal entry.
    let renamed = s
        .rename(&m, db.id, "Plants 2".into(), OnConflict::Fail, None)
        .await
        .unwrap();
    let d = drain(b).await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].hook, HookKind::Renamed);
    assert_eq!(d[0].node_id, Some(db.id));
    assert_eq!(d[0].seq, renamed.change.seq);
    assert_eq!(d[0].tenant_id, w.a);

    // A manager's copy: a new typed node in provisioning with the source's manifest, and a
    // `copied` delivery with data `full`.
    let copied = s.copy(&m, db.id, copy_to(other.id)).await.unwrap();
    let copy = copied.value;
    assert_eq!(copy.kind, NodeKind::Typed);
    assert_eq!(copy.node_type.as_deref(), Some("database"));
    assert_ne!(copy.id, db.id);
    let head = copy.head_version.expect("the copy has a manifest version");
    assert_ne!(Some(head), db.head_version);
    let row = b.typed().get(w.a, copy.id).await.unwrap().expect("the row");
    assert_eq!(row.state, ProviderState::Provisioning);
    assert_eq!(row.desired_version, head);
    assert_eq!(row.provider, "ruum.database");
    let d = drain(b).await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].hook, HookKind::Copied);
    assert_eq!(d[0].node_id, Some(db.id));
    assert_eq!(d[0].target_node_id, Some(copy.id));
    assert_eq!(d[0].seq, copied.change.seq);
    assert_eq!(
        crate::nodes::typed::data_of(&d[0]),
        crate::providers::DataCopy::Full
    );
    assert!(b.events(w).await.iter().any(|e| e == "version.created"));

    // A guest with edit: refused while the policy is off (403, nothing made); allowed after,
    // with masked data (edit is not manage).
    w.grant(area.id, Role::Edit, w.guest).await;
    let before = names(b, &m, other.id).await.len();
    assert_eq!(code(s.copy(&g, db.id, copy_to(other.id)).await), "403");
    assert_eq!(names(b, &m, other.id).await.len(), before);
    assert!(drain(b).await.is_empty());
    let hooks = b.hooks();
    hooks
        .guests_may
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let guest_copy = s.copy(&g, db.id, copy_to(other.id)).await.unwrap().value;
    let d = drain(b).await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].target_node_id, Some(guest_copy.id));
    assert_eq!(
        crate::nodes::typed::data_of(&d[0]),
        crate::providers::DataCopy::Masked
    );
    // A viewer of the source who copies into a folder where they have edit: masked data
    // (decision 0004-7; review-wave5 B-1).
    let elsewhere = mk(b, &m, folder(w.root, "P-3 elsewhere")).await;
    w.grant(area.id, Role::View, w.viewer).await;
    w.grant(elsewhere.id, Role::Edit, w.viewer).await;
    let viewer_copy = s
        .copy(&w.user(w.viewer), db.id, copy_to(elsewhere.id))
        .await
        .unwrap()
        .value;
    let d = drain(b).await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].target_node_id, Some(viewer_copy.id));
    assert_eq!(
        crate::nodes::typed::data_of(&d[0]),
        crate::providers::DataCopy::Masked
    );
    // The member's agent, with a manage scope over the whole tenant: still masked, an agent
    // never makes a full copy (decision 0004-7; review-wave5 B-1).
    let agent = Context {
        tenant: w.a,
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::Agent,
                id: crate::ids::PrincipalId(uuid::Uuid::now_v7()),
            },
            on_behalf_of: Some(w.member),
        },
        scope: Some(crate::authz::Scope {
            subtree: None,
            max_role: Role::Manage,
            expires_at: None,
        }),
        idempotency_key: None,
    };
    let agent_copy = s
        .copy(&agent, db.id, copy_to(elsewhere.id))
        .await
        .unwrap()
        .value;
    let d = drain(b).await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].target_node_id, Some(agent_copy.id));
    assert_eq!(
        crate::nodes::typed::data_of(&d[0]),
        crate::providers::DataCopy::Masked
    );
    hooks
        .guests_may
        .store(false, std::sync::atomic::Ordering::SeqCst);

    // A copy of the folder: the database is copied as a typed node (`copied` from the entry of
    // its new node), the file as a file.
    let box_ = mk(b, &m, folder(w.root, "P-3 box")).await;
    let folder_copy = s.copy(&m, area.id, copy_to(box_.id)).await.unwrap().value;
    let inside = s
        .get_by_path(&m, &format!("P-3 box/{}/Plants 2", folder_copy.name))
        .await
        .unwrap();
    assert_eq!(inside.kind, NodeKind::Typed);
    assert!(b.typed().get(w.a, inside.id).await.unwrap().is_some());
    let d = drain(b).await;
    let copies: Vec<_> = d.iter().filter(|h| h.hook == HookKind::Copied).collect();
    assert!(
        copies
            .iter()
            .any(|h| h.node_id == Some(db.id) && h.target_node_id == Some(inside.id)),
        "{d:?}"
    );
    assert!(copies.iter().all(|h| h.seq.is_some()));

    // Trash takes every typed node of the subtree: one `trashed` each; restore: `restored`.
    let trashed = s.trash(&m, other.id, None).await.unwrap();
    let d = drain(b).await;
    let mut got: Vec<NodeId> = d
        .iter()
        .filter(|h| h.hook == HookKind::Trashed)
        .filter_map(|h| h.node_id)
        .collect();
    got.sort();
    let mut want = vec![copy.id, guest_copy.id];
    want.sort();
    assert_eq!(got, want, "{d:?}");
    assert!(d.iter().all(|h| h.seq == trashed.change.seq));
    s.restore(&m, other.id, RestoreRequest::default())
        .await
        .unwrap();
    let d = drain(b).await;
    let mut got: Vec<NodeId> = d
        .iter()
        .filter(|h| h.hook == HookKind::Restored)
        .filter_map(|h| h.node_id)
        .collect();
    got.sort();
    assert_eq!(got, want, "{d:?}");

    // Purge: `purged` for the database; the node is gone for everyone at once (404, in no
    // trash list), and its row goes when the provider took the hook.
    s.trash(&m, db.id, None).await.unwrap();
    let _ = drain(b).await;
    let purged = s.purge(&w.user(w.owner), db.id).await.unwrap();
    for who in [w.owner, w.member] {
        assert_eq!(code(s.get(&w.user(who), db.id).await), "404");
    }
    let trash = s
        .list_trash(&w.user(w.owner), true, PageRequest::default())
        .await
        .unwrap();
    assert!(trash.items.iter().all(|n| n.id != db.id));
    assert_eq!(
        code(
            s.restore(&w.user(w.owner), db.id, RestoreRequest::default())
                .await
        ),
        "404"
    );
    assert!(b.typed().get(w.a, db.id).await.unwrap().is_some());
    let d = drain(b).await;
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].hook, HookKind::Purged);
    assert_eq!(d[0].node_id, Some(db.id));
    assert_eq!(d[0].seq, purged.change.seq);
    assert!(b.typed().get(w.a, db.id).await.unwrap().is_none());
    assert_eq!(code(s.get(&w.user(w.owner), db.id).await), "404");
    // The copies are untouched.
    assert!(s.get(&m, copy.id).await.is_ok());
}

async fn names_and_tree(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let root = s.root(&m).await.unwrap();
    assert_eq!(root.id, w.root);
    assert_eq!(root.my_role, Some(Role::Manage));
    assert_eq!(root.my_can_share, Some(true));
    // Guests do not see the root of a team; the root is not secret (403).
    assert_eq!(code(s.root(&w.user(w.guest)).await), "403");

    let docs = s.create(&m, folder(w.root, "Docs")).await.unwrap();
    assert!(docs.change.seq.is_some());
    let docs = docs.value;
    assert_eq!(docs.parent_id, Some(w.root));
    assert_eq!(docs.owner_id, w.member);
    assert_eq!(docs.my_role, Some(Role::Manage));
    assert_eq!(docs.editors_can_share, None);
    assert_eq!(docs.editors_can_share_effective, Some(true));
    assert_eq!(code(s.create(&m, folder(w.root, "docs")).await), "409");
    let renamed = s
        .create(
            &m,
            NewNode {
                on_conflict: OnConflict::Rename,
                ..folder(w.root, "DOCS")
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(renamed.name, "DOCS (2)");
    for bad in ["", "a/b", "..", " x", "x ", "a\0b"] {
        assert_eq!(
            code(s.create(&m, folder(w.root, bad)).await),
            "422",
            "{bad:?}"
        );
    }
    assert_eq!(
        code(
            s.create(
                &m,
                NewNode {
                    kind: NodeKind::Typed,
                    ..folder(w.root, "db")
                }
            )
            .await
        ),
        "422"
    );
    // NFC: "é" as e + combining accent is stored composed.
    let nfc = mk(b, &m, folder(docs.id, "Cafe\u{301}")).await;
    assert_eq!(nfc.name, "Caf\u{e9}");
    let plan = mk(b, &m, file(docs.id, "plan.txt")).await;
    // A file is not a folder.
    assert_eq!(code(s.create(&m, file(plan.id, "x")).await), "422");
    assert_eq!(
        s.get_by_path(&m, "Docs/PLAN.TXT").await.unwrap().id,
        plan.id
    );
    assert_eq!(code(s.get_by_path(&m, "Docs/nope").await), "404");
    // Card PROVSAFE: the same below a folder, by its ID.
    let below = async |at, path| s.get_below(&m, at, path).await.map(|n| n.id);
    assert_eq!(below(docs.id, "PLAN.TXT").await.unwrap(), plan.id);
    assert_eq!(below(w.root, "docs/plan.txt").await.unwrap(), plan.id);
    assert_eq!(below(docs.id, "Cafe\u{301}/").await.unwrap(), nfc.id);
    for (at, path) in [
        (docs.id, "nope"),
        (docs.id, "Docs/plan.txt"),
        (plan.id, "x"),
        (NodeId::new(), "plan.txt"),
    ] {
        assert_eq!(code(below(at, path).await), "404", "{path}");
    }
    assert_eq!(s.path_of(&m, plan.id).await.unwrap(), "/Docs/plan.txt");
    assert_eq!(
        s.ancestors(&m, plan.id).await.unwrap(),
        vec![w.root, docs.id]
    );
    let up: Vec<(NodeId, String)> = s
        .ancestor_nodes(&m, plan.id)
        .await
        .unwrap()
        .into_iter()
        .map(|n| (n.id, n.name))
        .collect();
    assert_eq!(
        up,
        vec![(w.root, up[0].1.clone()), (docs.id, "Docs".into())]
    );
    assert_eq!(s.get(&m, plan.id).await.unwrap().revision, 1);

    // Children: folders first, by name; paging with a cursor.
    let _a = mk(b, &m, file(docs.id, "a.txt")).await;
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let p = s
            .list_children(
                &m,
                docs.id,
                ChildOrder::Name,
                PageRequest {
                    cursor: cursor.clone(),
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        seen.extend(p.items.into_iter().map(|n| n.name));
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, vec!["Caf\u{e9}", "a.txt", "plan.txt"]);
    let by_size = s
        .list_children(&m, docs.id, ChildOrder::UpdatedAt, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(by_size.items.len(), 3);

    // A guest with a grant on Docs sees it and what is below, with the path from Docs.
    w.grant(docs.id, Role::View, w.viewer).await;
    let v = w.user(w.viewer);
    let got = s.get(&v, plan.id).await.unwrap();
    assert_eq!(got.my_role, Some(Role::View));
    assert_eq!(got.my_can_share, Some(false));
    assert_eq!(s.path_of(&v, plan.id).await.unwrap(), "/Docs/plan.txt");
    assert_eq!(code(s.create(&v, file(docs.id, "x")).await), "403");
    assert_eq!(code(s.get(&w.user(w.guest), plan.id).await), "404");
    assert_eq!(names(b, &v, docs.id).await.len(), 3);
}

async fn rename_move_copy(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let work = mk(b, &m, folder(w.root, "Work")).await;
    let sub = mk(b, &m, folder(work.id, "Sub")).await;
    let f = mk(b, &m, file(sub.id, "draft.txt")).await;
    let other = mk(b, &m, file(sub.id, "other.txt")).await;

    let r = s
        .rename(&m, f.id, "final.txt".into(), OnConflict::Fail, Some(1))
        .await
        .unwrap();
    assert_eq!(r.value.name, "final.txt");
    assert_eq!(r.value.revision, 2);
    assert_eq!(
        code(
            s.rename(&m, f.id, "x.txt".into(), OnConflict::Fail, Some(1))
                .await
        ),
        "412"
    );
    assert_eq!(
        code(
            s.rename(&m, other.id, "FINAL.txt".into(), OnConflict::Fail, None)
                .await
        ),
        "409"
    );
    // The same name: no change, no journal entry.
    let same = s
        .rename(&m, f.id, "final.txt".into(), OnConflict::Fail, None)
        .await
        .unwrap();
    assert!(same.change.seq.is_none());
    assert_eq!(
        code(
            s.rename(&m, w.root, "x".into(), OnConflict::Fail, None)
                .await
        ),
        "422"
    );

    // Move into the parent folder; a folder never moves into its own subtree.
    let moved = s
        .move_node(
            &m,
            f.id,
            MoveRequest {
                parent_id: work.id,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(moved.parent_id, Some(work.id));
    for target in [sub.id, work.id] {
        assert_eq!(
            code(
                s.move_node(
                    &m,
                    work.id,
                    MoveRequest {
                        parent_id: target,
                        name: None,
                        on_conflict: OnConflict::Fail,
                        if_revision: None,
                    }
                )
                .await
            ),
            "422"
        );
    }
    // The viewer (view on Docs only) cannot move into Work.
    assert_eq!(
        code(
            s.move_node(
                &w.user(w.viewer),
                f.id,
                MoveRequest {
                    parent_id: work.id,
                    name: None,
                    on_conflict: OnConflict::Fail,
                    if_revision: None,
                }
            )
            .await
        ),
        "404"
    );

    // Copy a folder with its subtree; the copy gets " (2)" with on_conflict rename.
    let copy = s
        .copy(
            &m,
            sub.id,
            CopyRequest {
                parent_id: work.id,
                name: Some("Sub".into()),
                on_conflict: OnConflict::Rename,
            },
        )
        .await
        .unwrap();
    assert!(copy.change.seq.is_some());
    let copy = copy.value;
    assert_eq!(copy.name, "Sub (2)");
    assert_ne!(copy.id, sub.id);
    assert_eq!(names(b, &m, copy.id).await, vec!["other.txt"]);
    assert_eq!(
        code(
            s.copy(
                &m,
                work.id,
                CopyRequest {
                    parent_id: sub.id,
                    name: None,
                    on_conflict: OnConflict::Fail,
                }
            )
            .await
        ),
        "422"
    );
    // The viewer copies from Docs (view) but not into Work (no edit).
    let docs = s.get_by_path(&m, "Docs").await.unwrap();
    assert_eq!(
        code(
            s.copy(
                &w.user(w.viewer),
                docs.id,
                CopyRequest {
                    parent_id: work.id,
                    name: None,
                    on_conflict: OnConflict::Rename,
                }
            )
            .await
        ),
        "404"
    );
}

async fn trash_and_restore(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let o = w.user(w.owner);
    let s = b.nodes();
    let bin = mk(b, &m, folder(w.root, "Bin")).await;
    let inner = mk(b, &m, file(bin.id, "inner.txt")).await;
    // `is_trashed` (no permission check; the runtime API's principal check, card R-3).
    let g = w.user(w.guest);
    assert!(!s.is_trashed(&g, bin.id).await.unwrap());
    let t = s.trash(&m, bin.id, Some(1)).await.unwrap();
    assert!(s.is_trashed(&g, bin.id).await.unwrap());
    assert!(s.is_trashed(&g, inner.id).await.unwrap());
    assert!(t.change.seq.is_some());
    assert!(t.value.trashed_at.is_some());
    assert!(!names(b, &m, w.root).await.contains(&"Bin".to_string()));
    // Trash again: a no-op.
    assert!(
        s.trash(&m, bin.id, None)
            .await
            .unwrap()
            .change
            .seq
            .is_none()
    );
    // The name is free again.
    let bin2 = mk(b, &m, folder(w.root, "Bin")).await;
    // Trashed nodes: managers see them; others get 404; children are not trash roots.
    assert!(s.get(&m, inner.id).await.unwrap().trashed_at.is_some());
    assert_eq!(code(s.get(&w.user(w.guest), bin.id).await), "404");
    assert_eq!(code(s.get_by_path(&m, "Bin/inner.txt").await), "404");
    assert_eq!(
        code(s.restore(&m, inner.id, RestoreRequest::default()).await),
        "409"
    );
    let trash = s
        .list_trash(&m, false, PageRequest::default())
        .await
        .unwrap();
    assert!(trash.items.iter().any(|n| n.id == bin.id));
    assert!(!trash.items.iter().any(|n| n.id == inner.id));
    // Guests without manage see nothing; `all` is for tenant admins.
    let g = s
        .list_trash(&w.user(w.viewer), false, PageRequest::default())
        .await
        .unwrap();
    assert!(g.items.is_empty());
    assert_eq!(
        code(s.list_trash(&m, true, PageRequest::default()).await),
        "403"
    );
    assert!(s.list_trash(&o, true, PageRequest::default()).await.is_ok());
    assert_eq!(code(s.trash(&m, w.root, None).await), "403");

    // Restore: the old name is taken now, so fail or rename.
    assert_eq!(
        code(s.restore(&m, bin.id, RestoreRequest::default()).await),
        "409"
    );
    let r = s
        .restore(
            &m,
            bin.id,
            RestoreRequest {
                on_conflict: OnConflict::Rename,
                ..RestoreRequest::default()
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(r.name, "Bin (2)");
    assert!(r.trashed_at.is_none());
    assert!(s.get(&m, inner.id).await.unwrap().trashed_at.is_none());
    assert_eq!(
        code(s.restore(&m, bin.id, RestoreRequest::default()).await),
        "409"
    );

    // Restore into another folder when given.
    s.trash(&m, inner.id, None).await.unwrap();
    let r = s
        .restore(
            &m,
            inner.id,
            RestoreRequest {
                parent_id: Some(bin2.id),
                ..RestoreRequest::default()
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(r.parent_id, Some(bin2.id));
    assert_eq!(
        s.ancestors(&m, inner.id).await.unwrap(),
        vec![w.root, bin2.id]
    );

    // Purge: a live node is a conflict; on the team plan only admins purge.
    assert_eq!(code(s.purge(&o, bin2.id).await), "409");
    s.trash(&m, bin2.id, None).await.unwrap();
    assert_eq!(code(s.purge(&m, bin2.id).await), "403");
    let p = s.purge(&o, bin2.id).await.unwrap();
    assert!(p.change.seq.is_some());
    assert_eq!(code(s.get(&o, bin2.id).await), "404");
    assert_eq!(code(s.get(&o, inner.id).await), "404");
    // Empty trash: members purge nothing on a team plan; the owner purges the rest.
    s.trash(&m, bin.id, None).await.unwrap();
    assert_eq!(s.empty_trash(&m).await.unwrap().0, 0);
    let (n, last) = s.empty_trash(&o).await.unwrap();
    assert!(n >= 1);
    assert!(last.is_some());
    assert_eq!(code(s.get(&o, bin.id).await), "404");
}

/// The purge of expired trash (card FILES-SAFE, AUTHZ-5): only roots whose period is over, by the
/// time written at the trash and by the plan (team: 60 days for admins); the dry run deletes
/// nothing; the times are checked again at the purge of each root.
async fn expired_trash(w: &World, b: &dyn Backend) {
    use super::trash_sweep::{ExpiredTrash, TrashPurge, sweep};
    let m = w.user(w.member);
    let s = b.nodes();
    let days = time::Duration::days;
    let now = crate::now();
    let old = mk(b, &m, folder(w.root, "Expired")).await;
    let inner = mk(b, &m, file(old.id, "inner.txt")).await;
    let young = mk(b, &m, folder(w.root, "Not expired")).await;
    // Trashed under a plan with a shorter period than the plan has now.
    let longer = mk(b, &m, folder(w.root, "Longer plan")).await;
    for n in [&old, &young, &longer] {
        s.trash(&m, n.id, None).await.unwrap();
    }
    let nothing = ExpiredTrash::default();
    assert_eq!(s.purge_expired(w.a, 100, false).await.unwrap(), nothing);
    b.set_trash_times(w, old.id, now - days(61), now - days(1))
        .await;
    b.set_trash_times(w, young.id, now - days(59), now + days(1))
        .await;
    b.set_trash_times(w, longer.id, now - days(31), now - days(1))
        .await;

    let due = ExpiredTrash {
        due: 1,
        nodes: 2,
        ..nothing
    };
    assert_eq!(s.purge_expired(w.a, 100, true).await.unwrap(), due);
    assert_eq!(sweep(s, &[w.a, w.b], TrashPurge::Count).await, due);
    assert_eq!(sweep(s, &[w.a, w.b], TrashPurge::Off).await, nothing);
    assert_eq!(s.purge_expired(w.b, 100, false).await.unwrap(), nothing);
    assert_eq!(s.purge_expired(w.a, 0, false).await.unwrap(), due);
    assert!(s.get(&m, old.id).await.is_ok(), "nothing was deleted yet");

    // The purge of a root looks at the times again, whatever list it came from.
    for n in [&young, &longer] {
        assert_eq!(code(b.purge_expired_root(w, n.id).await), "409");
    }
    let before = b.events(w).await.len();
    let done = sweep(s, &[w.a, w.b], TrashPurge::On).await;
    assert_eq!(done, ExpiredTrash { purged: 1, ..due });
    assert_eq!(&b.events(w).await[before..], ["node.purged"]);
    assert_eq!(code(s.get(&m, old.id).await), "404");
    assert_eq!(code(s.get(&m, inner.id).await), "404");
    for n in [&young, &longer] {
        assert!(s.get(&m, n.id).await.unwrap().trashed_at.is_some());
    }
    assert_eq!(s.purge_expired(w.a, 100, false).await.unwrap(), nothing);

    // An item that went to the trash on its own, deep inside a folder that followed it, under a plan
    // with a longer period: the folder waits for it. A purge by a person does not.
    let outer = mk(b, &m, folder(w.root, "Outer")).await;
    let middle = mk(b, &m, folder(outer.id, "Middle")).await;
    let own = mk(b, &m, file(middle.id, "own.txt")).await;
    s.trash(&m, own.id, None).await.unwrap();
    s.trash(&m, outer.id, None).await.unwrap();
    b.set_trash_times(w, own.id, now - days(62), now + days(29))
        .await;
    b.set_trash_times(w, outer.id, now - days(61), now - days(1))
        .await;
    assert_eq!(s.purge_expired(w.a, 100, true).await.unwrap(), nothing);
    assert_eq!(s.purge_expired(w.a, 100, false).await.unwrap(), nothing);
    assert_eq!(code(b.purge_expired_root(w, outer.id).await), "409");
    assert!(s.get(&m, own.id).await.unwrap().trashed_at.is_some());
    // Both periods are over: one round takes both. The folder is the older one here, so the item is
    // gone with it.
    b.set_trash_times(w, own.id, now - days(62), now - days(1))
        .await;
    b.set_trash_times(w, outer.id, now - days(61), now - days(2))
        .await;
    let both = ExpiredTrash {
        due: 2,
        nodes: 3,
        purged: 1,
        ..nothing
    };
    assert_eq!(s.purge_expired(w.a, 100, false).await.unwrap(), both);
    for n in [&outer, &middle, &own] {
        assert_eq!(code(s.get(&m, n.id).await), "404");
    }
}

/// The trash by type (`listTrash` with `type`, card UI-3): typed nodes trashed on their own and
/// inside a trashed folder, each with its trashed root; only nodes inside a root that the caller
/// can manage; the type matches as a whole, ignoring case.
async fn trash_by_type(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let typed = |parent: NodeId, name: &str| NewTyped {
        parent_id: parent,
        name: name.to_string(),
        node_type: "database".into(),
        provider: "ruum.database".into(),
        manifest: serde_json::json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
        on_conflict: OnConflict::Fail,
    };
    let list = |ctx: Context, ty: &'static str| async move {
        let mut out = Vec::new();
        let mut cursor = None;
        loop {
            let p = b
                .nodes()
                .list_trash_of_type(
                    &ctx,
                    ty,
                    false,
                    PageRequest {
                        cursor,
                        limit: Some(1),
                    },
                )
                .await
                .unwrap();
            out.extend(p.items.into_iter().map(|t| (t.node.id, t.trash_root)));
            match p.next_cursor {
                Some(c) => cursor = Some(c),
                None => return out,
            }
        }
    };
    // A folder with a typed node and a file in it, and a typed node trashed on its own.
    let boxed = mk(b, &m, folder(w.root, "Trash by type")).await;
    let inner = s
        .create_typed(&m, typed(boxed.id, "Inner db"))
        .await
        .unwrap()
        .value;
    let deep = mk(b, &m, folder(boxed.id, "Deeper")).await;
    let deeper = s
        .create_typed(&m, typed(deep.id, "Deeper db"))
        .await
        .unwrap()
        .value;
    let note = mk(b, &m, file(boxed.id, "note.txt")).await;
    // A file whose MIME type reads like the type: only typed nodes are listed.
    let fake = mk(
        b,
        &m,
        NewNode {
            node_type: Some("database".into()),
            ..file(boxed.id, "fake.db")
        },
    )
    .await;
    let alone = s
        .create_typed(&m, typed(w.root, "Alone db"))
        .await
        .unwrap()
        .value;
    // The guest manages only "Deeper", not the folder that goes to the trash.
    w.grant(deep.id, Role::Manage, w.guest).await;
    assert!(
        list(m.clone(), "database")
            .await
            .iter()
            .all(|(id, _)| *id != inner.id)
    );
    s.trash(&m, boxed.id, None).await.unwrap();
    s.trash(&m, alone.id, None).await.unwrap();

    // Paged one by one: every node once, with its root; the file is not of the type.
    let seen = list(m.clone(), "DataBase").await;
    let ids: Vec<NodeId> = seen.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids.len(),
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        "a node twice: {ids:?}"
    );
    assert!(seen.contains(&(inner.id, boxed.id)), "{seen:?}");
    assert!(seen.contains(&(deeper.id, boxed.id)), "{seen:?}");
    assert!(seen.contains(&(alone.id, alone.id)), "{seen:?}");
    assert!(!ids.contains(&note.id) && !ids.contains(&boxed.id) && !ids.contains(&fake.id));
    // A part of a type is not a match.
    assert!(list(m.clone(), "data").await.is_empty());
    // The guest manages "Deeper db" but not its root: hidden. A viewer without access sees none.
    assert!(
        !list(w.user(w.guest), "database")
            .await
            .iter()
            .any(|(id, _)| *id == deeper.id)
    );
    assert!(list(w.user(w.viewer), "database").await.is_empty());
    // Tenant B sees none of A's; a member of A who claims tenant B neither.
    assert!(list(w.user(w.owner_b), "database").await.is_empty());
    assert!(
        list(w.in_tenant(w.b, w.member), "database")
            .await
            .is_empty()
    );
    // `all` is for tenant admins, as without `type`.
    assert_eq!(
        code(
            s.list_trash_of_type(&m, "database", true, PageRequest::default())
                .await
        ),
        "403"
    );
    assert!(
        s.list_trash_of_type(&w.user(w.owner), "database", true, PageRequest::default())
            .await
            .is_ok()
    );
    // Pages and cursors come only from nodes that the caller may see (Kimi review of UI-3): the
    // guest manages one trashed node between nodes it cannot see, and gets it on the first page,
    // without an empty page or a cursor that stands for a hidden node.
    let hidden_old = s
        .create_typed(&m, typed(w.root, "Hidden old"))
        .await
        .unwrap()
        .value;
    s.trash(&m, hidden_old.id, None).await.unwrap();
    let theirs = mk(b, &m, folder(w.root, "Guest managed")).await;
    w.grant(theirs.id, Role::Manage, w.guest).await;
    let visible = s
        .create_typed(&m, typed(theirs.id, "Guest db"))
        .await
        .unwrap()
        .value;
    s.trash(&m, visible.id, None).await.unwrap();
    let hidden_new = s
        .create_typed(&m, typed(w.root, "Hidden new"))
        .await
        .unwrap()
        .value;
    s.trash(&m, hidden_new.id, None).await.unwrap();
    let g = w.user(w.guest);
    let first = s
        .list_trash_of_type(
            &g,
            "database",
            false,
            PageRequest {
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    let ids: Vec<NodeId> = first.items.iter().map(|t| t.node.id).collect();
    assert_eq!(ids, vec![visible.id], "the guest's first page: {ids:?}");
    assert!(
        first.next_cursor.is_none(),
        "a cursor past the guest's only node"
    );
    assert_eq!(
        list(g.clone(), "database").await,
        vec![(visible.id, visible.id)]
    );

    // Restored with its folder: no longer in the trash.
    s.restore(&m, boxed.id, RestoreRequest::default())
        .await
        .unwrap();
    let after = list(m.clone(), "database").await;
    assert!(
        !after
            .iter()
            .any(|(id, _)| *id == inner.id || *id == deeper.id)
    );
    assert!(after.contains(&(alone.id, alone.id)));
}

/// Card LIM-1 (backlog T-133): the trash by type works with more trashed nodes than one call
/// checks. With a scan page of two, every caller pages through the same nodes as with the
/// default page, in the same order, each once; a page may be short or empty and still carry a
/// cursor; no call fails.
async fn trash_by_type_pages(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let typed = |parent: NodeId, name: &str| NewTyped {
        parent_id: parent,
        name: name.to_string(),
        node_type: "database".into(),
        provider: "ruum.database".into(),
        manifest: serde_json::json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
        on_conflict: OnConflict::Fail,
    };
    // Seven more trashed nodes; the guest manages one folder of two of them, in the middle.
    let guest_box = mk(b, &m, folder(w.root, "Paged guest box")).await;
    w.grant(guest_box.id, Role::Manage, w.guest).await;
    for i in 0..7 {
        let parent = if i == 3 || i == 4 {
            guest_box.id
        } else {
            w.root
        };
        let n = s
            .create_typed(&m, typed(parent, &format!("Paged db {i}")))
            .await
            .unwrap()
            .value;
        s.trash(&m, n.id, None).await.unwrap();
    }
    // Every page of a caller: the items of each page and whether it had a cursor.
    let pages = |ctx: Context, limit: u32| async move {
        let mut out: Vec<(Vec<NodeId>, bool)> = Vec::new();
        let mut cursor = None;
        for _ in 0..100 {
            let p = b
                .nodes()
                .list_trash_of_type(
                    &ctx,
                    "database",
                    false,
                    PageRequest {
                        cursor,
                        limit: Some(limit),
                    },
                )
                .await
                .unwrap();
            assert!(p.items.len() <= limit as usize);
            out.push((
                p.items.iter().map(|t| t.node.id).collect(),
                p.next_cursor.is_some(),
            ));
            match p.next_cursor {
                Some(c) => cursor = Some(c),
                None => return out,
            }
        }
        panic!("the pages never end");
    };
    let flat =
        |p: &[(Vec<NodeId>, bool)]| p.iter().flat_map(|(i, _)| i.clone()).collect::<Vec<_>>();
    for who in [w.member, w.guest, w.viewer, w.owner] {
        let full = flat(&pages(w.user(who), 1000).await);
        b.set_trash_scan_page(2);
        let paged = pages(w.user(who), 1).await;
        let small = pages(w.user(who), 3).await;
        b.set_trash_scan_page(rules::TRASH_SCAN_PAGE);
        assert_eq!(flat(&paged), full, "page of one, user {who:?}");
        assert_eq!(flat(&small), full, "page of three, user {who:?}");
        if who == w.guest {
            assert_eq!(
                full.len(),
                3,
                "the guest's own trashed node and the two in its box"
            );
            // Between the guest's nodes, pages end early with a cursor.
            assert!(
                paged.iter().any(|(items, more)| items.is_empty() && *more),
                "{paged:?}"
            );
        }
    }
}

async fn links(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let photos = mk(b, &m, folder(w.root, "Photos")).await;
    let pic = mk(b, &m, file(photos.id, "pic.jpg")).await;
    let album = mk(b, &m, folder(w.root, "Album")).await;
    w.grant(album.id, Role::View, w.guest).await;
    assert!(!w.sees(w.guest, pic.id).await);
    // A shortcut gives no access.
    let sc = mk(b, &m, link(album.id, "short", LinkKind::Shortcut, pic.id)).await;
    assert_eq!(sc.link_kind, Some(LinkKind::Shortcut));
    assert!(!w.sees(w.guest, pic.id).await);
    // A member link gives view to who can view the album.
    let ml = mk(b, &m, link(album.id, "member", LinkKind::Member, pic.id)).await;
    assert!(w.sees(w.guest, pic.id).await);
    // The guest (view) cannot make a member link of what it cannot share.
    let gfolder = mk(b, &m, folder(w.root, "GuestBox")).await;
    w.grant(gfolder.id, Role::Edit, w.viewer).await;
    w.grant(photos.id, Role::View, w.viewer).await;
    assert_eq!(
        code(
            s.create(
                &w.user(w.viewer),
                link(gfolder.id, "steal", LinkKind::Member, pic.id)
            )
            .await
        ),
        "403"
    );
    // A shortcut needs only view.
    assert!(
        s.create(
            &w.user(w.viewer),
            link(gfolder.id, "mine", LinkKind::Shortcut, pic.id)
        )
        .await
        .is_ok()
    );
    // Trashing the link ends the access; restoring brings it back.
    s.trash(&m, ml.id, None).await.unwrap();
    assert!(!w.sees(w.guest, pic.id).await);
    s.restore(&m, ml.id, RestoreRequest::default())
        .await
        .unwrap();
    assert!(w.sees(w.guest, pic.id).await);
    // A copy of the album by the viewer: member links become shortcuts (no share on pic).
    let copy = s
        .copy(
            &w.user(w.viewer),
            sc.id,
            CopyRequest {
                parent_id: gfolder.id,
                name: Some("copied".into()),
                on_conflict: OnConflict::Fail,
            },
        )
        .await;
    assert_eq!(code(copy), "404"); // the viewer cannot see the album
    let c = s
        .copy(
            &m,
            ml.id,
            CopyRequest {
                parent_id: gfolder.id,
                name: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(c.link_kind, Some(LinkKind::Member));
    // Purging the target leaves a broken link and drops the access.
    s.trash(&m, photos.id, None).await.unwrap();
    s.purge(&w.user(w.owner), photos.id).await.unwrap();
    assert!(!w.sees(w.guest, pic.id).await);
    assert_eq!(s.get(&m, ml.id).await.unwrap().link_target, Some(pic.id));
}

/// Member links never form a loop of `view` (`rules::member_link_loop`). Found by the property
/// test `authz::engine_agrees_with_the_model` (`tests/properties`): its shrunk case was a member
/// link in a folder inside the link's own target; every `view` check of the target by someone
/// without access then failed with "check is too deep" (SpiceDB: "max depth exceeded").
async fn member_link_loops(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.nodes();
    let refused = |r: Result<Written<Node>>| assert_eq!(code(r), "422");
    // The shrunk case: /T/F holds a member link to /T.
    let t = mk(b, &m, folder(w.root, "LoopT")).await;
    let f = mk(b, &m, folder(t.id, "F")).await;
    refused(s.create(&m, link(f.id, "up", LinkKind::Member, t.id)).await);
    refused(
        s.create(&m, link(t.id, "self", LinkKind::Member, t.id))
            .await,
    );
    assert!(!w.sees(w.guest, t.id).await);
    // A shortcut there is fine, and so is a member link from outside.
    mk(b, &m, link(f.id, "short", LinkKind::Shortcut, t.id)).await;
    let out = mk(b, &m, folder(w.root, "LoopOut")).await;
    let ml = mk(b, &m, link(out.id, "in", LinkKind::Member, t.id)).await;
    // Two links that chain back: /LoopOut holds a link to /T, so /T/F may not link to /LoopOut.
    refused(
        s.create(&m, link(f.id, "back", LinkKind::Member, out.id))
            .await,
    );
    // Moving the link into its target, or the folder of the link into the target.
    let mv = |parent: NodeId| MoveRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Rename,
        if_revision: None,
    };
    refused(s.move_node(&m, ml.id, mv(f.id)).await);
    refused(s.move_node(&m, out.id, mv(f.id)).await);
    assert!(!w.sees(w.guest, t.id).await);
    // A copy of the folder of the link into the target: the copied link is a shortcut.
    let c = s
        .copy(
            &m,
            out.id,
            CopyRequest {
                parent_id: f.id,
                name: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;
    let copied = s
        .list_children(&m, c.id, ChildOrder::Name, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0].link_kind, Some(LinkKind::Shortcut));
    // A restore into the target of a link that comes back with it.
    s.trash(&m, out.id, None).await.unwrap();
    refused(
        s.restore(
            &m,
            out.id,
            RestoreRequest {
                parent_id: Some(f.id),
                // F holds the copy of the same name.
                on_conflict: OnConflict::Rename,
                ..RestoreRequest::default()
            },
        )
        .await,
    );
    s.restore(&m, out.id, RestoreRequest::default())
        .await
        .unwrap();
    assert!(!w.sees(w.guest, t.id).await);
}

/// Moving or restoring a member link or a folder containing member links into another folder
/// requires `Permission::Share` on every existing (live or trashed) target, bounded by
/// `MAX_MOVE_MEMBER_LINKS`; a link to a purged typed-node tombstone writes no `collection` tuple.
async fn member_link_share_on_move_and_restore(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let o = w.user(w.owner);
    let g = w.user(w.guest);
    let s = b.nodes();
    let mv = |parent: NodeId| MoveRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Fail,
        if_revision: None,
    };
    let rs = |parent: NodeId| RestoreRequest {
        parent_id: Some(parent),
        ..RestoreRequest::default()
    };

    let priv_f = mk(b, &m, folder(w.root, "LinkSharePrivate")).await;
    let box_f = mk(b, &m, folder(w.root, "LinkShareBox")).await;
    let shared = mk(b, &m, folder(w.root, "LinkShareShared")).await;
    w.grant(box_f.id, Role::Manage, w.guest).await;
    w.grant(shared.id, Role::Edit, w.guest).await;
    w.grant(shared.id, Role::View, w.viewer).await;

    // Direct member link to a trashed target: restoring or moving it into another folder needs
    // `share` on the target, even while the target is in the trash.
    let t1 = mk(b, &m, file(priv_f.id, "t1.txt")).await;
    let l1 = mk(b, &m, link(box_f.id, "l1", LinkKind::Member, t1.id)).await;
    s.trash(&m, t1.id, None).await.unwrap();
    s.trash(&m, l1.id, None).await.unwrap();
    assert_eq!(code(s.restore(&g, l1.id, rs(shared.id)).await), "403");
    assert!(
        !w.authz
            .read(&ObjectRef::node(t1.id))
            .await
            .unwrap()
            .contains(&tuples::member_link(t1.id, shared.id))
    );
    w.grant(t1.id, Role::View, w.guest).await;
    assert_eq!(code(s.restore(&g, l1.id, rs(shared.id)).await), "403");
    assert!(
        !w.authz
            .read(&ObjectRef::node(t1.id))
            .await
            .unwrap()
            .contains(&tuples::member_link(t1.id, shared.id))
    );
    // The same caller restores it once the right is there.
    w.grant(t1.id, Role::Manage, w.guest).await;
    s.restore(&g, l1.id, rs(shared.id)).await.unwrap();
    assert!(
        w.authz
            .read(&ObjectRef::node(t1.id))
            .await
            .unwrap()
            .contains(&tuples::member_link(t1.id, shared.id))
    );
    s.move_node(&m, l1.id, mv(box_f.id)).await.unwrap();
    w.revoke(t1.id, Role::Manage, w.guest).await;
    assert_eq!(code(s.move_node(&g, l1.id, mv(shared.id)).await), "403");
    assert!(
        !w.authz
            .read(&ObjectRef::node(t1.id))
            .await
            .unwrap()
            .contains(&tuples::member_link(t1.id, shared.id))
    );
    w.grant(t1.id, Role::Manage, w.guest).await;
    s.move_node(&g, l1.id, mv(shared.id)).await.unwrap();
    s.restore(&m, t1.id, RestoreRequest::default())
        .await
        .unwrap();
    assert!(w.sees(w.viewer, t1.id).await);
    w.revoke(t1.id, Role::Manage, w.guest).await;
    w.revoke(t1.id, Role::View, w.guest).await;

    // Folder holding a member link: moving or restoring the folder into another folder needs
    // `share` on every member-link target inside its subtree.
    let t2 = mk(b, &m, file(priv_f.id, "t2.txt")).await;
    let sub = mk(b, &m, folder(box_f.id, "SubWithLink")).await;
    let _l2 = mk(b, &m, link(sub.id, "l2", LinkKind::Member, t2.id)).await;
    assert_eq!(code(s.move_node(&g, sub.id, mv(shared.id)).await), "403");
    assert!(!w.sees(w.viewer, t2.id).await);
    s.trash(&g, sub.id, None).await.unwrap();
    assert_eq!(code(s.restore(&g, sub.id, rs(shared.id)).await), "403");
    assert!(!w.sees(w.viewer, t2.id).await);
    w.grant(t2.id, Role::Manage, w.guest).await;
    s.restore(&g, sub.id, rs(shared.id)).await.unwrap();
    assert!(w.sees(w.viewer, t2.id).await);

    // Purged typed-node target: restoring a member link to a purged typed node writes no
    // `collection` tuple even while the tombstone waits for its `purged` hook delivery.
    let _ = drain(b).await;
    let db = s
        .create_typed(
            &m,
            NewTyped {
                parent_id: priv_f.id,
                name: "TombTarget".into(),
                node_type: "database".into(),
                provider: "ruum.database".into(),
                manifest: serde_json::json!({
                    "engine": "sqlite",
                    "version": "3",
                    "plan": "shared-small"
                }),
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;
    let ldb = mk(b, &m, link(box_f.id, "ldb", LinkKind::Member, db.id)).await;
    s.trash(&m, ldb.id, None).await.unwrap();
    s.trash(&m, db.id, None).await.unwrap();
    s.purge(&o, db.id).await.unwrap();
    s.restore(&m, ldb.id, rs(shared.id)).await.unwrap();
    assert!(
        w.authz
            .read(&ObjectRef::node(db.id))
            .await
            .unwrap()
            .iter()
            .all(|r| r.relation != "collection")
    );
    let _ = drain(b).await;

    // An agent carries links only to targets inside its scope, also when its person may share the
    // others.
    let agent = Context {
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::Agent,
                id: crate::ids::PrincipalId(uuid::Uuid::now_v7()),
            },
            on_behalf_of: Some(w.member),
        },
        scope: Some(crate::authz::Scope {
            subtree: Some(box_f.id),
            max_role: Role::Manage,
            expires_at: None,
        }),
        ..m.clone()
    };
    let into = mk(b, &m, folder(box_f.id, "AgentInto")).await;
    let holds = mk(b, &m, folder(box_f.id, "AgentHolds")).await;
    let inside = mk(b, &m, file(box_f.id, "inside.txt")).await;
    let outside = mk(b, &m, file(priv_f.id, "outside.txt")).await;
    mk(b, &m, link(holds.id, "in", LinkKind::Member, inside.id)).await;
    let lo = mk(b, &m, link(holds.id, "out", LinkKind::Member, outside.id)).await;
    assert_eq!(
        code(s.move_node(&agent, holds.id, mv(into.id)).await),
        "403"
    );
    s.move_node(&m, lo.id, mv(box_f.id)).await.unwrap();
    s.move_node(&agent, holds.id, mv(into.id)).await.unwrap();

    // Bound on member links checked when moving or restoring a subtree into another folder.
    let bounded = mk(b, &m, folder(box_f.id, "BoundedLinks")).await;
    for i in 0..3 {
        let tg = mk(b, &m, file(priv_f.id, &format!("bt{i}.txt"))).await;
        mk(
            b,
            &m,
            link(bounded.id, &format!("bl{i}"), LinkKind::Member, tg.id),
        )
        .await;
    }
    b.set_max_move_member_links(2);
    assert_eq!(
        code(s.move_node(&m, bounded.id, mv(shared.id)).await),
        "422"
    );
    s.trash(&m, bounded.id, None).await.unwrap();
    assert_eq!(code(s.restore(&m, bounded.id, rs(shared.id)).await), "422");
    // Exactly as many links as the bound are carried.
    b.set_max_move_member_links(3);
    s.restore(&m, bounded.id, rs(shared.id)).await.unwrap();
    s.move_node(&m, bounded.id, mv(box_f.id)).await.unwrap();
    b.set_max_move_member_links(rules::MAX_MOVE_MEMBER_LINKS);
}

/// Large moves, restores and copies have a limit per person and per space (`large`); small ones and
/// a restore to the old place do not.
async fn large_operations_have_a_limit(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let o = w.user(w.owner);
    let g = w.user(w.guest);
    let s = b.nodes();
    let mv = |parent: NodeId, if_revision| MoveRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Fail,
        if_revision,
    };
    let cp = |parent: NodeId| CopyRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Rename,
    };
    let rs = |parent_id| RestoreRequest {
        parent_id,
        ..RestoreRequest::default()
    };
    let from = mk(b, &m, folder(w.root, "LargeFrom")).await;
    let to = mk(b, &m, folder(w.root, "LargeTo")).await;
    let many = mk(b, &m, folder(from.id, "Many")).await;
    let few = mk(b, &m, folder(from.id, "Few")).await;
    let mut targets = Vec::new();
    for i in 0..3 {
        let t = mk(b, &m, file(from.id, &format!("lt{i}"))).await;
        let name = format!("ll{i}");
        mk(b, &m, link(many.id, &name, LinkKind::Member, t.id)).await;
        if i < 2 {
            mk(b, &m, link(few.id, &name, LinkKind::Member, t.id)).await;
        }
        targets.push(t.id);
    }
    let turns = b.large_turns();
    turns.set_from(2);
    let agent = Context {
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::Agent,
                id: crate::ids::PrincipalId(uuid::Uuid::now_v7()),
            },
            on_behalf_of: Some(w.member),
        },
        scope: Some(crate::authz::Scope {
            subtree: Some(w.root),
            max_role: Role::Manage,
            expires_at: None,
        }),
        ..m.clone()
    };

    // While a large operation of the person runs, another one is refused and changes nothing.
    let running = turns.take(&m, 3).unwrap();
    assert!(running.is_some());
    let events = b.events(w).await.len();
    for ctx in [&m, &agent] {
        let Err(Error::Api(e)) = s.move_node(ctx, many.id, mv(to.id, None)).await else {
            panic!("the move is not refused");
        };
        assert_eq!(e.code, ErrorCode::RateLimited);
        assert!(e.retry_after.is_some_and(|secs| secs > 0));
        assert_eq!(code(s.copy(ctx, many.id, cp(to.id)).await), "429");
    }
    assert_eq!(b.events(w).await.len(), events);
    assert_eq!(s.get(&m, many.id).await.unwrap().parent_id, Some(from.id));
    // An old revision is refused before any of that work.
    let old = s.get(&m, many.id).await.unwrap().revision - 1;
    assert_eq!(
        code(s.move_node(&m, many.id, mv(to.id, Some(old))).await),
        "412"
    );
    // Small operations go on.
    s.move_node(&m, few.id, mv(to.id, None)).await.unwrap();
    s.copy(&m, targets[0], cp(to.id)).await.unwrap();
    // A copy of one revision only.
    let now = s.get(&m, targets[0]).await.unwrap().revision;
    let copy_of = |rev| s.copy_admitted_if_revision(&m, targets[0], cp(to.id), None, Some(rev));
    assert_eq!(code(copy_of(now + 1).await), "412");
    copy_of(now).await.unwrap();
    // A restore into another folder is refused; one to the old place is not.
    s.trash(&m, many.id, None).await.unwrap();
    assert_eq!(code(s.restore(&m, many.id, rs(Some(to.id))).await), "429");
    s.restore(&m, many.id, rs(None)).await.unwrap();

    // Another person has a place of their own, and gives it back at the end.
    s.move_node(&o, many.id, mv(to.id, None)).await.unwrap();
    let second = turns.take(&o, 3).unwrap();
    assert!(second.is_some());
    // Now the space is full, for a third person too.
    w.grant(from.id, Role::Manage, w.guest).await;
    w.grant(to.id, Role::Manage, w.guest).await;
    assert_eq!(code(s.copy(&g, many.id, cp(to.id)).await), "429");
    drop((running, second));
    s.copy(&g, many.id, cp(to.id)).await.unwrap();
    s.move_node(&m, many.id, mv(from.id, None)).await.unwrap();
    s.trash(&m, many.id, None).await.unwrap();
    s.restore(&m, many.id, rs(Some(to.id))).await.unwrap();
    // An operation that is refused for its targets gives its place back too.
    let third = mk(b, &m, folder(w.root, "LargeThird")).await;
    w.grant(third.id, Role::Edit, w.guest).await;
    w.revoke(from.id, Role::Manage, w.guest).await;
    for _ in 0..2 {
        assert_eq!(
            code(s.move_node(&g, many.id, mv(third.id, None)).await),
            "403"
        );
    }
    let last = turns.take(&g, 3).unwrap();
    assert!(last.is_some());
    drop(last);

    // Work of several steps asks for its place first, with the right that its operation needs.
    let hidden = mk(b, &m, folder(w.root, "LargeHidden")).await;
    for work in [LargeWork::Move, LargeWork::Copy] {
        assert_eq!(code(s.admit(&g, hidden.id, work).await), "404", "{work:?}");
        let running = turns.take(&m, 3).unwrap();
        assert_eq!(code(s.admit(&m, many.id, work).await), "429", "{work:?}");
        assert!(!s.admit(&m, targets[0], work).await.unwrap().is_large());
        drop(running);
    }
    // The one place is enough for a copy and a move, one after another, and is held until the end.
    let held = s.admit(&m, many.id, LargeWork::Copy).await.unwrap();
    assert!(held.is_large());
    s.copy_admitted(&m, many.id, cp(to.id), Some(&held))
        .await
        .unwrap();
    s.move_admitted(&m, many.id, mv(from.id, None), Some(&held))
        .await
        .unwrap();
    assert_eq!(code(s.copy(&m, many.id, cp(to.id)).await), "429");
    drop(held);
    // A move is admitted for a node in the trash too: an undo restores it first.
    s.trash(&m, many.id, None).await.unwrap();
    let held = s.admit(&m, many.id, LargeWork::Move).await.unwrap();
    assert!(held.is_large());
    drop(held);
    assert_eq!(code(s.admit(&m, many.id, LargeWork::Copy).await), "404");
    s.restore(&m, many.id, rs(None)).await.unwrap();
    turns.set_from(large::LARGE_FROM);
}

/// `inside` answers for many nodes what `ancestors` answers for each: the root, what is below it,
/// live or in the trash, and nothing of another tenant.
async fn inside_answers_for_many_nodes(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let ob = w.user(w.owner_b);
    let s = b.nodes();
    let top = mk(b, &m, folder(w.root, "InsideTop")).await;
    let mid = mk(b, &m, folder(top.id, "Mid")).await;
    let deep = mk(b, &m, folder(mid.id, "Deep")).await;
    let leaf = mk(b, &m, file(deep.id, "leaf")).await;
    let twin = mk(b, &m, file(deep.id, "twin")).await;
    let gone = mk(b, &m, file(mid.id, "gone")).await;
    s.trash(&m, gone.id, None).await.unwrap();
    let beside = mk(b, &m, folder(w.root, "InsideBeside")).await;
    let other = mk(b, &m, file(beside.id, "other")).await;
    // A link below the folder does not bring its target into it.
    mk(b, &m, link(deep.id, "to other", LinkKind::Member, other.id)).await;
    let missing = NodeId::new();
    let all = [
        leaf.id, other.id, top.id, gone.id, missing, twin.id, w.root, mid.id, leaf.id, beside.id,
        w.root_b,
    ];
    let set = |ids: &[NodeId]| ids.iter().copied().collect::<HashSet<NodeId>>();
    let below = set(&[leaf.id, top.id, gone.id, twin.id, mid.id]);
    assert_eq!(s.inside(&m, top.id, &all).await.unwrap(), below);
    let below = set(&[leaf.id, twin.id]);
    assert_eq!(s.inside(&m, deep.id, &all).await.unwrap(), below);
    let mut every = set(&all);
    every.remove(&missing);
    every.remove(&w.root_b);
    assert_eq!(s.inside(&m, w.root, &all).await.unwrap(), every);
    assert!(s.inside(&m, top.id, &[]).await.unwrap().is_empty());
    assert!(s.inside(&ob, top.id, &all).await.unwrap().is_empty());
}

/// Card TREE-1, AUTHZ-1: a folder with two member links to one target, and more nodes than one
/// engine write takes. The engine of the suite has SpiceDB's limits, so a store that sends one
/// long write, or one relationship twice, fails here.
async fn long_writes_and_twin_links(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let o = w.user(w.owner);
    let s = b.nodes();
    let copy_into = |parent: NodeId| CopyRequest {
        parent_id: parent,
        name: None,
        on_conflict: OnConflict::Rename,
    };
    let g = mk(b, &m, folder(w.root, "LongG")).await;
    let target = mk(b, &m, file(g.id, "x")).await;
    let twins = mk(b, &m, folder(g.id, "Twins")).await;
    w.grant(twins.id, Role::View, w.guest).await;
    for name in ["one", "two"] {
        mk(b, &m, link(twins.id, name, LinkKind::Member, target.id)).await;
    }
    assert!(w.sees(w.guest, target.id).await);
    let copy = s.copy(&m, twins.id, copy_into(g.id)).await.unwrap().value;
    s.trash(&m, twins.id, None).await.unwrap();
    assert!(!w.sees(w.guest, target.id).await);
    s.restore(&m, twins.id, RestoreRequest::default())
        .await
        .unwrap();
    assert!(w.sees(w.guest, target.id).await);
    // The copy goes for good; the links of the first folder still count.
    s.trash(&m, copy.id, None).await.unwrap();
    s.purge(&o, copy.id).await.unwrap();
    assert!(w.sees(w.guest, target.id).await);

    // 16 folders with 32 files: 529 nodes with the root folder, and two tuples each.
    let big = mk(b, &m, folder(w.root, "LongBig")).await;
    let shelf = mk(b, &m, folder(big.id, "Shelf")).await;
    for i in 0..32 {
        mk(b, &m, file(shelf.id, &format!("f{i}"))).await;
    }
    for _ in 1..16 {
        s.copy(&m, shelf.id, copy_into(big.id)).await.unwrap();
    }
    let copy = s.copy(&m, big.id, copy_into(g.id)).await.unwrap().value;
    w.grant(copy.id, Role::View, w.guest).await;
    let shelves = s
        .list_children(&m, copy.id, ChildOrder::Name, PageRequest::default())
        .await
        .unwrap()
        .items;
    assert_eq!(shelves.len(), 16);
    for f in &shelves {
        assert!(w.sees(w.guest, f.id).await);
    }
    s.trash(&m, copy.id, None).await.unwrap();
    s.purge(&o, copy.id).await.unwrap();
    for f in &shelves {
        assert!(!w.sees(w.guest, f.id).await);
        let left = w.authz.read(&ObjectRef::node(f.id)).await.unwrap();
        assert!(left.is_empty(), "{left:?}");
    }
}

async fn isolation(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let ob = w.user(w.owner_b);
    let s = b.nodes();
    let secret = mk(b, &m, file(w.root, "secret.txt")).await;
    assert_eq!(code(s.get(&ob, secret.id).await), "404");
    assert_eq!(code(s.create(&ob, file(secret.id, "x")).await), "404");
    assert_eq!(code(s.create(&ob, file(w.root, "x")).await), "404");
    assert_eq!(
        code(
            s.create(&ob, link(w.root_b, "l", LinkKind::Shortcut, secret.id))
                .await
        ),
        "404"
    );
    assert_eq!(code(s.ancestors(&ob, secret.id).await), "404");
    assert_eq!(code(s.ancestor_nodes(&ob, secret.id).await), "404");
    assert_eq!(code(s.is_trashed(&ob, secret.id).await), "404");
    assert_eq!(code(s.trash(&ob, secret.id, None).await), "404");
    assert_eq!(
        code(
            s.move_node(
                &ob,
                secret.id,
                MoveRequest {
                    parent_id: w.root_b,
                    name: None,
                    on_conflict: OnConflict::Fail,
                    if_revision: None
                }
            )
            .await
        ),
        "404"
    );
    // A member of A who claims tenant B with A's node: the store filters by tenant.
    let m_in_b = w.in_tenant(w.b, w.member);
    assert_eq!(code(s.get(&m_in_b, secret.id).await), "404");
    assert!(names(b, &ob, w.root_b).await.is_empty());
    let hits = b
        .search()
        .by_name(
            &ob,
            SearchQuery {
                q: Some("secret".into()),
                ..SearchQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(hits.items.is_empty());
}

async fn tags(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let o = w.user(w.owner);
    let t = b.tags();
    let shelf = mk(b, &m, folder(w.root, "Shelf")).await;
    let book = mk(b, &m, file(shelf.id, "book.txt")).await;
    let hidden = mk(b, &m, file(w.root, "hidden.txt")).await;
    let garden = t
        .create(&m, "Garden".into(), Some("#3B82F6".into()))
        .await
        .unwrap();
    assert!(garden.change.seq.is_none());
    let garden = garden.value;
    assert_eq!(garden.color.as_deref(), Some("#3b82f6"));
    assert_eq!(code(t.create(&m, "garden".into(), None).await), "409");
    assert_eq!(
        code(t.create(&m, "x".into(), Some("blue".into())).await),
        "422"
    );
    assert_eq!(
        code(t.create(&w.user(w.guest), "g".into(), None).await),
        "403"
    );
    let secret = t.create(&m, "Secret".into(), None).await.unwrap().value;

    let a = t.attach(&m, book.id, garden.id).await.unwrap();
    assert!(a.change.seq.is_some());
    assert!(
        t.attach(&m, book.id, garden.id)
            .await
            .unwrap()
            .change
            .seq
            .is_none()
    );
    t.attach(&m, hidden.id, secret.id).await.unwrap();
    assert_eq!(
        t.tags_of(&m, book.id)
            .await
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        vec![garden.id]
    );
    let with = t
        .nodes_with(&m, garden.id, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(with.items.len(), 1);
    assert_eq!(with.items[0].my_role, Some(Role::Manage));

    // A guest sees only the tags on nodes it can see.
    let g = w.user(w.guest);
    assert_eq!(code(t.get(&g, garden.id).await), "404");
    w.grant(shelf.id, Role::View, w.guest).await;
    assert_eq!(t.get(&g, garden.id).await.unwrap().id, garden.id);
    assert_eq!(code(t.get(&g, secret.id).await), "404");
    let listed: Vec<TagId> = t
        .list(&g, PageRequest::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|x| x.id)
        .collect();
    assert_eq!(listed, vec![garden.id]);
    assert_eq!(code(t.attach(&g, book.id, secret.id).await), "403");
    assert_eq!(
        code(
            t.update(
                &g,
                garden.id,
                TagInput {
                    name: Some("x".into()),
                    color: None
                }
            )
            .await
        ),
        "403"
    );
    // Members see all tags, in name order, with paging.
    let p1 = t
        .list(
            &m,
            PageRequest {
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(p1.items[0].id, garden.id);
    let p2 = t
        .list(
            &m,
            PageRequest {
                cursor: p1.next_cursor,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(p2.items[0].id, secret.id);

    // Update: rename and remove the color.
    let u = t
        .update(
            &m,
            garden.id,
            TagInput {
                name: Some("Gardening".into()),
                color: Some(None),
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(u.name, "Gardening");
    assert_eq!(u.color, None);
    assert_eq!(
        code(
            t.update(
                &m,
                garden.id,
                TagInput {
                    name: Some("SECRET".into()),
                    color: None
                }
            )
            .await
        ),
        "409"
    );
    // Detach, and detach again (a no-op).
    assert!(
        t.detach(&m, book.id, garden.id)
            .await
            .unwrap()
            .change
            .seq
            .is_some()
    );
    assert!(
        t.detach(&m, book.id, garden.id)
            .await
            .unwrap()
            .change
            .seq
            .is_none()
    );
    t.attach(&m, book.id, garden.id).await.unwrap();
    // Guests and scoped agents attach or detach only tags they can see; another tag is 404.
    let guest_box = mk(b, &m, folder(w.root, "TagGuestBox")).await;
    let doc = mk(b, &m, file(guest_box.id, "doc.txt")).await;
    w.grant(guest_box.id, Role::Edit, w.guest).await;
    assert_eq!(code(t.attach(&g, doc.id, secret.id).await), "404");
    assert_eq!(code(t.detach(&g, doc.id, secret.id).await), "404");
    assert!(t.tags_of(&g, doc.id).await.unwrap().is_empty());
    t.attach(&g, doc.id, garden.id).await.unwrap();
    assert_eq!(
        t.tags_of(&g, doc.id)
            .await
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        vec![garden.id]
    );
    t.detach(&g, doc.id, garden.id).await.unwrap();
    let scoped = Context {
        tenant: w.a,
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::Agent,
                id: crate::ids::PrincipalId(uuid::Uuid::now_v7()),
            },
            on_behalf_of: Some(w.member),
        },
        scope: Some(crate::authz::Scope {
            subtree: Some(guest_box.id),
            max_role: Role::Edit,
            expires_at: None,
        }),
        idempotency_key: None,
    };
    assert_eq!(code(t.attach(&scoped, doc.id, secret.id).await), "404");
    assert_eq!(code(t.detach(&scoped, doc.id, secret.id).await), "404");
    assert!(t.tags_of(&scoped, doc.id).await.unwrap().is_empty());
    // An agent uses a tag that it made, also while the tag is on no node: attach, attach again
    // and detach again (no-ops), attach once more.
    let own = t
        .create(&scoped, "AgentMade".into(), None)
        .await
        .unwrap()
        .value;
    let wrote = |r: Result<Written<()>>| r.unwrap().change.seq.is_some();
    assert!(!wrote(t.detach(&scoped, doc.id, own.id).await));
    for _ in 0..2 {
        assert!(wrote(t.attach(&scoped, doc.id, own.id).await));
        assert!(!wrote(t.attach(&scoped, doc.id, own.id).await));
        assert!(wrote(t.detach(&scoped, doc.id, own.id).await));
        assert!(!wrote(t.detach(&scoped, doc.id, own.id).await));
    }
    // Only on nodes that it may edit, and another agent of the same person does not reach it.
    assert_eq!(code(t.attach(&scoped, book.id, own.id).await), "404");
    let other_agent = Context {
        actor: Actor {
            actor: crate::actor::PrincipalRef {
                kind: crate::actor::PrincipalKind::Agent,
                id: crate::ids::PrincipalId(uuid::Uuid::now_v7()),
            },
            ..scoped.actor
        },
        ..scoped.clone()
    };
    assert_eq!(code(t.attach(&other_agent, doc.id, own.id).await), "404");
    assert_eq!(code(t.detach(&other_agent, doc.id, own.id).await), "404");
    // A tag of its own person that is on no node is hidden from the agent as well.
    let persons = t.create(&m, "PersonMade".into(), None).await.unwrap().value;
    let text = |r: Result<Written<()>>| match r {
        Err(Error::Api(e)) => (e.code, e.message, e.hint),
        other => panic!("not refused: {other:?}"),
    };
    let no_tag = text(t.attach(&scoped, doc.id, TagId::new()).await);
    assert_eq!(no_tag.0, ErrorCode::NotFound);
    assert_eq!(text(t.attach(&scoped, doc.id, persons.id).await), no_tag);
    assert_eq!(text(t.detach(&scoped, doc.id, persons.id).await), no_tag);
    // Somebody uses the agent's tag on an item that the agent does not see, live or in the trash:
    // the tag is hidden from the agent like any other. Without that use it is there again.
    t.attach(&m, hidden.id, own.id).await.unwrap();
    assert_eq!(text(t.attach(&scoped, doc.id, own.id).await), no_tag);
    assert_eq!(text(t.detach(&scoped, doc.id, own.id).await), no_tag);
    b.nodes().trash(&m, hidden.id, None).await.unwrap();
    assert_eq!(text(t.attach(&scoped, doc.id, own.id).await), no_tag);
    b.nodes()
        .restore(&m, hidden.id, RestoreRequest::default())
        .await
        .unwrap();
    t.detach(&m, hidden.id, own.id).await.unwrap();
    // On an item that the agent sees too, it is a tag in the agent's own list: the rule for every
    // visible tag holds, whoever made it.
    assert!(wrote(t.attach(&scoped, doc.id, own.id).await));
    t.attach(&m, hidden.id, own.id).await.unwrap();
    assert_eq!(t.get(&scoped, own.id).await.unwrap().id, own.id);
    // The last item in the agent's sight goes: hidden again.
    assert!(wrote(t.detach(&scoped, doc.id, own.id).await));
    assert_eq!(text(t.attach(&scoped, doc.id, own.id).await), no_tag);
    t.detach(&m, hidden.id, own.id).await.unwrap();
    // An item that the agent sees does not hide it, also in the trash.
    let old = mk(b, &m, file(guest_box.id, "old.txt")).await;
    assert!(wrote(t.attach(&scoped, old.id, own.id).await));
    b.nodes().trash(&m, old.id, None).await.unwrap();
    assert!(wrote(t.attach(&scoped, doc.id, own.id).await));
    assert!(wrote(t.detach(&scoped, doc.id, own.id).await));
    // Tenant B never sees A's tags.
    let ob = w.user(w.owner_b);
    assert_eq!(code(t.get(&ob, garden.id).await), "404");
    assert_eq!(code(t.attach(&ob, book.id, garden.id).await), "404");
    assert!(
        t.list(&ob, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // Delete: only admins and the creator.
    assert_eq!(code(t.delete(&w.user(w.guest), garden.id).await), "403");
    t.delete(&o, secret.id).await.unwrap();
    t.delete(&o, own.id).await.unwrap();
    t.delete(&o, persons.id).await.unwrap();
    assert_eq!(code(t.get(&m, secret.id).await), "404");
    t.delete(&m, garden.id).await.unwrap();
    assert!(t.tags_of(&m, book.id).await.unwrap().is_empty());
}

async fn search(w: &World, b: &dyn Backend) {
    let m = w.user(w.member);
    let s = b.search();
    let garden = mk(b, &m, folder(w.root, "Garden plans")).await;
    let exact = mk(b, &m, file(garden.id, "garden")).await;
    let _other = mk(b, &m, file(garden.id, "my garden notes.txt")).await;
    let _private = mk(b, &m, file(w.root, "garden secret.txt")).await;
    let q = |q: &str| SearchQuery {
        q: Some(q.into()),
        ..SearchQuery::default()
    };
    let hits = s.by_name(&m, q("GARDEN")).await.unwrap();
    assert_eq!(hits.items.len(), 4);
    assert_eq!(hits.items[0].node.id, exact.id);
    assert_eq!(hits.items[0].path, "/Garden plans/garden");
    assert_eq!(hits.items[0].node.my_role, Some(Role::Manage));
    // Within a folder, by kind.
    let within = s
        .by_name(
            &m,
            SearchQuery {
                within: Some(garden.id),
                ..q("garden")
            },
        )
        .await
        .unwrap();
    assert_eq!(within.items.len(), 2);
    let folders = s
        .by_name(
            &m,
            SearchQuery {
                kind: Some(NodeKind::Folder),
                ..q("garden")
            },
        )
        .await
        .unwrap();
    assert_eq!(folders.items.len(), 1);
    // Paging.
    let p1 = s
        .by_name(
            &m,
            SearchQuery {
                page: PageRequest {
                    cursor: None,
                    limit: Some(3),
                },
                ..q("garden")
            },
        )
        .await
        .unwrap();
    assert_eq!(p1.items.len(), 3);
    let p2 = s
        .by_name(
            &m,
            SearchQuery {
                page: PageRequest {
                    cursor: p1.next_cursor.clone(),
                    limit: Some(3),
                },
                ..q("garden")
            },
        )
        .await
        .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert!(p2.next_cursor.is_none());
    // A guest with view on the folder finds only what it can see; paths start at what it sees.
    w.grant(garden.id, Role::View, w.viewer).await;
    let v = s.by_name(&w.user(w.viewer), q("garden")).await.unwrap();
    assert_eq!(v.items.len(), 3);
    assert!(v.items.iter().all(|h| h.path.starts_with("/Garden plans")));
    // `within` a folder the caller cannot see: nothing.
    let none = s
        .by_name(
            &w.user(w.guest),
            SearchQuery {
                within: Some(garden.id),
                ..q("garden")
            },
        )
        .await
        .unwrap();
    assert!(none.items.is_empty());
    assert_eq!(code(s.by_name(&m, q("")).await), "422");
    // Special characters are literal.
    assert!(s.by_name(&m, q("%")).await.unwrap().items.is_empty());

    // The `type` filter (decision 0003-7): `Node.type`, ignoring case, exact or a prefix that
    // ends in `/`; `q` may be left out when `type`, `tag` or `within` is given.
    let docs = mk(b, &m, folder(w.root, "Typed docs")).await;
    let typed = |parent: NodeId, name: &str, t: &str| NewNode {
        node_type: Some(t.into()),
        ..file(parent, name)
    };
    let pdf = mk(b, &m, typed(docs.id, "REPORT.PDF", "application/pdf")).await;
    let pdf2 = mk(b, &m, typed(docs.id, "a.pdf", "Application/PDF")).await;
    let _tips = mk(b, &m, typed(docs.id, "pdf-tips.txt", "text/plain")).await;
    let png = mk(b, &m, typed(docs.id, "b.png", "image/png")).await;
    let jpg = mk(b, &m, typed(w.root, "c.jpg", "image/jpeg")).await;
    let by_type = |t: &str| SearchQuery {
        node_type: Some(t.into()),
        ..SearchQuery::default()
    };
    let ids = |p: crate::paging::Page<crate::search::SearchHit>| {
        p.items.into_iter().map(|h| h.node.id).collect::<Vec<_>>()
    };
    // Ordered by name without q.
    assert_eq!(
        ids(s.by_name(&m, by_type("application/pdf")).await.unwrap()),
        vec![pdf2.id, pdf.id]
    );
    assert_eq!(
        ids(s.by_name(&m, by_type("image/")).await.unwrap()),
        vec![png.id, jpg.id]
    );
    assert_eq!(
        ids(s
            .by_name(
                &m,
                SearchQuery {
                    within: Some(docs.id),
                    ..by_type("IMAGE/")
                }
            )
            .await
            .unwrap()),
        vec![png.id]
    );
    // `type` and `q` together; the prefix needs the slash.
    assert_eq!(
        ids(s
            .by_name(
                &m,
                SearchQuery {
                    q: Some("report".into()),
                    ..by_type("application/pdf")
                }
            )
            .await
            .unwrap()),
        vec![pdf.id]
    );
    assert!(
        s.by_name(&m, by_type("image"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // `within` alone lists the subtree.
    let all_docs = s
        .by_name(
            &m,
            SearchQuery {
                within: Some(docs.id),
                ..SearchQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(all_docs.items.len(), 4);
    // No filter at all, or an empty type: 422. A guest finds no node it cannot see.
    assert_eq!(code(s.by_name(&m, SearchQuery::default()).await), "422");
    assert_eq!(code(s.by_name(&m, by_type(" ")).await), "422");
    assert!(
        s.by_name(&w.user(w.guest), by_type("application/pdf"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

/// All filtered lists use bounded paging (`paging::scan_page`) with sealed cursors bound to
/// `(op, tenant, actor)`: cursors never expose hidden node IDs or offsets, and old unsealed
/// cursors return `400 bad_request`.
async fn sealed_cursors_and_bounded_paging(w: &World, b: &dyn Backend) {
    use base64::Engine as _;
    let m = w.user(w.member);
    let g = w.user(w.guest);
    let v = w.user(w.viewer);
    let s = b.nodes();
    let t = b.tags();
    let sr = b.search();

    let assert_hides = |cursor: &crate::paging::Cursor, hidden: &[NodeId]| {
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(cursor.0.as_bytes())
            .unwrap_or_default();
        for id in hidden {
            let text = id.0.to_string();
            assert!(!cursor.0.contains(&text), "the cursor names {text}");
            assert!(
                !decoded.windows(text.len()).any(|w| w == text.as_bytes()),
                "the cursor names {text}"
            );
            assert!(
                !decoded.windows(16).any(|w| w == id.0.as_bytes()),
                "the cursor holds the bytes of {text}"
            );
        }
    };

    // 1. `list_trash`: viewer manages only one trashed root; hidden trashed roots produce no
    // trailing cursor under the default budget, and bounded early-stop cursors stay sealed and
    // bound to the caller.
    let priv_f = mk(b, &m, folder(w.root, "CursorPriv")).await;
    let guest_f = mk(b, &m, folder(w.root, "CursorGuest")).await;
    w.grant(guest_f.id, Role::View, w.guest).await;
    w.grant(guest_f.id, Role::Manage, w.viewer).await;
    let mut hidden_trash = Vec::new();
    for i in 0..3 {
        let f = mk(b, &m, file(priv_f.id, &format!("ht{i}.txt"))).await;
        s.trash(&m, f.id, None).await.unwrap();
        hidden_trash.push(f.id);
    }
    let vis_trash = mk(b, &m, file(guest_f.id, "gt.txt")).await;
    s.trash(&m, vis_trash.id, None).await.unwrap();

    let first = s
        .list_trash(
            &v,
            false,
            PageRequest {
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first.items.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![vis_trash.id]
    );
    assert!(first.next_cursor.is_none());

    b.set_trash_scan_page(2);
    let mut cursor = None;
    let mut seen = Vec::new();
    let mut saw_cursor = false;
    for _ in 0..50 {
        let p = s
            .list_trash(
                &v,
                false,
                PageRequest {
                    cursor,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        seen.extend(p.items.into_iter().map(|n| n.id));
        if let Some(c) = &p.next_cursor {
            saw_cursor = true;
            assert_hides(c, &hidden_trash);
            assert_eq!(
                code(
                    s.list_trash(
                        &g,
                        false,
                        PageRequest {
                            cursor: Some(c.clone()),
                            limit: Some(1),
                        },
                    )
                    .await
                ),
                "400"
            );
        }
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    b.set_trash_scan_page(rules::TRASH_SCAN_PAGE);
    assert!(saw_cursor);
    assert_eq!(seen, vec![vis_trash.id]);

    // Old unsealed `t1.` cursors return `400 bad_request`, never a crash.
    let old_trash = rules::trash_cursor(crate::now(), w.root);
    assert_eq!(
        code(
            s.list_trash(
                &m,
                false,
                PageRequest {
                    cursor: Some(old_trash.clone()),
                    limit: Some(1),
                },
            )
            .await
        ),
        "400"
    );
    assert_eq!(
        code(
            s.list_trash_of_type(
                &m,
                "database",
                false,
                PageRequest {
                    cursor: Some(old_trash),
                    limit: Some(1),
                },
            )
            .await
        ),
        "400"
    );

    // 2. `TagStore::nodes_with`: sealed bounded paging; no hidden node UUIDs in cursors; old
    // `k1.` cursors return `400`.
    let tag = t.create(&m, "CursorTag".into(), None).await.unwrap().value;
    let vis_tagged = mk(b, &m, file(guest_f.id, "curtag_vis.txt")).await;
    t.attach(&m, vis_tagged.id, tag.id).await.unwrap();
    let mut hidden_tagged = Vec::new();
    for i in 0..3 {
        let f = mk(b, &m, file(priv_f.id, &format!("curtag_hid{i}.txt"))).await;
        t.attach(&m, f.id, tag.id).await.unwrap();
        hidden_tagged.push(f.id);
    }
    let tp = t
        .nodes_with(
            &g,
            tag.id,
            PageRequest {
                cursor: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        tp.items.iter().map(|n| n.id).collect::<Vec<_>>(),
        vec![vis_tagged.id]
    );
    assert!(tp.next_cursor.is_none());

    b.set_tag_scan_page(2);
    let mut cursor = None;
    let mut seen = Vec::new();
    let mut saw_cursor = false;
    for _ in 0..50 {
        let p = t
            .nodes_with(
                &g,
                tag.id,
                PageRequest {
                    cursor,
                    limit: Some(1),
                },
            )
            .await
            .unwrap();
        seen.extend(p.items.into_iter().map(|n| n.id));
        if let Some(c) = &p.next_cursor {
            saw_cursor = true;
            assert_hides(c, &hidden_tagged);
            assert_eq!(
                code(
                    t.nodes_with(
                        &v,
                        tag.id,
                        PageRequest {
                            cursor: Some(c.clone()),
                            limit: Some(1),
                        },
                    )
                    .await
                ),
                "400"
            );
        }
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    b.set_tag_scan_page(crate::paging::DEFAULT_SCAN_PAGE);
    assert!(saw_cursor);
    assert_eq!(seen, vec![vis_tagged.id]);
    let old_key = rules::key_cursor("", vis_tagged.id.0);
    assert_eq!(
        code(
            t.nodes_with(
                &m,
                tag.id,
                PageRequest {
                    cursor: Some(old_key.clone()),
                    limit: Some(1),
                },
            )
            .await
        ),
        "400"
    );
    assert_eq!(
        code(
            t.list(
                &m,
                PageRequest {
                    cursor: Some(old_key),
                    limit: Some(1),
                },
            )
            .await
        ),
        "400"
    );

    // 3. `Search::by_name`: sealed bounded paging; old `o1.` cursors return `400`.
    let sp = sr
        .by_name(
            &g,
            SearchQuery {
                q: Some("curtag_".into()),
                page: PageRequest {
                    cursor: None,
                    limit: Some(1),
                },
                ..SearchQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        sp.items.iter().map(|h| h.node.id).collect::<Vec<_>>(),
        vec![vis_tagged.id]
    );
    assert!(sp.next_cursor.is_none());

    b.set_search_scan_page(2);
    let mut cursor = None;
    let mut seen = Vec::new();
    let mut saw_cursor = false;
    for _ in 0..50 {
        let p = sr
            .by_name(
                &g,
                SearchQuery {
                    q: Some("curtag_".into()),
                    page: PageRequest {
                        cursor,
                        limit: Some(1),
                    },
                    ..SearchQuery::default()
                },
            )
            .await
            .unwrap();
        seen.extend(p.items.into_iter().map(|h| h.node.id));
        if let Some(c) = &p.next_cursor {
            saw_cursor = true;
            assert_hides(c, &hidden_tagged);
            // The cursor belongs to its search: another text or filter does not take it.
            for (q, within, kind) in [
                ("curtag", None, None),
                ("curtag_", Some(guest_f.id), None),
                ("curtag_", None, Some(NodeKind::File)),
            ] {
                let other = SearchQuery {
                    q: Some(q.into()),
                    within,
                    kind,
                    page: PageRequest {
                        cursor: Some(c.clone()),
                        limit: Some(1),
                    },
                    ..SearchQuery::default()
                };
                assert_eq!(code(sr.by_name(&g, other).await), "400");
            }
            assert_eq!(
                code(
                    sr.by_name(
                        &v,
                        SearchQuery {
                            q: Some("curtag_".into()),
                            page: PageRequest {
                                cursor: Some(c.clone()),
                                limit: Some(1),
                            },
                            ..SearchQuery::default()
                        },
                    )
                    .await
                ),
                "400"
            );
        }
        cursor = p.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    b.set_search_scan_page(crate::paging::DEFAULT_SCAN_PAGE);
    assert!(saw_cursor);
    assert_eq!(seen, vec![vis_tagged.id]);
    assert_eq!(
        code(
            sr.by_name(
                &m,
                SearchQuery {
                    q: Some("curtag_".into()),
                    page: PageRequest {
                        cursor: Some(rules::offset_cursor(1)),
                        limit: Some(1),
                    },
                    ..SearchQuery::default()
                },
            )
            .await
        ),
        "400"
    );

    // 4. `list_children`: old `c1.` cursor returns `400`.
    assert_eq!(
        code(
            s.list_children(
                &m,
                guest_f.id,
                ChildOrder::Name,
                PageRequest {
                    cursor: Some(rules::ChildKey::of(&vis_tagged).cursor()),
                    limit: Some(1),
                },
            )
            .await
        ),
        "400"
    );
}

// ------------------------------------------------------------------ memory

struct Mem {
    nodes: Arc<memory::MemoryNodeStore>,
    tags: Arc<crate::tags::memory::MemoryTagStore>,
    search: crate::search::memory::MemorySearch,
    journal: Arc<MemoryJournal>,
    typed: Arc<crate::providers::store::MemoryTypedNodeStore>,
    hooks: Arc<SuiteHooks>,
}

#[async_trait]
impl Backend for Mem {
    fn nodes(&self) -> &dyn NodeStore {
        &*self.nodes
    }
    fn tags(&self) -> &dyn TagStore {
        &*self.tags
    }
    fn search(&self) -> &dyn Search {
        &self.search
    }
    async fn events(&self, w: &World) -> Vec<String> {
        self.journal
            .entries(w.a)
            .into_iter()
            .map(|e| e.event.as_str().to_string())
            .collect()
    }
    fn typed(&self) -> &dyn crate::providers::store::TypedNodeStore {
        &*self.typed
    }
    fn hooks(&self) -> &SuiteHooks {
        &self.hooks
    }
    fn set_trash_scan_page(&self, n: usize) {
        self.nodes.set_trash_scan_page(n);
    }
    fn set_tag_scan_page(&self, n: usize) {
        self.tags.set_scan_page(n);
    }
    fn set_search_scan_page(&self, n: usize) {
        self.search.set_scan_page(n);
    }
    fn set_max_move_member_links(&self, n: usize) {
        self.nodes.set_max_move_member_links(n);
    }
    fn large_turns(&self) -> &large::LargeTurns {
        self.nodes.large_turns()
    }
    async fn set_trash_times(
        &self,
        _: &World,
        root: NodeId,
        trashed_at: OffsetDateTime,
        purge_after: OffsetDateTime,
    ) {
        self.nodes.set_trash_times(root, trashed_at, purge_after);
    }
    async fn purge_expired_root(&self, w: &World, root: NodeId) -> Result<ChangeInfo> {
        let ctx = super::trash_sweep::context(w.a);
        self.nodes.purge_root(&ctx, root, true).await
    }
}

fn tenant(id: TenantId, root: NodeId) -> Tenant {
    Tenant {
        id,
        name: "t".into(),
        kind: TenantKind::Team,
        plan: Plan::Team,
        region: "hel1".into(),
        root_node_id: root,
        policy: TenantPolicy::default(),
        created_at: crate::now(),
    }
}

#[tokio::test]
async fn memory_stores_conform() {
    let w = World::new();
    w.seed().await;
    let journal = Arc::new(MemoryJournal::default());
    let nodes = Arc::new(memory::MemoryNodeStore::new(
        w.authz.clone(),
        journal.clone(),
    ));
    nodes.set_tenants(w.tenants.clone());
    let typed = Arc::new(crate::providers::store::MemoryTypedNodeStore::new());
    nodes.set_typed(typed.clone());
    let hooks = Arc::new(SuiteHooks {
        guests: vec![w.guest, w.viewer],
        ..SuiteHooks::default()
    });
    nodes.set_typed_hooks(hooks.clone());
    nodes.root_created(&tenant(w.a, w.root), w.owner);
    nodes.root_created(&tenant(w.b, w.root_b), w.owner_b);
    let tags = Arc::new(crate::tags::memory::MemoryTagStore::new(
        w.authz.clone(),
        nodes.clone(),
        journal.clone(),
        w.tenants.clone(),
    ));
    let search =
        crate::search::memory::MemorySearch::new(w.authz.clone(), nodes.clone(), tags.clone());
    let b = Mem {
        nodes,
        tags,
        search,
        journal,
        typed,
        hooks,
    };
    run(&w, &b).await;
}

// ------------------------------------------------------------------ postgres

struct Pg {
    nodes: Arc<postgres::PgNodeStore>,
    tags: crate::tags::postgres::PgTagStore,
    search: crate::search::postgres::PgSearch,
    pool: PgPool,
    typed: crate::providers::postgres::PgTypedNodeStore,
    hooks: Arc<SuiteHooks>,
}

#[async_trait]
impl Backend for Pg {
    fn nodes(&self) -> &dyn NodeStore {
        &*self.nodes
    }
    fn tags(&self) -> &dyn TagStore {
        &self.tags
    }
    fn search(&self) -> &dyn Search {
        &self.search
    }
    async fn events(&self, w: &World) -> Vec<String> {
        // The journal has row-level security: read it in a transaction of the tenant.
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, w.a)
            .await
            .unwrap();
        sqlx::query_scalar("select type from journal where tenant_id = $1 order by seq")
            .bind(w.a.0)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
    }
    fn typed(&self) -> &dyn crate::providers::store::TypedNodeStore {
        &self.typed
    }
    fn hooks(&self) -> &SuiteHooks {
        &self.hooks
    }
    fn set_trash_scan_page(&self, n: usize) {
        self.nodes.set_trash_scan_page(n);
    }
    fn set_tag_scan_page(&self, n: usize) {
        self.tags.set_scan_page(n);
    }
    fn set_search_scan_page(&self, n: usize) {
        self.search.set_scan_page(n);
    }
    fn set_max_move_member_links(&self, n: usize) {
        self.nodes.set_max_move_member_links(n);
    }
    fn large_turns(&self) -> &large::LargeTurns {
        self.nodes.large_turns()
    }
    async fn set_trash_times(
        &self,
        w: &World,
        root: NodeId,
        trashed_at: OffsetDateTime,
        purge_after: OffsetDateTime,
    ) {
        let mut tx = crate::journal::postgres::begin_tenant(&self.pool, w.a)
            .await
            .unwrap();
        sqlx::query(
            "update nodes set trashed_at = $3, purge_after = $4 \
             where tenant_id = $1 and trash_root = $2",
        )
        .bind(w.a.0)
        .bind(root.0)
        .bind(trashed_at)
        .bind(purge_after)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    async fn purge_expired_root(&self, w: &World, root: NodeId) -> Result<ChangeInfo> {
        let ctx = super::trash_sweep::context(w.a);
        self.nodes.purge_root(&ctx, root, true).await
    }
}

/// The rows of the world in Postgres: tenants, users, memberships and the roots.
async fn seed_pg(pool: &PgPool, w: &World) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("set constraints all deferred")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (t, root, owner) in [(w.a, w.root, w.owner), (w.b, w.root_b, w.owner_b)] {
        sqlx::query(
            "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
             values ($1, 'team', 'team', 'team', $2, 'user', $3)",
        )
        .bind(t.0)
        .bind(root.0)
        .bind(owner.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    for (u, home) in [
        (w.owner, w.a),
        (w.member, w.a),
        (w.guest, w.a),
        (w.viewer, w.a),
        (w.owner_b, w.b),
    ] {
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, $3, true, 'x')",
        )
        .bind(u.0)
        .bind(home.0)
        .bind(format!("{}@example.test", u.0))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    let roles = w.tenants.roles.read().unwrap().clone();
    for ((t, u), role) in roles {
        sqlx::query(
            "insert into memberships (tenant_id, user_id, role, content_role, created_kind, \
             created_by) values ($1, $2, $3, case when $3 = 'member'::member_role \
             then 'manage'::grant_role end, 'user', $2)",
        )
        .bind(t.0)
        .bind(u.0)
        .bind(role)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    for (t, id, owner) in [(w.a, w.root, w.owner), (w.b, w.root_b, w.owner_b)] {
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
             created_by, updated_kind, updated_by) \
             values ($1, $2, null, 'root', 'folder', $3, 'user', $3, 'user', $3)",
        )
        .bind(id.0)
        .bind(t.0)
        .bind(owner.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_stores_conform(pool: PgPool) {
    postgres_conforms(pool).await;
}

/// The same suite with a pool of one connection: no operation of the node, tag and search stores
/// takes a second connection while its transaction is open.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_stores_conform_on_one_connection(pool: PgPool) {
    let one = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    postgres_conforms(one.clone()).await;
    one.close().await;
}

/// `inside` filters by tenant itself, also when row-level security does not hold the query.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_inside_filters_by_tenant_without_rls(pool: PgPool) {
    let w = World::new();
    w.seed().await;
    seed_pg(&pool, &w).await;
    sqlx::query("alter table nodes no force row level security")
        .execute(&pool)
        .await
        .unwrap();
    let nodes = postgres::PgNodeStore::new(pool.clone(), w.authz.clone());
    let ids = [w.root, w.root_b];
    let own = nodes.inside(&w.user(w.owner), w.root, &ids).await.unwrap();
    assert_eq!(own, HashSet::from([w.root]));
    let other = nodes.inside(&w.user(w.owner_b), w.root, &ids).await;
    assert!(other.unwrap().is_empty());
}

async fn postgres_conforms(pool: PgPool) {
    let w = World::new();
    w.seed().await;
    seed_pg(&pool, &w).await;
    let nodes = Arc::new(postgres::PgNodeStore::new(pool.clone(), w.authz.clone()));
    let hooks = Arc::new(SuiteHooks {
        guests: vec![w.guest, w.viewer],
        ..SuiteHooks::default()
    });
    nodes.set_typed_hooks(hooks.clone());
    let b = Pg {
        tags: crate::tags::postgres::PgTagStore::new(pool.clone(), w.authz.clone(), nodes.clone()),
        search: crate::search::postgres::PgSearch::new(
            pool.clone(),
            w.authz.clone(),
            nodes.clone(),
        ),
        nodes,
        pool: pool.clone(),
        typed: crate::providers::postgres::PgTypedNodeStore::new(pool.clone()),
        hooks,
    };
    run(&w, &b).await;
    // Every outbox row was applied after its commit.
    assert_eq!(crate::authz::outbox::pending_count(&pool).await.unwrap(), 0);
}

/// Card FILES-SAFE, AUTHZ-6: an agent whose scope is inside a trashed folder does not stop its
/// purge, also when the agent is disabled because its owner left. Afterwards the agent reaches
/// nothing: not the folder, and never the whole tenant.
#[sqlx::test(migrations = "../../migrations")]
async fn an_agent_scope_does_not_stop_a_purge(pool: PgPool) {
    let w = World::new();
    w.seed().await;
    seed_pg(&pool, &w).await;
    let s = postgres::PgNodeStore::new(pool.clone(), w.authz.clone());
    let m = w.user(w.member);
    let client = s.create(&m, folder(w.root, "Client")).await.unwrap().value;
    let drafts = s.create(&m, folder(client.id, "Drafts")).await.unwrap();
    let drafts = drafts.value;
    let mut agents = Vec::new();
    for (name, scope, left) in [("left", client.id, true), ("live", drafts.id, false)] {
        let id = uuid::Uuid::now_v7();
        let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
            .await
            .unwrap();
        sqlx::query(
            "insert into agents (id, tenant_id, owner_id, name, scope_subtree, scope_max_role, \
             disabled_at, disabled_reason, created_kind, created_by) \
             values ($1, $2, $3, $4, $5, 'manage', case when $6 then now() end, \
             case when $6 then 'owner_left'::agent_disabled_reason end, 'user', $3)",
        )
        .bind(id)
        .bind(w.a.0)
        .bind(w.member.0)
        .bind(name)
        .bind(scope.0)
        .bind(left)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        agents.push((id, scope));
    }
    s.trash(&m, client.id, None).await.unwrap();
    s.purge(&w.user(w.owner), client.id).await.unwrap();
    assert_eq!(code(s.get(&m, client.id).await), "404");
    for (id, scope) in agents {
        let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
            .await
            .unwrap();
        let kept: Option<uuid::Uuid> =
            sqlx::query_scalar("select scope_subtree from agents where tenant_id = $1 and id = $2")
                .bind(w.a.0)
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(kept, Some(scope.0), "null would be the whole tenant");
        let audited: i64 = sqlx::query_scalar(
            "select count(*) from audit where tenant_id = $1 and target_id = $2 \
             and action = 'agent.updated' and data->>'scope_root_purged' = $3",
        )
        .bind(w.a.0)
        .bind(id.to_string())
        .bind(scope.0.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(audited, 1);
        tx.commit().await.unwrap();
        let agent = Context {
            actor: Actor {
                actor: crate::actor::PrincipalRef {
                    kind: crate::actor::PrincipalKind::Agent,
                    id: crate::ids::PrincipalId(id),
                },
                on_behalf_of: Some(w.member),
            },
            scope: Some(crate::authz::Scope {
                subtree: kept.map(NodeId),
                max_role: Role::Manage,
                expires_at: None,
            }),
            ..m.clone()
        };
        assert_eq!(code(s.get(&agent, w.root).await), "404");
        assert_eq!(code(s.get(&agent, scope).await), "404");
        assert_eq!(code(s.create(&agent, folder(w.root, "x")).await), "404");
        // The owner can still give the agent less; the scope root stays the purged folder.
        let change = crate::agents::AgentUpdate {
            scope: Some(crate::agents::AgentScope {
                subtree: Some(scope),
                max_role: Role::View,
                expires_at: None,
                budget: crate::agents::Budget::default(),
            }),
            ..Default::default()
        };
        let agents = crate::identity::tests::postgres(pool.clone()).agents;
        let id = crate::ids::AgentId(id);
        let agent = agents.update(&m, id, change).await.unwrap();
        assert_eq!(agent.scope.subtree, Some(scope));
        assert_eq!(agent.scope.max_role, Role::View);
    }
}

#[test]
fn names_are_checked_and_normalized() {
    assert_eq!(validate_name("Cafe\u{301}").unwrap(), "Caf\u{e9}");
    assert_eq!(validate_name(&"x".repeat(255)).unwrap().len(), 255);
    assert!(validate_name(&"x".repeat(256)).is_err());
    // Each refusal names the field and the rule, so that a page can say it there; never the name.
    let long = "x".repeat(256);
    for (bad, reason) in [
        ("", "empty"),
        (long.as_str(), "too_long"),
        (".", "dots"),
        ("..", "dots"),
        ("a/b", "slash"),
        (" a", "space"),
        ("a ", "space"),
        ("a\0", "control"),
        ("a\nb", "control"),
        ("a\u{202E}b", "direction"),
    ] {
        let err = validate_name(bad).expect_err(reason).to_api();
        assert_eq!(err.code, ErrorCode::ValidationFailed, "{reason}");
        assert_eq!(
            *err.details.expect(reason),
            serde_json::json!({ "field": "name", "reason": reason })
        );
    }
    for c in [
        '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}',
        '\u{2068}', '\u{2069}',
    ] {
        let err = validate_name(&format!("a{c}b")).unwrap_err().to_api();
        assert_eq!(err.code, ErrorCode::ValidationFailed, "U+{:04X}", c as u32);
        assert!(
            err.hint.as_deref().is_some_and(|h| h.contains("U+202A")),
            "{err:?}"
        );
    }
    // Other invisible or directional mark characters stay allowed in names.
    for c in ['\u{200B}', '\u{200E}', '\u{200F}', '\u{061C}', '\u{FEFF}'] {
        assert!(
            validate_name(&format!("a{c}b")).is_ok(),
            "U+{:04X}",
            c as u32
        );
    }
    assert_eq!(
        split_path("/Projects//Garden/").unwrap(),
        vec!["Projects", "Garden"]
    );
    // Existing nodes with a bidirectional control character stay reachable by path.
    assert_eq!(
        split_path("/Projects/old\u{202E}name.txt").unwrap(),
        vec!["Projects", "old\u{202E}name.txt"]
    );
}

/// Shared check for the bidirectional name rule on both `MemoryNodeStore` and `PgNodeStore`:
/// new names refuse `U+202A`–`U+202E` and `U+2066`–`U+2069` with a hint, allow other format
/// characters, and keep existing nodes usable for read, move, copy, share, and rename.
async fn bidi_name_rule_suite<F, Fut>(w: &World, s: &dyn NodeStore, set_legacy_name: F)
where
    F: FnOnce(NodeId, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let m = w.user(w.member);
    let src = s.create(&m, folder(w.root, "Src")).await.unwrap().value;
    let dst = s.create(&m, folder(w.root, "Dst")).await.unwrap().value;
    let plain = s
        .create(
            &m,
            NewNode {
                parent_id: src.id,
                name: "plain.txt".into(),
                kind: NodeKind::File,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;

    // New names with bidirectional controls are refused with a hint on create, rename, move, copy.
    for c in [
        '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}',
        '\u{2068}', '\u{2069}',
    ] {
        let bad = format!("doc_{c}txt");
        let err = s
            .create(&m, folder(src.id, &bad))
            .await
            .unwrap_err()
            .to_api();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(err.hint.as_deref().is_some_and(|h| h.contains("U+202A")));
    }
    let bad = "doc_\u{202E}txt".to_string();
    assert_eq!(
        s.rename(&m, plain.id, bad.clone(), OnConflict::Fail, None)
            .await
            .unwrap_err()
            .to_api()
            .code,
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        s.move_node(
            &m,
            plain.id,
            MoveRequest {
                parent_id: dst.id,
                name: Some(bad.clone()),
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap_err()
        .to_api()
        .code,
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        s.copy(
            &m,
            plain.id,
            CopyRequest {
                parent_id: dst.id,
                name: Some(bad),
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap_err()
        .to_api()
        .code,
        ErrorCode::ValidationFailed
    );

    // Other format characters (zero-width and directional marks) remain allowed in new names.
    for (i, c) in ['\u{200B}', '\u{200E}', '\u{200F}', '\u{061C}', '\u{FEFF}']
        .into_iter()
        .enumerate()
    {
        s.create(&m, folder(src.id, &format!("ok_{i}{c}x")))
            .await
            .unwrap();
    }

    // An existing node with U+202E stays readable, movable, copyable, shareable, and renamable.
    let legacy_name = "legacy_\u{202E}name.txt".to_string();
    set_legacy_name(plain.id, legacy_name.clone()).await;

    let got = s.get(&m, plain.id).await.unwrap();
    assert_eq!(got.name, legacy_name);
    let by_path = s
        .get_by_path(&m, &format!("/Src/{legacy_name}"))
        .await
        .unwrap();
    assert_eq!(by_path.id, plain.id);

    // Move without renaming keeps the existing name.
    let moved = s
        .move_node(
            &m,
            plain.id,
            MoveRequest {
                parent_id: dst.id,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(moved.parent_id, Some(dst.id));
    assert_eq!(moved.name, legacy_name);

    // Share with a guest and read as the guest.
    w.grant(plain.id, Role::View, w.guest).await;
    let shared = s.get(&w.user(w.guest), plain.id).await.unwrap();
    assert_eq!(shared.name, legacy_name);

    // Copy without renaming keeps the existing name.
    let copied = s
        .copy(
            &m,
            plain.id,
            CopyRequest {
                parent_id: src.id,
                name: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(copied.name, legacy_name);

    // A client may send the stored name back: with a rename, a move or a copy (WebDAV does).
    let same = s
        .rename(&m, plain.id, legacy_name.clone(), OnConflict::Fail, None)
        .await
        .unwrap()
        .value;
    assert_eq!(same.name, legacy_name);
    let named_copy = s
        .copy(
            &m,
            plain.id,
            CopyRequest {
                parent_id: src.id,
                name: Some(legacy_name.clone()),
                on_conflict: OnConflict::Rename,
            },
        )
        .await
        .unwrap()
        .value;
    assert!(named_copy.name.contains('\u{202E}'));
    let named_move = s
        .move_node(
            &m,
            plain.id,
            MoveRequest {
                parent_id: w.root,
                name: Some(legacy_name.clone()),
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap()
        .value;
    assert_eq!(named_move.name, legacy_name);
    // Another name with such a character is a new name.
    assert_eq!(
        s.rename(
            &m,
            plain.id,
            "other_\u{202E}name.txt".into(),
            OnConflict::Fail,
            None
        )
        .await
        .unwrap_err()
        .to_api()
        .code,
        ErrorCode::ValidationFailed
    );

    // Rename to a clean name succeeds.
    let renamed = s
        .rename(&m, plain.id, "clean.txt".into(), OnConflict::Fail, None)
        .await
        .unwrap()
        .value;
    assert_eq!(renamed.name, "clean.txt");
}

#[tokio::test]
async fn memory_bidi_name_rule() {
    let w = World::new();
    w.seed().await;
    let journal = Arc::new(MemoryJournal::default());
    let nodes = Arc::new(memory::MemoryNodeStore::new(w.authz.clone(), journal));
    nodes.set_tenants(w.tenants.clone());
    nodes.root_created(&tenant(w.a, w.root), w.owner);
    let nodes_for_seed = nodes.clone();
    bidi_name_rule_suite(&w, &*nodes, |id, name| async move {
        nodes_for_seed.set_raw_name(id, name);
    })
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_bidi_name_rule(pool: PgPool) {
    let w = World::new();
    w.seed().await;
    seed_pg(&pool, &w).await;
    let nodes = postgres::PgNodeStore::new(pool.clone(), w.authz.clone());
    bidi_name_rule_suite(&w, &nodes, |id, name| async move {
        let mut tx = crate::journal::postgres::begin_tenant(&pool, w.a)
            .await
            .unwrap();
        sqlx::query("update nodes set name = $3 where tenant_id = $1 and id = $2")
            .bind(w.a.0)
            .bind(id.0)
            .bind(&name)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
}
