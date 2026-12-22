//! Unit, in-memory service and Postgres store tests for card V-1a (public projects, childless
//! items only).

use super::*;
use crate::actor::PrincipalRef;
use crate::apps::CreateApp;
use crate::apps::settings::SettingsInput;
use crate::apps::store::ApprovalChange;
use crate::authz::memory::MemoryAuthz;
use crate::authz::{ObjectRef, Relationship, Scope};
use crate::databases::CreateDatabase;
use crate::identity::VerifiedLogin;
use crate::journal::EventType;
use crate::nodes::{CopyRequest, MoveRequest, NewNode, OnConflict, RestoreRequest};
use crate::tenants::Tenant;
use crate::{PrincipalId, Services};
use uuid::Uuid;

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn agent_ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: PrincipalId::new(),
            },
            on_behalf_of: Some(user),
        },
        scope: Some(Scope {
            subtree: None,
            max_role: Role::Manage,
            expires_at: None,
        }),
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

struct World {
    s: Services,
    authz: Arc<MemoryAuthz>,
    team: Tenant,
    owner: UserId,
    admin: UserId,
    member: UserId,
    project: NodeId,
    other_folder: NodeId,
    app: NodeId,
}

impl World {
    fn owner_ctx(&self) -> Context {
        ctx(self.team.id, self.owner)
    }
    fn admin_ctx(&self) -> Context {
        ctx(self.team.id, self.admin)
    }
    fn member_ctx(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    async fn approve_public_apps(&self, on: bool) {
        self.s
            .apps
            .set_tenant_approval(
                self.team.id,
                ApprovalChange {
                    public_apps: Some(on),
                    custom_domains: None,
                    by: "admin@ruum.test".into(),
                },
            )
            .await
            .unwrap();
    }

    async fn make_folder(&self, parent: NodeId, name: &str) -> NodeId {
        self.s
            .nodes
            .create(
                &self.owner_ctx(),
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

    async fn make_file(&self, parent: NodeId, name: &str) -> NodeId {
        self.s
            .nodes
            .create(
                &self.owner_ctx(),
                NewNode {
                    parent_id: parent,
                    name: name.into(),
                    kind: NodeKind::File,
                    node_type: Some("text/plain".into()),
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id
    }

    async fn make_app(&self, parent: NodeId, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.owner_ctx(),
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

    async fn make_db(&self, parent: NodeId, name: &str) -> NodeId {
        self.s
            .databases
            .create(
                &self.owner_ctx(),
                CreateDatabase {
                    parent_id: parent,
                    name: name.into(),
                    manifest: json!({
                        "engine": "sqlite",
                        "version": "3",
                        "plan": "shared-small"
                    }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    fn public_tuples(&self) -> Vec<Relationship> {
        self.authz
            .all()
            .into_iter()
            .filter(|r| {
                (r.relation == "viewer" || r.relation == "public_schema_reader")
                    && (r.subject == SubjectRef::any_anonymous()
                        || r.subject == SubjectRef::any_user())
            })
            .collect()
    }

    async fn wait_db_ready(&self, db: NodeId) {
        for _ in 0..200 {
            let d = self.s.databases.get(&self.owner_ctx(), db).await.unwrap();
            if d.status.state == crate::providers::ProviderState::Ready {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("database {db} did not become ready");
    }

    async fn exec_owner_sql(&self, db: NodeId, sql: &str) {
        use crate::databases::query::{QueryRequest, query};
        use ruum_dbengine::StatementMode;
        query(
            &self.s.databases,
            &self.owner_ctx(),
            db,
            QueryRequest {
                sql: sql.into(),
                params: vec![],
                mode: Some(StatementMode::Write),
                max_rows: None,
                timeout_ms: None,
                approval_id: None,
            },
        )
        .await
        .unwrap();
    }
}

async fn world_with(s: Services, authz: Arc<MemoryAuthz>) -> World {
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let admin = s.identity.upsert_from_login(&login("admin")).await.unwrap();
    let member = s
        .identity
        .upsert_from_login(&login("member"))
        .await
        .unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Garden".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
    for (who, role) in [(&admin, MemberRole::Admin), (&member, MemberRole::Member)] {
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
    let project = s
        .nodes
        .create(
            &o,
            NewNode {
                parent_id: team.root_node_id,
                name: "Project".into(),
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
    let other_folder = s
        .nodes
        .create(
            &o,
            NewNode {
                parent_id: team.root_node_id,
                name: "Other".into(),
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
            &o,
            CreateApp {
                reuse_retired_address: false,
                parent_id: project,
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
        authz,
        team,
        owner: owner.id,
        admin: admin.id,
        member: member.id,
        project,
        other_folder,
        app,
    };
    w.approve_public_apps(true).await;
    w
}

async fn world() -> World {
    let (s, handles) = Services::in_memory_with_handles();
    world_with(s, handles.authz).await
}

fn api_error(e: Error) -> ApiError {
    match e {
        Error::Api(a) => a,
        other => panic!("expected ApiError, got {other:?}"),
    }
}

fn app_item(id: NodeId) -> PublicationItem {
    PublicationItem {
        node_id: id,
        kind: ItemKind::App,
        public_schema: None,
    }
}

#[test]
fn pure_tuple_diff_only_targets_items_and_respects_other_publications() {
    let a = NodeId::new();
    let b = NodeId::new();
    let other_proj = NodeId::new();
    let tenant = TenantId::new();

    // Private -> Public adds anonymous:* on item a only.
    let ups = tuple_diff(
        Audience::Private,
        &[],
        Audience::Public,
        &[app_item(a)],
        &[],
    );
    assert_eq!(
        ups,
        vec![RelationshipUpdate::Touch(tuples::public_viewer(
            a,
            SubjectRef::any_anonymous()
        ))]
    );

    // Public -> SignedIn swaps anonymous:* for user:*.
    let ups = tuple_diff(
        Audience::Public,
        &[app_item(a)],
        Audience::SignedIn,
        &[app_item(a)],
        &[],
    );
    assert_eq!(
        ups,
        vec![
            RelationshipUpdate::Delete(tuples::public_viewer(a, SubjectRef::any_anonymous())),
            RelationshipUpdate::Touch(tuples::public_viewer(a, SubjectRef::any_user())),
        ]
    );

    // Another publication still holds a@anonymous:*, so removing a here does not delete it.
    let other = PublicationRow {
        tenant_id: tenant,
        project_node_id: other_proj,
        audience: Audience::Public,
        items: vec![app_item(a)],
        app_previous_access: BTreeMap::new(),
        updated_by: None,
        updated_at: crate::now(),
    };
    let ups = tuple_diff(
        Audience::Public,
        &[app_item(a), app_item(b)],
        Audience::Private,
        &[],
        &[other],
    );
    assert_eq!(
        ups,
        vec![RelationshipUpdate::Delete(tuples::public_viewer(
            b,
            SubjectRef::any_anonymous()
        ))]
    );
}

#[tokio::test]
async fn unpublishable_items_are_refused_with_422_and_write_no_tuples() {
    let w = world().await;
    let sub = w.make_folder(w.project, "Sub").await;
    let file = w.make_file(w.project, "notes.txt").await;
    let db = w.make_db(w.project, "garden-db").await;
    w.wait_db_ready(db).await;
    w.exec_owner_sql(
        db,
        "create table plants (id integer primary key, name text)",
    )
    .await;
    let branch =
        w.s.databases
            .create_branch(
                &w.owner_ctx(),
                db,
                crate::databases::branches::CreateBranch {
                    name: "full-branch".into(),
                    data: crate::providers::DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    w.wait_db_ready(branch).await;
    let outside_app = w.make_app(w.other_folder, "Outside").await;
    let outside_db = w.make_db(w.other_folder, "Outside-db").await;
    w.wait_db_ready(outside_db).await;

    let cases = [
        (
            "folder as app",
            PublicationItem {
                node_id: sub,
                kind: ItemKind::App,
                public_schema: None,
            },
        ),
        (
            "file as app",
            PublicationItem {
                node_id: file,
                kind: ItemKind::App,
                public_schema: None,
            },
        ),
        (
            "database as app (mismatched kind)",
            PublicationItem {
                node_id: db,
                kind: ItemKind::App,
                public_schema: None,
            },
        ),
        (
            "app as database (mismatched kind)",
            PublicationItem {
                node_id: w.app,
                kind: ItemKind::Database,
                public_schema: Some(vec!["main.plants".into()]),
            },
        ),
        (
            "folder as database (mismatched kind)",
            PublicationItem {
                node_id: sub,
                kind: ItemKind::Database,
                public_schema: Some(vec!["main.plants".into()]),
            },
        ),
        (
            "database branch",
            PublicationItem {
                node_id: branch,
                kind: ItemKind::Database,
                public_schema: Some(vec!["main.plants".into()]),
            },
        ),
        (
            "database outside project",
            PublicationItem {
                node_id: outside_db,
                kind: ItemKind::Database,
                public_schema: Some(vec!["main.plants".into()]),
            },
        ),
        (
            "issues kind",
            PublicationItem {
                node_id: w.project,
                kind: ItemKind::Issues,
                public_schema: None,
            },
        ),
        (
            "repo kind",
            PublicationItem {
                node_id: w.project,
                kind: ItemKind::Repo,
                public_schema: None,
            },
        ),
        (
            "app outside project",
            PublicationItem {
                node_id: outside_app,
                kind: ItemKind::App,
                public_schema: None,
            },
        ),
        (
            "project folder itself",
            PublicationItem {
                node_id: w.project,
                kind: ItemKind::App,
                public_schema: None,
            },
        ),
    ];

    for (label, item) in cases {
        let err = api_error(
            w.s.publications
                .update(
                    &w.owner_ctx(),
                    w.project,
                    UpdatePublicationRequest {
                        audience: Audience::Public,
                        items: vec![item],
                    },
                    None,
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(err.code, ErrorCode::ValidationFailed, "{label}");
        assert_eq!(err.hint.as_deref(), Some("item_not_publishable"), "{label}");
        assert_eq!(
            err.details.as_deref(),
            Some(&json!({ "pointer": "/items/0" })),
            "{label}"
        );
        assert!(
            w.public_tuples().is_empty(),
            "{label}: must write no public tuples"
        );
    }
}

#[tokio::test]
async fn grant_is_on_item_only_and_later_siblings_and_copies_stay_private() {
    let w = world().await;
    let sub = w.make_folder(w.project, "Sub").await;
    let nested_app = w.make_app(sub, "Nested").await;

    let (pub_view, _) =
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::Public,
                    items: vec![app_item(w.app), app_item(nested_app)],
                },
                None,
            )
            .await
            .unwrap();
    assert_eq!(pub_view.audience, Audience::Public);
    assert_eq!(pub_view.items.len(), 2);

    let anon = SubjectRef::anonymous("visitor-1");
    let stranger = SubjectRef::user(UserId::new());
    // Published items are viewable by anonymous:*; project folder and subfolder are NOT.
    assert!(
        w.authz
            .check(&anon, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    assert!(
        w.authz
            .check(&anon, "view", &ObjectRef::node(nested_app), None)
            .await
            .unwrap()
    );
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(w.project), None)
            .await
            .unwrap()
    );
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(sub), None)
            .await
            .unwrap()
    );
    // No public tuple on the project folder itself.
    assert!(
        !w.public_tuples()
            .iter()
            .any(|r| r.object == ObjectRef::node(w.project))
    );

    // App's live settings.access became Public (and report widget turned off).
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(app_row.settings.access, Access::Public);
    assert!(!app_row.settings.report_widget.enabled);

    // A node created later in the project folder and inside a subfolder next to the app is private.
    let later_file = w.make_file(w.project, "secret-notes.txt").await;
    let later_sub_file = w.make_file(sub, "sub-secret.txt").await;
    for node in [later_file, later_sub_file] {
        assert!(
            !w.authz
                .check(&anon, "view", &ObjectRef::node(node), None)
                .await
                .unwrap()
        );
        assert!(
            !w.authz
                .check(&stranger, "view", &ObjectRef::node(node), None)
                .await
                .unwrap()
        );
    }

    // A copy of a published item never copies its public tuple.
    let copied =
        w.s.nodes
            .copy(
                &w.owner_ctx(),
                w.app,
                CopyRequest {
                    parent_id: w.project,
                    name: Some("Planner copy".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id;
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(copied), None)
            .await
            .unwrap()
    );
    assert!(
        !w.authz
            .check(&stranger, "view", &ObjectRef::node(copied), None)
            .await
            .unwrap()
    );

    // Audience `private` removes every tuple and restores the app's previous `platform` access.
    let (priv_view, _) =
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::Private,
                    items: Vec::new(),
                },
                None,
            )
            .await
            .unwrap();
    assert_eq!(priv_view.audience, Audience::Private);
    assert!(priv_view.items.is_empty());
    assert!(w.public_tuples().is_empty());
    let restored =
        w.s.apps
            .store()
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(restored.settings.access, Access::Platform);
}

#[tokio::test]
async fn moving_out_of_project_or_trashing_removes_item_and_tuple() {
    let w = world().await;
    let sub = w.make_folder(w.project, "Sub").await;
    let app2 = w.make_app(sub, "SubApp").await;

    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            UpdatePublicationRequest {
                audience: Audience::Public,
                items: vec![app_item(w.app), app_item(app2)],
            },
            None,
        )
        .await
        .unwrap();

    let anon = SubjectRef::anonymous("v");
    assert!(
        w.authz
            .check(&anon, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );

    // Moving w.app out of the project removes it from the publication and deletes its tuple.
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(app_row.settings.access, Access::Platform);
    let (after_move, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert_eq!(after_move.audience, Audience::Public);
    assert_eq!(after_move.items, vec![app_item(app2)]);

    // Trashing app2 removes it from the publication; restoring it keeps it private.
    w.s.nodes.trash(&w.owner_ctx(), app2, None).await.unwrap();
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(app2), None)
            .await
            .unwrap()
    );
    let app2_row =
        w.s.apps
            .store()
            .get_app(w.team.id, app2)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(app2_row.settings.access, Access::Platform);
    let (after_trash, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert_eq!(after_trash.audience, Audience::Private);
    assert!(after_trash.items.is_empty());

    w.s.nodes
        .restore(&w.owner_ctx(), app2, RestoreRequest::default())
        .await
        .unwrap();
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(app2), None)
            .await
            .unwrap()
    );
    assert!(w.public_tuples().is_empty());

    // Journal recorded `project.publication_changed` for publish, move and trash.
    let entries =
        w.s.journal
            .node_entries(
                &w.owner_ctx(),
                w.project,
                i64::MAX,
                &[EventType::ProjectPublicationChanged],
                20,
            )
            .await
            .unwrap();
    assert_eq!(entries.len(), 3);
}

#[tokio::test]
async fn permissions_approval_agents_and_if_match_are_enforced() {
    let w = world().await;

    // Agent gets 403 user_required.
    let err = api_error(
        w.s.publications
            .update(
                &agent_ctx(w.team.id, w.owner),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::SignedIn,
                    items: vec![app_item(w.app)],
                },
                None,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::UserRequired);

    // Non-admin team member gets 403 tenant_admin_required.
    let err = api_error(
        w.s.publications
            .update(
                &w.member_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::SignedIn,
                    items: vec![app_item(w.app)],
                },
                None,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(err.hint.as_deref(), Some("tenant_admin_required"));

    // Without public_apps approval, owner gets 403 public_apps_not_allowed.
    w.approve_public_apps(false).await;
    let err = api_error(
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::Public,
                    items: vec![app_item(w.app)],
                },
                None,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(err.hint.as_deref(), Some("public_apps_not_allowed"));

    // Re-enable approval; admin succeeds with matching If-Match, stale If-Match is 412.
    w.approve_public_apps(true).await;
    let (_, rev) =
        w.s.publications
            .get(&w.admin_ctx(), w.project)
            .await
            .unwrap();
    let err = api_error(
        w.s.publications
            .update(
                &w.admin_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::SignedIn,
                    items: vec![app_item(w.app)],
                },
                Some(rev + 99),
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::PreconditionFailed);

    let (pub_view, new_rev) =
        w.s.publications
            .update(
                &w.admin_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::SignedIn,
                    items: vec![app_item(w.app)],
                },
                Some(rev),
            )
            .await
            .unwrap();
    assert_eq!(pub_view.audience, Audience::SignedIn);
    assert!(new_rev > rev);

    // Reusing the old revision now fails with 412.
    let err = api_error(
        w.s.publications
            .update(
                &w.admin_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::Private,
                    items: Vec::new(),
                },
                Some(rev),
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
}

#[tokio::test]
async fn already_public_app_stays_public_when_project_unpublishes() {
    let w = world().await;
    // Owner explicitly sets the app to access: public first (APP-1 path).
    w.s.apps
        .update_settings(
            &w.owner_ctx(),
            w.app,
            SettingsInput {
                access: Some(Access::Public),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();
    // Publish and unpublish the project.
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            UpdatePublicationRequest {
                audience: Audience::Public,
                items: vec![app_item(w.app)],
            },
            None,
        )
        .await
        .unwrap();
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            UpdatePublicationRequest {
                audience: Audience::Private,
                items: Vec::new(),
            },
            None,
        )
        .await
        .unwrap();
    // App keeps its prior `public` setting, while the publication tuple is gone.
    let row =
        w.s.apps
            .store()
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.settings.access, Access::Public);
    assert!(w.public_tuples().is_empty());
}

// ------------------------------------------------------------------ T-199 (Kimi, independent pass)

fn publish_req(audience: Audience, items: Vec<PublicationItem>) -> UpdatePublicationRequest {
    UpdatePublicationRequest { audience, items }
}

async fn access_of(w: &World, app: NodeId) -> Access {
    w.s.apps
        .store()
        .get_app(w.team.id, app)
        .await
        .unwrap()
        .unwrap()
        .settings
        .access
}

/// The owner makes the app `public` (APP-1), publishes it with audience `public` (so the row
/// records `public` as its previous access), and then `lowerer` lowers the app to `platform`
/// while the publication stays.
async fn publish_public_app_then_lower(w: &World, app: NodeId, lowerer: &Context) {
    w.s.apps
        .update_settings(
            &w.owner_ctx(),
            app,
            SettingsInput {
                access: Some(Access::Public),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Public, vec![app_item(app)]),
            None,
        )
        .await
        .unwrap();
    let row =
        w.s.publications
            .store()
            .get(w.team.id, w.project)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.app_previous_access.get(&app), Some(&Access::Public));
    w.s.apps
        .update_settings(
            lowerer,
            app,
            SettingsInput {
                access: Some(Access::Platform),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(access_of(w, app).await, Access::Platform);
}

#[test]
fn pure_app_access_plan_only_lowers_on_removal() {
    let app = NodeId::new();
    let items = vec![app_item(app)];
    let plan = |prev: Access, current: Access| {
        app_access_plan(
            Audience::Public,
            &items,
            &BTreeMap::from([(app, prev)]),
            Audience::Private,
            &[],
            &[],
            &HashMap::from([(app, current)]),
        )
        .1
    };
    // Previous `public`, lowered to `platform` later: the removal leaves it at `platform`.
    assert!(plan(Access::Public, Access::Platform).is_empty());
    // Previous `public`, still `public`: nothing to change.
    assert!(plan(Access::Public, Access::Public).is_empty());
    // Previous `platform`, raised by the publication: lowered again.
    assert_eq!(
        plan(Access::Platform, Access::Public),
        vec![(app, Access::Platform)]
    );
    // Previous `platform`, already `platform`: nothing.
    assert!(plan(Access::Platform, Access::Platform).is_empty());
    // Switching the audience away from `public` follows the same rule.
    let (_, to_signed_in) = app_access_plan(
        Audience::Public,
        &items,
        &BTreeMap::from([(app, Access::Public)]),
        Audience::SignedIn,
        &items,
        &[],
        &HashMap::from([(app, Access::Platform)]),
    );
    assert!(to_signed_in.is_empty());
    // An app that stays in the publication (a cleanup removed another item) is never raised
    // again, also when a person lowered it to `platform` (Kimi re-check of T-199, finding 1).
    let other = NodeId::new();
    let (_, retained) = app_access_plan(
        Audience::Public,
        &[app_item(app), app_item(other)],
        &BTreeMap::from([(app, Access::Platform), (other, Access::Platform)]),
        Audience::Public,
        &items,
        &[],
        &HashMap::from([(app, Access::Platform), (other, Access::Public)]),
    );
    assert_eq!(retained, vec![(other, Access::Platform)]);
}

#[tokio::test]
async fn unpublishing_never_raises_a_lowered_app_back_to_public() {
    let w = world().await;
    publish_public_app_then_lower(&w, w.app, &w.owner_ctx()).await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Private, Vec::new()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
    assert!(w.public_tuples().is_empty());
}

#[tokio::test]
async fn a_member_who_moves_a_lowered_app_out_never_makes_it_public() {
    let w = world().await;
    // The member has `manage` on the app (and `edit` on the target folder), not the owner/admin
    // role.
    w.authz
        .write(vec![
            RelationshipUpdate::Touch(tuples::grant(
                w.app,
                Role::Manage,
                tuples::grant_subject_user(w.member),
            )),
            RelationshipUpdate::Touch(tuples::grant(
                w.other_folder,
                Role::Edit,
                tuples::grant_subject_user(w.member),
            )),
        ])
        .await
        .unwrap();
    publish_public_app_then_lower(&w, w.app, &w.member_ctx()).await;
    w.s.nodes
        .move_node(
            &w.member_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    let (after, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert!(after.items.is_empty());
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
    assert!(w.public_tuples().is_empty());
}

#[tokio::test]
async fn an_agent_who_trashes_a_lowered_app_never_makes_it_public() {
    let w = world().await;
    publish_public_app_then_lower(&w, w.app, &w.owner_ctx()).await;
    w.s.nodes
        .trash(&agent_ctx(w.team.id, w.owner), w.app, None)
        .await
        .unwrap();
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
    assert!(w.public_tuples().is_empty());
}

/// Publishes `w.app` and a second app with audience `public` (both raised from `platform`),
/// then a person lowers the second app to `platform` while it stays published. Returns it.
async fn publish_two_and_lower_the_second(w: &World) -> NodeId {
    let second = w.make_app(w.project, "Second").await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Public, vec![app_item(w.app), app_item(second)]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(access_of(w, second).await, Access::Public);
    w.s.apps
        .update_settings(
            &w.owner_ctx(),
            second,
            SettingsInput {
                access: Some(Access::Platform),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();
    second
}

async fn grant_member_move_rights(w: &World) {
    w.authz
        .write(vec![
            RelationshipUpdate::Touch(tuples::grant(
                w.app,
                Role::Manage,
                tuples::grant_subject_user(w.member),
            )),
            RelationshipUpdate::Touch(tuples::grant(
                w.other_folder,
                Role::Edit,
                tuples::grant_subject_user(w.member),
            )),
        ])
        .await
        .unwrap();
}

#[tokio::test]
async fn a_member_who_moves_one_app_out_never_raises_a_lowered_app_that_stays() {
    let w = world().await;
    let second = publish_two_and_lower_the_second(&w).await;
    grant_member_move_rights(&w).await;
    w.s.nodes
        .move_node(
            &w.member_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    let (after, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert_eq!(after.items, vec![app_item(second)]);
    assert_eq!(access_of(&w, second).await, Access::Platform);
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
}

#[tokio::test]
async fn an_agent_who_trashes_one_app_never_raises_a_lowered_app_that_stays() {
    let w = world().await;
    let second = publish_two_and_lower_the_second(&w).await;
    w.s.nodes
        .trash(&agent_ctx(w.team.id, w.owner), w.app, None)
        .await
        .unwrap();
    let (after, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert_eq!(after.items, vec![app_item(second)]);
    assert_eq!(access_of(&w, second).await, Access::Platform);
}

#[tokio::test]
async fn revoking_the_approval_closes_every_open_publication() {
    let w = world().await;
    let project2 = w.make_folder(w.team.root_node_id, "Second").await;
    let app2 = w.make_app(project2, "Board").await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::SignedIn, vec![app_item(w.app)]),
            None,
        )
        .await
        .unwrap();
    w.s.publications
        .update(
            &w.owner_ctx(),
            project2,
            publish_req(Audience::Public, vec![app_item(app2)]),
            None,
        )
        .await
        .unwrap();
    let outsider = SubjectRef::user(UserId::new());
    let uses = |node: NodeId| {
        let authz = w.authz.clone();
        let outsider = outsider.clone();
        async move {
            authz
                .check(&outsider, "use", &ObjectRef::node(node), None)
                .await
                .unwrap()
        }
    };
    assert!(uses(w.app).await, "signed_in gives an outsider use");
    assert_eq!(access_of(&w, app2).await, Access::Public);

    w.approve_public_apps(false).await;

    assert!(!uses(w.app).await, "a revoked approval takes use away");
    assert!(w.public_tuples().is_empty());
    for project in [w.project, project2] {
        let (p, _) = w.s.publications.get(&w.owner_ctx(), project).await.unwrap();
        assert_eq!(p.audience, Audience::Private);
        assert!(p.items.is_empty());
    }
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
    assert_eq!(access_of(&w, app2).await, Access::Platform);
    let entries =
        w.s.journal
            .node_entries(
                &w.owner_ctx(),
                w.project,
                i64::MAX,
                &[EventType::ProjectPublicationChanged],
                20,
            )
            .await
            .unwrap();
    assert_eq!(entries.len(), 2, "publish and close");

    // The approval comes back: the publications stay closed.
    w.approve_public_apps(true).await;
    assert!(!uses(w.app).await);
    let (p, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert_eq!(p.audience, Audience::Private);
}

/// One page of the changes feed for `c`, after `after`.
async fn feed_page(
    w: &World,
    c: &Context,
    after: Option<i64>,
) -> crate::journal::feed::ChangesPage {
    let access = crate::journal::feed::ServicesAccess {
        services: &w.s,
        ctx: c,
    };
    crate::journal::feed::list_changes(
        &*w.s.journal,
        &access,
        c,
        crate::journal::feed::ChangesQuery {
            after,
            limit: Some(200),
            wait: std::time::Duration::ZERO,
            node: None,
        },
    )
    .await
    .unwrap()
}

fn markers_of(
    page: &crate::journal::feed::ChangesPage,
    node: NodeId,
) -> Vec<crate::journal::Access> {
    page.resync
        .iter()
        .filter(|m| m.node_id == node)
        .map(|m| m.access)
        .collect()
}

/// Kimi's independent review of V-1a round 2, finding 2: a publication changes who sees each
/// item, so the changes feed gives a `gained` marker for an item that becomes published and a
/// `lost` marker for one that leaves, to a guest who cannot see the project folder. A member, who
/// sees the app through the team tree all along, gets no `lost` marker. Unpublishing, a move out
/// and the revocation of the approval each give `lost`.
#[tokio::test]
async fn the_feed_marks_items_that_a_publication_adds_or_takes_away() {
    let w = world().await;
    let guest =
        w.s.identity
            .upsert_from_login(&login("guest"))
            .await
            .unwrap();
    let (_, token) =
        w.s.tenants
            .invite(&w.owner_ctx(), guest.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(guest.id), &token)
        .await
        .unwrap();
    let g = ctx(w.team.id, guest.id);
    let m = w.member_ctx();
    let app2 = w.make_app(w.project, "Board").await;
    let start_g = feed_page(&w, &g, None).await;
    assert!(markers_of(&start_g, w.app).is_empty());
    let start_m = feed_page(&w, &m, None).await;
    let cursor = |p: &crate::journal::feed::ChangesPage| {
        crate::journal::decode_cursor(&p.next_cursor).unwrap()
    };
    let (mut at_g, mut at_m) = (cursor(&start_g), cursor(&start_m));

    // Publish both apps: the guest may use both but sees neither (card PRIV-1), so it gets no
    // `gained`; it still cannot see the folder or its entry.
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::SignedIn, vec![app_item(w.app), app_item(app2)]),
            None,
        )
        .await
        .unwrap();
    let p = feed_page(&w, &g, Some(at_g)).await;
    assert!(markers_of(&p, w.app).is_empty());
    assert!(markers_of(&p, app2).is_empty());
    assert!(
        !p.items
            .iter()
            .any(|e| e.event == EventType::ProjectPublicationChanged),
        "the entry follows the project folder, which the guest cannot see"
    );
    at_g = cursor(&p);
    at_m = cursor(&feed_page(&w, &m, Some(at_m)).await);

    // Take the first app out: the guest loses it, keeps the second; the member loses nothing. (The
    // previous release showed the app to every guest, so a client may still hold it.)
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::SignedIn, vec![app_item(app2)]),
            None,
        )
        .await
        .unwrap();
    let p = feed_page(&w, &g, Some(at_g)).await;
    assert_eq!(markers_of(&p, w.app), vec![crate::journal::Access::Lost]);
    assert!(markers_of(&p, app2).is_empty());
    at_g = cursor(&p);
    let pm = feed_page(&w, &m, Some(at_m)).await;
    assert!(
        markers_of(&pm, w.app).is_empty(),
        "the member still sees it"
    );
    at_m = cursor(&pm);

    // An audience switch with the same items: `public` writes `anonymous:*`, which no signed-in
    // guest matches, so the guest loses the item (Kimi's re-check, finding 2), and `signed_in`
    // shows it to nobody again (card PRIV-1).
    for (audience, want) in [
        (Audience::Public, vec![crate::journal::Access::Lost]),
        (Audience::SignedIn, vec![]),
    ] {
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                publish_req(audience, vec![app_item(app2)]),
                None,
            )
            .await
            .unwrap();
        let p = feed_page(&w, &g, Some(at_g)).await;
        assert_eq!(markers_of(&p, app2), want, "{audience:?}");
        at_g = cursor(&p);
    }

    // The revocation closes the publication: the guest loses the second app too.
    w.approve_public_apps(false).await;
    let p = feed_page(&w, &g, Some(at_g)).await;
    assert_eq!(markers_of(&p, app2), vec![crate::journal::Access::Lost]);
    assert!(markers_of(&p, w.app).is_empty());
    at_g = cursor(&p);
    let pm = feed_page(&w, &m, Some(at_m)).await;
    assert!(
        !markers_of(&pm, app2).contains(&crate::journal::Access::Lost),
        "the member still sees it"
    );

    // Published again, then moved out: nothing, then lost.
    w.approve_public_apps(true).await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::SignedIn, vec![app_item(w.app)]),
            None,
        )
        .await
        .unwrap();
    let p = feed_page(&w, &g, Some(at_g)).await;
    assert!(markers_of(&p, w.app).is_empty());
    at_g = cursor(&p);
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    let p = feed_page(&w, &g, Some(at_g)).await;
    assert_eq!(markers_of(&p, w.app), vec![crate::journal::Access::Lost]);

    // An agent of the guest whose scope is another subtree learns no item it never could see:
    // no marker for the second app, which was never inside its subtree (Kimi's re-check, 5).
    let mut scoped = agent_ctx(w.team.id, guest.id);
    scoped.scope = Some(Scope {
        subtree: Some(w.other_folder),
        max_role: Role::Manage,
        expires_at: None,
    });
    let p = feed_page(&w, &scoped, None).await;
    assert!(markers_of(&p, app2).is_empty(), "{:?}", p.resync);
    // The first app moved into its subtree only at the end, by a move that also closed its
    // publication: the earlier removals (outside the subtree) give no marker, and the move-out
    // cleanup gives none either, because just before it the app was outside the subtree
    // (Kimi's second re-check).
    assert!(markers_of(&p, w.app).is_empty(), "{:?}", p.resync);

    // A genuine removal inside the subtree still gives `lost` to the scoped agent.
    let inner = w.make_folder(w.other_folder, "Inner").await;
    let app3 = w.make_app(inner, "Map").await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            inner,
            publish_req(Audience::SignedIn, vec![app_item(app3)]),
            None,
        )
        .await
        .unwrap();
    let at_s = cursor(&feed_page(&w, &scoped, None).await);
    w.s.publications
        .update(
            &w.owner_ctx(),
            inner,
            publish_req(Audience::Private, vec![]),
            None,
        )
        .await
        .unwrap();
    let p = feed_page(&w, &scoped, Some(at_s)).await;
    assert_eq!(markers_of(&p, app3), vec![crate::journal::Access::Lost]);

    // The agent's subtree root lies inside the project folder and moves out of it: the agent
    // could see the app before and loses it (Kimi's third re-check).
    let p2 = w.make_folder(w.team.root_node_id, "Second project").await;
    let r2 = w.make_folder(p2, "Corner").await;
    let app4 = w.make_app(r2, "Notes app").await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            p2,
            publish_req(Audience::SignedIn, vec![app_item(app4)]),
            None,
        )
        .await
        .unwrap();
    let mut corner = agent_ctx(w.team.id, guest.id);
    corner.scope = Some(Scope {
        subtree: Some(r2),
        max_role: Role::Manage,
        expires_at: None,
    });
    let at_c = cursor(&feed_page(&w, &corner, None).await);
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            r2,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    let p = feed_page(&w, &corner, Some(at_c)).await;
    assert_eq!(markers_of(&p, app4), vec![crate::journal::Access::Lost]);
}

/// A save that passed the service's approval check before a revocation is refused by the store,
/// which checks the approval again under its write lock (the race of T-199).
#[tokio::test]
async fn the_store_refuses_a_save_after_the_approval_is_revoked() {
    let w = world().await;
    w.approve_public_apps(false).await;
    for audience in [Audience::SignedIn, Audience::Public] {
        let err = api_error(
            w.s.publications
                .store()
                .save(
                    &w.owner_ctx(),
                    w.project,
                    None,
                    audience,
                    vec![app_item(w.app)],
                    w.owner,
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(err.hint.as_deref(), Some("public_apps_not_allowed"));
    }
    assert!(w.public_tuples().is_empty());
    // Audience private needs no approval.
    w.s.publications
        .store()
        .save(
            &w.owner_ctx(),
            w.project,
            None,
            Audience::Private,
            Vec::new(),
            w.owner,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn tenant_isolation_refuses_other_tenant_item_and_isolates_reads() {
    let w = world().await;
    let owner_b =
        w.s.identity
            .upsert_from_login(&login("owner-b"))
            .await
            .unwrap();
    let team_b =
        w.s.tenants
            .create_team(&Actor::user(owner_b.id), "Beta".into())
            .await
            .unwrap();
    let ctx_b = ctx(team_b.id, owner_b.id);
    w.s.apps
        .set_tenant_approval(
            team_b.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    let proj_b =
        w.s.nodes
            .create(
                &ctx_b,
                NewNode {
                    parent_id: team_b.root_node_id,
                    name: "B Project".into(),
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

    // Tenant B cannot publish tenant A's app (looks like a missing node: 404).
    let err = api_error(
        w.s.publications
            .update(
                &ctx_b,
                proj_b,
                UpdatePublicationRequest {
                    audience: Audience::Public,
                    items: vec![app_item(w.app)],
                },
                None,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::NotFound);

    // Publishing tenant A's app gives tenant B nothing on tenant B's context.
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            UpdatePublicationRequest {
                audience: Audience::SignedIn,
                items: vec![app_item(w.app)],
            },
            None,
        )
        .await
        .unwrap();
    let err = api_error(w.s.nodes.get(&ctx_b, w.app).await.unwrap_err());
    assert_eq!(err.code, ErrorCode::NotFound);
    let err = api_error(w.s.publications.get(&ctx_b, w.project).await.unwrap_err());
    assert_eq!(err.code, ErrorCode::NotFound);
}

/// Postgres end-to-end test: `PgPublicationStore` atomic save + outbox + `PgNodeStore` move,
/// trash and purge cleanup + tenant isolation.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_publication_lifecycle_and_isolation(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        publication_lifecycle_and_isolation_on,
    )
    .await;
}

async fn publication_lifecycle_and_isolation_on(pool: sqlx::PgPool) {
    // Row-level security is not forced on `project_publications` here, so only the queries'
    // `tenant_id` filters keep another tenant away from the rows (the mutation
    // `publication-tenant-filter-postgres`).
    sqlx::query("alter table project_publications no force row level security")
        .execute(&pool)
        .await
        .unwrap();
    let w = pg_world(pool).await;
    postgres_lifecycle(w).await;
}

/// The Postgres stores (nodes, typed nodes, journal, identity, apps, publications) over `pool`,
/// with the in-memory engine.
/// The world over Postgres stores. Its services keep `pool` past the test (the in-memory parts
/// of [`Services::in_memory`] hold one another, and the provider registry with them, and
/// `apps::install` registers a provider over `pool` there), so the tests run on a pool of their
/// own that they close at the end, never on sqlx's shared pool (backlog T-222, card OPS-7).
async fn pg_world(pool: sqlx::PgPool) -> World {
    let mut s = Services::in_memory();
    let authz = Arc::new(MemoryAuthz::default());
    s.authz = authz.clone();
    s.freshness = Arc::new(crate::authz::outbox::PgFreshness::new(pool.clone()));
    s.journal = Arc::new(crate::journal::postgres::PgJournal::new(pool.clone()));
    let nodes: Arc<dyn NodeStore> = Arc::new(crate::nodes::postgres::PgNodeStore::new(
        pool.clone(),
        authz.clone(),
    ));
    s.nodes = nodes.clone();
    s.typed_nodes = Arc::new(crate::providers::postgres::PgTypedNodeStore::new(
        pool.clone(),
    ));
    let id_settings = crate::identity::setup::IdentitySettings::default();
    crate::identity::setup::install(&mut s, &id_settings, Some(pool.clone())).unwrap();
    crate::apps::install(&mut s, crate::apps::AppParts::postgres(pool.clone())).unwrap();
    install_postgres(&mut s, pool.clone());
    world_with(s, authz).await
}

async fn postgres_lifecycle(w: World) {
    let anon = SubjectRef::anonymous("pg-visitor");

    // Publish app -> tuple in authz, access raised to Public, stored in Postgres.
    let (pub_row, rev) =
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::Public,
                    items: vec![app_item(w.app)],
                },
                None,
            )
            .await
            .unwrap();
    assert_eq!(pub_row.audience, Audience::Public);
    assert!(
        w.authz
            .check(&anon, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(w.project), None)
            .await
            .unwrap()
    );
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(app_row.settings.access, Access::Public);

    // Another tenant cannot read this row even directly from the store.
    assert!(
        w.s.publications
            .store()
            .get(TenantId::new(), w.project)
            .await
            .unwrap()
            .is_none()
    );

    // If-Match mismatch returns 412.
    let err = api_error(
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                UpdatePublicationRequest {
                    audience: Audience::Private,
                    items: Vec::new(),
                },
                Some(rev - 1),
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code, ErrorCode::PreconditionFailed);

    // Moving the app out of the project removes it and its tuple in the same transaction.
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    assert!(
        !w.authz
            .check(&anon, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, w.app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(app_row.settings.access, Access::Platform);
    let (after_move, _) =
        w.s.publications
            .get(&w.owner_ctx(), w.project)
            .await
            .unwrap();
    assert_eq!(after_move.audience, Audience::Private);
    assert!(after_move.items.is_empty());

    // Move back, republish, then trash the project folder and purge it (verifies FK cleanup).
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.project,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            UpdatePublicationRequest {
                audience: Audience::SignedIn,
                items: vec![app_item(w.app)],
            },
            None,
        )
        .await
        .unwrap();
    let stranger = SubjectRef::user(UserId::new());
    assert!(
        w.authz
            .check(&stranger, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    w.s.nodes
        .trash(&w.owner_ctx(), w.project, None)
        .await
        .unwrap();
    assert!(
        !w.authz
            .check(&stranger, "view", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
    w.s.nodes.purge(&w.owner_ctx(), w.project).await.unwrap();
}

/// T-199 on Postgres: a revoked approval (the plain change and the audited one of the admin
/// console) closes the open publications in its own transaction; a later save is refused by the
/// store; a removal never raises a lowered app back to `public`.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_revoked_approval_closes_publications(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        revoked_approval_closes_publications_on,
    )
    .await;
}

async fn revoked_approval_closes_publications_on(pool: sqlx::PgPool) {
    let w = pg_world(pool).await;
    let outsider = SubjectRef::user(UserId::new());
    let uses = |node: NodeId| {
        let authz = w.authz.clone();
        let outsider = outsider.clone();
        async move {
            authz
                .check(&outsider, "use", &ObjectRef::node(node), None)
                .await
                .unwrap()
        }
    };
    let owner = w.owner_ctx();
    let publish = |audience: Audience| {
        w.s.publications.update(
            &owner,
            w.project,
            publish_req(audience, vec![app_item(w.app)]),
            None,
        )
    };

    // The plain change.
    publish(Audience::SignedIn).await.unwrap();
    assert!(uses(w.app).await);
    w.approve_public_apps(false).await;
    assert!(!uses(w.app).await, "a revoked approval takes use away");
    let row =
        w.s.publications
            .store()
            .get(w.team.id, w.project)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.audience, Audience::Private);
    assert!(row.items.is_empty());
    let err = api_error(
        w.s.publications
            .store()
            .save(
                &w.owner_ctx(),
                w.project,
                None,
                Audience::SignedIn,
                vec![app_item(w.app)],
                w.owner,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(err.hint.as_deref(), Some("public_apps_not_allowed"));
    assert!(!uses(w.app).await);

    // The audited change of the admin console, with audience public (access raised, then lowered).
    w.approve_public_apps(true).await;
    publish(Audience::Public).await.unwrap();
    assert_eq!(access_of(&w, w.app).await, Access::Public);
    let admin_ctx = w.admin_ctx();
    w.s.apps
        .set_tenant_approval_audited(
            ApprovalChange {
                public_apps: Some(false),
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
            &admin_ctx,
            crate::audit::NewAuditEntry::new(crate::admin::APPROVAL_CHANGED)
                .target("tenant", w.team.id)
                .data(json!({ "public_apps": false, "reason": "test" })),
            w.s.audit.as_ref(),
        )
        .await
        .unwrap();
    assert!(w.public_tuples().is_empty());
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
    let row =
        w.s.publications
            .store()
            .get(w.team.id, w.project)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.audience, Audience::Private);

    // A removal (move out) never raises a lowered app back to `public`.
    w.approve_public_apps(true).await;
    publish_public_app_then_lower(&w, w.app, &w.owner_ctx()).await;
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(access_of(&w, w.app).await, Access::Platform);
    assert!(w.public_tuples().is_empty());
}

/// T-199 on Postgres: a move by a member that removes one app never raises a lowered app that
/// stays in the publication (Kimi re-check, finding 1).
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_cleanup_never_raises_a_lowered_app_that_stays(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        cleanup_never_raises_a_lowered_app_that_stays_on,
    )
    .await;
}

async fn cleanup_never_raises_a_lowered_app_that_stays_on(pool: sqlx::PgPool) {
    let w = pg_world(pool).await;
    let second = publish_two_and_lower_the_second(&w).await;
    grant_member_move_rights(&w).await;
    w.s.nodes
        .move_node(
            &w.member_ctx(),
            w.app,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    let row =
        w.s.publications
            .store()
            .get(w.team.id, w.project)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.items, vec![app_item(second)]);
    assert_eq!(access_of(&w, second).await, Access::Platform);
}

/// T-199 on Postgres, the race of the Kimi re-check (finding 2): the revocation transaction has
/// changed the approval and closed what it saw, but has not committed; a first `signed_in` save
/// starts then. The save must wait for the publication lock and then read the revocation, never
/// commit a publication that the revocation did not see.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_save_racing_a_revocation_is_refused(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        a_save_racing_a_revocation_is_refused_on,
    )
    .await;
}

async fn a_save_racing_a_revocation_is_refused_on(pool: sqlx::PgPool) {
    let w = pg_world(pool.clone()).await;
    let mut revoke = crate::journal::postgres::begin_tenant(&pool, w.team.id)
        .await
        .unwrap();
    sqlx::query(
        "update tenant_app_settings set public_apps_approved_at = null, \
         public_apps_approved_by = null where tenant_id = $1",
    )
    .bind(w.team.id.0)
    .execute(&mut *revoke)
    .await
    .unwrap();
    assert_eq!(
        postgres::close_after_approval_revoked(&mut revoke, w.team.id)
            .await
            .unwrap(),
        None,
        "nothing is published yet"
    );
    let owner = w.owner_ctx();
    let save = w.s.publications.update(
        &owner,
        w.project,
        publish_req(Audience::SignedIn, vec![app_item(w.app)]),
        None,
    );
    let commit = async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        revoke.commit().await.unwrap();
    };
    let (saved, ()) = tokio::join!(save, commit);
    let err = api_error(saved.unwrap_err());
    assert_eq!(err.hint.as_deref(), Some("public_apps_not_allowed"));
    assert!(w.public_tuples().is_empty());
    let outsider = SubjectRef::user(UserId::new());
    assert!(
        !w.authz
            .check(&outsider, "use", &ObjectRef::node(w.app), None)
            .await
            .unwrap()
    );
}

/// T-199 on Postgres, the lock order of the Kimi re-check (finding 3): a transaction that holds
/// the publication lock and then writes a journal entry (as a save or a revocation does) never
/// deadlocks with a move or a trash, which take the publication lock before their own journal
/// entry. Before the fix the move held the journal counter while it waited for the lock.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_publication_writers_and_moves_take_locks_in_one_order(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        publication_writers_and_moves_take_locks_in_one_order_on,
    )
    .await;
}

async fn publication_writers_and_moves_take_locks_in_one_order_on(pool: sqlx::PgPool) {
    let w = pg_world(pool.clone()).await;
    // Something is published, so the move and trash cleanups take the publication lock.
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::SignedIn, vec![app_item(w.app)]),
            None,
        )
        .await
        .unwrap();
    // Unrelated nodes, so no node row lock serializes the two transactions.
    let file = w.make_folder(w.other_folder, "Notes").await;
    let elsewhere = w.make_folder(w.team.root_node_id, "Elsewhere").await;
    let trash_me = w.make_folder(w.other_folder, "Old").await;
    let (tenant, project, app) = (w.team.id, w.project, w.app);
    for step in ["move", "trash"] {
        let mut writer = crate::journal::postgres::begin_tenant(&pool, w.team.id)
            .await
            .unwrap();
        postgres::lock_publications(&mut writer, w.team.id)
            .await
            .unwrap();
        let owner = w.owner_ctx();
        let node_write = async {
            if step == "move" {
                w.s.nodes
                    .move_node(
                        &owner,
                        file,
                        MoveRequest {
                            parent_id: elsewhere,
                            name: None,
                            on_conflict: OnConflict::Fail,
                            if_revision: None,
                        },
                    )
                    .await
                    .map(|_| ())
            } else {
                w.s.nodes.trash(&owner, trash_me, None).await.map(|_| ())
            }
        };
        let writer_side = async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let r = crate::journal::postgres::append(
                &mut writer,
                &platform_ctx(tenant),
                crate::journal::NewEntry {
                    node_id: Some(project),
                    revision: None,
                    event: EventType::ProjectPublicationChanged,
                    data: publication_changed_data(Audience::SignedIn, &[app_item(app)]),
                },
            )
            .await;
            r.map(|_| ())?;
            writer.commit().await.map_err(Error::from)
        };
        let (node_result, writer_result) = tokio::join!(node_write, writer_side);
        node_result.unwrap_or_else(|e| panic!("{step}: {e:?}"));
        writer_result.unwrap_or_else(|e| panic!("{step}: the publication writer: {e:?}"));
    }
}

/// The number of backends of this test's database that wait for a lock (a row lock wait shows in
/// `pg_locks` as a `transactionid` lock with no database, so `pg_stat_activity` is asked).
async fn lock_waiters(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar(
        "select count(*) from pg_stat_activity \
         where datname = current_database() and wait_event_type = 'Lock'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Waits until `n` backends of this test's database wait for a lock (at most 10 s).
async fn until_lock_waiters(pool: &sqlx::PgPool, n: i64) {
    let since = std::time::Instant::now();
    while lock_waiters(pool).await < n {
        assert!(
            since.elapsed() < std::time::Duration::from_secs(10),
            "{n} transactions never waited for a lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Kimi's independent review of V-1a round 2, finding 3: a save and a trash of its project
/// folder never deadlock. A third transaction holds the app's row, so the save waits on it first
/// and then the trash starts. Before the fix the save waited at the app row (its share lock comes
/// before the project folder) while the trash took the project folder and then waited at the app
/// row too; once the row was free, the save got its share lock and waited for the folder, and
/// the trash waited for the app: Postgres reported a deadlock. Now the save takes the publication
/// lock first and the trash waits for it before it locks any node row.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_save_and_a_trash_of_its_project_never_deadlock(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        a_save_and_a_trash_of_its_project_never_deadlock_on,
    )
    .await;
}

async fn a_save_and_a_trash_of_its_project_never_deadlock_on(pool: sqlx::PgPool) {
    let w = pg_world(pool.clone()).await;
    let mut holder = crate::journal::postgres::begin_tenant(&pool, w.team.id)
        .await
        .unwrap();
    sqlx::query("select id from nodes where tenant_id = $1 and id = $2 for update")
        .bind(w.team.id.0)
        .bind(w.app.0)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let owner = w.owner_ctx();
    let base = lock_waiters(&pool).await;
    let save = async {
        w.s.publications
            .update(
                &owner,
                w.project,
                publish_req(Audience::SignedIn, vec![app_item(w.app)]),
                None,
            )
            .await
            .map(|_| ())
    };
    let trash = async {
        until_lock_waiters(&pool, base + 1).await;
        w.s.nodes.trash(&owner, w.project, None).await.map(|_| ())
    };
    let release = async {
        until_lock_waiters(&pool, base + 2).await;
        holder.commit().await.unwrap();
    };
    let (save_result, trash_result, ()) =
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(save, trash, release)
        })
        .await
        .expect("the save and the trash finish");
    save_result.unwrap_or_else(|e| panic!("the save: {e:?}"));
    trash_result.unwrap_or_else(|e| panic!("the trash: {e:?}"));
    // The trash came second, so it closed the publication.
    let row =
        w.s.publications
            .store()
            .get(w.team.id, w.project)
            .await
            .unwrap()
            .expect("the publication row");
    assert_eq!(row.audience, Audience::Private);
    assert!(row.items.is_empty());
}

// ------------------------------------------------------------------------- V-1b: public databases

fn db_item(node_id: NodeId, tables: &[&str]) -> PublicationItem {
    PublicationItem {
        node_id,
        kind: ItemKind::Database,
        public_schema: Some(tables.iter().map(|s| (*s).to_string()).collect()),
    }
}

#[test]
fn tuple_diff_for_database_writes_only_public_schema_reader() {
    let db = NodeId::new();
    let updates = tuple_diff(
        Audience::Private,
        &[],
        Audience::Public,
        &[db_item(db, &["public.plants"])],
        &[],
    );
    assert_eq!(
        updates,
        vec![RelationshipUpdate::Touch(tuples::public_schema_reader(
            db,
            SubjectRef::any_anonymous()
        ))]
    );

    // Switching from public to signed_in replaces only the public_schema_reader tuple.
    let updates = tuple_diff(
        Audience::Public,
        &[db_item(db, &["public.plants"])],
        Audience::SignedIn,
        &[db_item(db, &["public.plants"])],
        &[],
    );
    assert_eq!(
        updates,
        vec![
            RelationshipUpdate::Delete(tuples::public_schema_reader(
                db,
                SubjectRef::any_anonymous()
            )),
            RelationshipUpdate::Touch(tuples::public_schema_reader(db, SubjectRef::any_user())),
        ]
    );

    // Unpublishing deletes public_schema_reader.
    let updates = tuple_diff(
        Audience::SignedIn,
        &[db_item(db, &["public.plants"])],
        Audience::Private,
        &[],
        &[],
    );
    assert_eq!(
        updates,
        vec![RelationshipUpdate::Delete(tuples::public_schema_reader(
            db,
            SubjectRef::any_user()
        ))]
    );
}

#[tokio::test]
async fn publish_database_writes_non_inheriting_relation_and_branches_stay_unreadable() {
    use crate::databases::branches::CreateBranch;
    use crate::databases::classes::{ConfirmItem, ConfirmRequest};
    use crate::databases::query::{
        Masking, PublicQueryCache, PublicQueryConfig, PublicQueryRequest, query_public,
    };
    use crate::providers::DataCopy;
    use ruum_dbengine::DataClass;

    let w = world().await;
    // Add a guest of the tenant with NO grants on the project or database.
    let guest_user =
        w.s.identity
            .upsert_from_login(&login("guest-pub-db"))
            .await
            .unwrap();
    let (_, inv_token) =
        w.s.tenants
            .invite(
                &w.owner_ctx(),
                guest_user.email.clone(),
                MemberRole::Guest,
                None,
            )
            .await
            .unwrap();
    w.s.tenants
        .accept_invitation(&Actor::user(guest_user.id), &inv_token)
        .await
        .unwrap();
    let guest_ctx = ctx(w.team.id, guest_user.id);
    let stranger_id = UserId::new();
    let anon = SubjectRef::anonymous("v1b-anon");
    let stranger = SubjectRef::user(stranger_id);
    let guest_subj = SubjectRef::user(guest_user.id);

    // Provision a database with a public table (`plants`) and a private table (`private_notes`).
    let db = w.make_db(w.project, "garden-v1b").await;
    w.wait_db_ready(db).await;
    w.exec_owner_sql(
        db,
        "create table plants (id integer primary key, latin_name text not null, \
         email text, secret_tok text, unconfirmed_note text)",
    )
    .await;
    w.exec_owner_sql(
        db,
        "create table private_notes (id integer primary key, body text)",
    )
    .await;
    w.exec_owner_sql(
        db,
        "insert into plants (id, latin_name, email, secret_tok, unconfirmed_note) values \
         (1, 'Rosa canina', 'alice@example.test', 'tok-secret-1', 'raw-note-1'), \
         (2, 'Bellis perennis', 'bob@example.test', null, 'raw-note-2'), \
         (3, 'Pinus sylvestris', 'alice@example.test', 'tok-secret-3', null)",
    )
    .await;
    w.exec_owner_sql(
        db,
        "insert into private_notes (id, body) values (1, 'top-secret-row')",
    )
    .await;
    w.s.databases
        .confirm_columns(
            &w.owner_ctx(),
            "https://ruum.test",
            db,
            ConfirmRequest {
                columns: vec![
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "id".into(),
                        class: DataClass::Normal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "latin_name".into(),
                        class: DataClass::Normal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "email".into(),
                        class: DataClass::Personal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "secret_tok".into(),
                        class: DataClass::Secret,
                    },
                ],
            },
            None,
        )
        .await
        .unwrap();

    // Create a `data: full` branch BEFORE publication.
    let branch_before =
        w.s.databases
            .create_branch(
                &w.owner_ctx(),
                db,
                CreateBranch {
                    name: "full-before".into(),
                    data: DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    w.wait_db_ready(branch_before).await;

    // Empty / invalid public_schema must be refused 422 and write no tuples.
    for bad_schema in [
        None,
        Some(vec![]),
        Some(vec!["main.no_such_table".into()]),
        Some(vec!["pg_catalog.pg_class".into()]),
        Some(vec!["public.plants".into()]),
        Some(vec!["plants".into()]),
        Some(vec!["main.plants".into(), "main.plants".into()]),
    ] {
        let err = api_error(
            w.s.publications
                .update(
                    &w.owner_ctx(),
                    w.project,
                    publish_req(
                        Audience::Public,
                        vec![PublicationItem {
                            node_id: db,
                            kind: ItemKind::Database,
                            public_schema: bad_schema,
                        }],
                    ),
                    None,
                )
                .await
                .unwrap_err(),
        );
        assert_eq!(err.code, ErrorCode::ValidationFailed, "{err:?}");
    }
    assert!(w.public_tuples().is_empty());

    // Publish database with `main.plants` only.
    let (pub_row, _) =
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                publish_req(Audience::Public, vec![db_item(db, &["main.plants"])]),
                None,
            )
            .await
            .unwrap();
    assert_eq!(pub_row.audience, Audience::Public);
    assert_eq!(pub_row.items.len(), 1);
    assert_eq!(
        pub_row.items[0].public_schema,
        Some(vec!["main.plants".to_string()])
    );

    // Create a second `data: full` branch AFTER publication.
    let branch_after =
        w.s.databases
            .create_branch(
                &w.owner_ctx(),
                db,
                CreateBranch {
                    name: "full-after".into(),
                    data: DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    w.wait_db_ready(branch_after).await;

    // ONLY `public_schema_reader@anonymous:*` on `db` exists; NEVER `viewer`.
    assert_eq!(
        w.public_tuples(),
        vec![tuples::public_schema_reader(
            db,
            SubjectRef::any_anonymous()
        )]
    );
    assert!(
        w.authz
            .check(&anon, "read_public_schema", &ObjectRef::node(db), None)
            .await
            .unwrap()
    );
    // Branches (before and after) and the project folder NEVER inherit `read_public_schema`,
    // `view` or `query_read`.
    for target in [branch_before, branch_after, w.project] {
        for perm in ["read_public_schema", "view", "query_read"] {
            for subj in [&anon, &stranger, &guest_subj] {
                assert!(
                    !w.authz
                        .check(subj, perm, &ObjectRef::node(target), None)
                        .await
                        .unwrap(),
                    "target {target} must not grant {perm} to {subj:?}"
                );
            }
        }
    }
    // `db` itself also NEVER grants `view` or `query_read` to anonymous, outsider or guest.
    for perm in ["view", "query_read"] {
        for subj in [&anon, &stranger, &guest_subj] {
            assert!(
                !w.authz
                    .check(subj, perm, &ObjectRef::node(db), None)
                    .await
                    .unwrap(),
                "db must not grant {perm} to {subj:?}"
            );
        }
    }

    // Tenant guest gets 404 on authenticated `queryDatabase` on `db` and on both branches.
    for target in [db, branch_before, branch_after] {
        let err = api_error(
            crate::databases::query::query(
                &w.s.databases,
                &guest_ctx,
                target,
                crate::databases::query::QueryRequest {
                    sql: "select * from plants".into(),
                    params: vec![],
                    mode: None,
                    max_rows: None,
                    timeout_ms: None,
                    approval_id: None,
                },
            )
            .await
            .unwrap_err(),
        );
        assert_eq!(
            err.code,
            ErrorCode::NotFound,
            "guest must get 404 on {target}"
        );
    }

    // Public queries succeed for EVERY caller kind (anonymous, signed-in outsider, guest, owner)
    // and ALWAYS mask personal, unconfirmed and secret columns as hidden markers (never plain
    // text, never pseudonyms).
    let cfg = PublicQueryConfig::default();
    let cache = PublicQueryCache::new();
    for caller in [None, Some(stranger_id), Some(guest_user.id), Some(w.owner)] {
        let ans = query_public(
            &w.s,
            w.team.id,
            db,
            caller,
            PublicQueryRequest {
                sql: "select id, latin_name, email, secret_tok, unconfirmed_note from plants order by id".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &cfg,
            &cache,
        )
        .await
        .unwrap();
        assert!(ans.cache_public);
        let res = ans.result;
        assert_eq!(res.row_count, 3);
        assert_eq!(res.columns[0].masking, Masking::None);
        assert_eq!(res.columns[1].masking, Masking::None);
        assert_eq!(res.columns[2].masking, Masking::Hidden);
        assert_eq!(res.columns[3].masking, Masking::Hidden);
        assert_eq!(res.columns[4].masking, Masking::Hidden);
        assert_eq!(res.rows[0][0], json!(1));
        assert_eq!(res.rows[0][1], json!("Rosa canina"));
        assert_eq!(
            res.rows[0][2],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(
            res.rows[0][3],
            json!({ "$ruum": "hidden", "class": "secret" })
        );
        assert_eq!(
            res.rows[0][4],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        // NULL stays NULL.
        assert_eq!(res.rows[1][3], json!(null));
        assert_eq!(res.rows[2][4], json!(null));
        let serialized = serde_json::to_string(&res).unwrap();
        for forbidden in [
            "alice@example.test",
            "bob@example.test",
            "tok-secret-1",
            "tok-secret-3",
            "raw-note-1",
            "raw-note-2",
            "pseudonym",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "leaked {forbidden:?} to caller {caller:?}: {serialized}"
            );
        }
    }

    // Second identical call hits the short cache.
    let hit = query_public(
        &w.s,
        w.team.id,
        db,
        None,
        PublicQueryRequest {
            sql:
                "select id, latin_name, email, secret_tok, unconfirmed_note from plants order by id"
                    .into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &cfg,
        &cache,
    )
    .await
    .unwrap();
    assert!(hit.cache_hit);

    // Row cap truncates results.
    let capped = query_public(
        &w.s,
        w.team.id,
        db,
        None,
        PublicQueryRequest {
            sql: "select id, latin_name from plants order by id".into(),
            params: vec![],
            max_rows: Some(2),
            timeout_ms: None,
        },
        &cfg,
        &cache,
    )
    .await
    .unwrap();
    assert_eq!(capped.result.row_count, 2);
    assert!(capped.result.truncated);
    assert_eq!(capped.result.truncated_reason, Some("max_rows"));

    // Non-public table, catalog, writes, and linking/oracle queries are refused.
    for bad_sql in [
        "select * from private_notes",
        "select * from plants where id in (select id from private_notes)",
        "select * from sqlite_master",
        "select * from pg_class",
        "select a.id, b.id from plants a join plants b on a.email = b.email",
        "select id from plants where email = 'alice@example.test'",
        "select distinct email from plants",
        "select id from plants group by email",
        "select id from plants order by email",
        "select count(distinct email) from plants",
        "select lower(email) from plants",
    ] {
        let err = api_error(
            query_public(
                &w.s,
                w.team.id,
                db,
                None,
                PublicQueryRequest {
                    sql: bad_sql.into(),
                    params: vec![],
                    max_rows: None,
                    timeout_ms: None,
                },
                &cfg,
                &cache,
            )
            .await
            .unwrap_err(),
        );
        assert_eq!(
            err.code,
            ErrorCode::StatementNotAllowed,
            "{bad_sql}: got {err:?}"
        );
    }
    let write_err = api_error(
        query_public(
            &w.s,
            w.team.id,
            db,
            None,
            PublicQueryRequest {
                sql: "delete from plants where id = 1".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &cfg,
            &cache,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(write_err.code, ErrorCode::ReadOnlyQuery);

    // Branches are 404 through query_public.
    for b in [branch_before, branch_after] {
        let err = api_error(
            query_public(
                &w.s,
                w.team.id,
                b,
                None,
                PublicQueryRequest {
                    sql: "select * from plants".into(),
                    params: vec![],
                    max_rows: None,
                    timeout_ms: None,
                },
                &cfg,
                &cache,
            )
            .await
            .unwrap_err(),
        );
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    // Tightening a column's class invalidates the cache immediately.
    w.s.databases
        .confirm_columns(
            &w.owner_ctx(),
            "https://ruum.test",
            db,
            ConfirmRequest {
                columns: vec![ConfirmItem {
                    schema: "main".into(),
                    table: "plants".into(),
                    column: "latin_name".into(),
                    class: DataClass::Personal,
                }],
            },
            None,
        )
        .await
        .unwrap();
    let after_tighten = query_public(
        &w.s,
        w.team.id,
        db,
        None,
        PublicQueryRequest {
            sql:
                "select id, latin_name, email, secret_tok, unconfirmed_note from plants order by id"
                    .into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &cfg,
        &cache,
    )
    .await
    .unwrap();
    assert!(!after_tighten.cache_hit);
    assert_eq!(
        after_tighten.result.rows[0][1],
        json!({ "$ruum": "hidden", "class": "personal" })
    );

    // Switch to `signed_in`: anonymous gets 404, signed-in outsider gets 200 (still masked!).
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::SignedIn, vec![db_item(db, &["main.plants"])]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        w.public_tuples(),
        vec![tuples::public_schema_reader(db, SubjectRef::any_user())]
    );
    let anon_err = api_error(
        query_public(
            &w.s,
            w.team.id,
            db,
            None,
            PublicQueryRequest {
                sql: "select id from plants".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &cfg,
            &cache,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(anon_err.code, ErrorCode::NotFound);
    let signed_in_ok = query_public(
        &w.s,
        w.team.id,
        db,
        Some(stranger_id),
        PublicQueryRequest {
            sql: "select id, email from plants order by id".into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &cfg,
        &cache,
    )
    .await
    .unwrap();
    assert!(!signed_in_ok.cache_public);
    assert_eq!(
        signed_in_ok.result.rows[0][1],
        json!({ "$ruum": "hidden", "class": "personal" })
    );

    // Revoking public-apps approval closes the signed_in database publication immediately.
    w.approve_public_apps(false).await;
    assert!(w.public_tuples().is_empty());
    let revoked_err = api_error(
        query_public(
            &w.s,
            w.team.id,
            db,
            Some(stranger_id),
            PublicQueryRequest {
                sql: "select id from plants".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &cfg,
            &cache,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(revoked_err.code, ErrorCode::NotFound);

    // Re-approving does not reopen it; republishing and unpublishing removes the tuple.
    w.approve_public_apps(true).await;
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Public, vec![db_item(db, &["main.plants"])]),
            None,
        )
        .await
        .unwrap();
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Private, vec![]),
            None,
        )
        .await
        .unwrap();
    assert!(w.public_tuples().is_empty());
    let unpub_err = api_error(
        query_public(
            &w.s,
            w.team.id,
            db,
            None,
            PublicQueryRequest {
                sql: "select id from plants".into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &cfg,
            &cache,
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(unpub_err.code, ErrorCode::NotFound);

    // Republish then move out of project -> removes tuple and returns 404.
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Public, vec![db_item(db, &["main.plants"])]),
            None,
        )
        .await
        .unwrap();
    w.s.nodes
        .move_node(
            &w.owner_ctx(),
            db,
            MoveRequest {
                parent_id: w.other_folder,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    assert!(w.public_tuples().is_empty());
    assert!(
        w.s.publications
            .store()
            .published_database(w.team.id, db, true)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_public_database_lifecycle_and_isolation(
    _sqlx: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(
        connect,
        postgres_public_database_lifecycle_and_isolation_on,
    )
    .await;
}

async fn postgres_public_database_lifecycle_and_isolation_on(pool: sqlx::PgPool) {
    // Turn FORCE RLS off on `project_publications` so only the `tenant_id = $1` query filter
    // keeps another tenant out (kills `publication-public-db-tenant-filter-postgres.sh`).
    sqlx::query("alter table project_publications no force row level security")
        .execute(&pool)
        .await
        .unwrap();

    let mut s = Services::in_memory();
    let authz = Arc::new(MemoryAuthz::default());
    s.authz = authz.clone();
    s.freshness = Arc::new(crate::authz::outbox::PgFreshness::new(pool.clone()));
    s.journal = Arc::new(crate::journal::postgres::PgJournal::new(pool.clone()));
    let nodes: Arc<dyn NodeStore> = Arc::new(crate::nodes::postgres::PgNodeStore::new(
        pool.clone(),
        authz.clone(),
    ));
    s.nodes = nodes.clone();
    s.typed_nodes = Arc::new(crate::providers::postgres::PgTypedNodeStore::new(
        pool.clone(),
    ));
    let id_settings = crate::identity::setup::IdentitySettings::default();
    crate::identity::setup::install(&mut s, &id_settings, Some(pool.clone())).unwrap();
    let db_parts = crate::databases::DatabaseParts {
        engines: crate::databases::Engines::memory(),
        keys: Arc::new(crate::privacy::keys::TenantKeys::new(
            Arc::new(crate::privacy::keys::PgTenantKeyStore::new(pool.clone())),
            crate::databases::throwaway_kek(),
        )),
        store: Arc::new(crate::databases::PgDatabaseStore::new(pool.clone())),
        typed: Arc::new(crate::providers::postgres::PgTypedNodeStore::new(
            pool.clone(),
        )),
        columns: Arc::new(crate::databases::classes::postgres::PgColumnStore::new(
            pool.clone(),
        )),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: Arc::new(crate::databases::access::grants::PgGrantStore::new(
            pool.clone(),
        )),
        queries: Arc::new(crate::databases::query::PgQueryLog::new(pool.clone())),
    };
    crate::databases::install(&mut s, db_parts).unwrap();
    crate::apps::install(&mut s, crate::apps::AppParts::postgres(pool.clone())).unwrap();
    install_postgres(&mut s, pool.clone());
    let w = world_with(s, authz).await;

    let db = w.make_db(w.project, "pg-pub-db").await;
    w.wait_db_ready(db).await;
    w.exec_owner_sql(
        db,
        "create table plants (id integer primary key, name text)",
    )
    .await;
    w.exec_owner_sql(db, "insert into plants (id, name) values (1, 'Iris')")
        .await;

    // Publish database in Postgres.
    let (pub_row, _) =
        w.s.publications
            .update(
                &w.owner_ctx(),
                w.project,
                publish_req(Audience::Public, vec![db_item(db, &["main.plants"])]),
                None,
            )
            .await
            .unwrap();
    assert_eq!(pub_row.audience, Audience::Public);
    assert_eq!(
        w.public_tuples(),
        vec![tuples::public_schema_reader(
            db,
            SubjectRef::any_anonymous()
        )]
    );

    // Committed lookup finds it in the owning tenant, and NEVER in another tenant.
    let found =
        w.s.publications
            .store()
            .published_database(w.team.id, db, false)
            .await
            .unwrap()
            .expect("published in owning tenant");
    assert_eq!(found.public_tables, vec!["main.plants".to_string()]);
    assert!(
        w.s.publications
            .store()
            .published_database(TenantId::new(), db, true)
            .await
            .unwrap()
            .is_none(),
        "another tenant must not see this tenant's published database"
    );

    // Public query works end to end against PgPublicationStore.
    let ans = crate::databases::query::query_public(
        &w.s,
        w.team.id,
        db,
        None,
        crate::databases::query::PublicQueryRequest {
            sql: "select id, name from plants".into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &crate::databases::query::PublicQueryConfig::default(),
        &crate::databases::query::PublicQueryCache::new(),
    )
    .await
    .unwrap();
    assert_eq!(ans.result.row_count, 1);
    assert_eq!(
        ans.result.rows[0][1],
        json!({ "$ruum": "hidden", "class": "personal" })
    );

    // Trashing removes it from `project_publications` and deletes `public_schema_reader`.
    w.s.nodes.trash(&w.owner_ctx(), db, None).await.unwrap();
    assert!(w.public_tuples().is_empty());
    assert!(
        w.s.publications
            .store()
            .published_database(w.team.id, db, true)
            .await
            .unwrap()
            .is_none()
    );
}

/// Card PUBQ-2 (T-247 + T-249): end-to-end SQLite public query hardening — scoped AST check
/// blocks public-schema escapes and hidden-column oracles even without an engine lens, allows
/// listed views, and kills slow public queries with `504 statement_timeout`.
#[tokio::test]
async fn pubq2_sqlite_ast_escapes_and_slow_query_timeout() {
    use crate::databases::classes::{ConfirmItem, ConfirmRequest};
    use crate::databases::query::{
        PublicQueryCache, PublicQueryConfig, PublicQueryRequest, query_public,
    };
    use ruum_dbengine::DataClass;

    let w = world().await;
    let db = w.make_db(w.project, "garden-pubq2").await;
    w.wait_db_ready(db).await;
    w.exec_owner_sql(
        db,
        "create table plants (id integer primary key, latin_name text not null, email text)",
    )
    .await;
    w.exec_owner_sql(
        db,
        "create table private_notes (id integer primary key, secret_body text)",
    )
    .await;
    w.exec_owner_sql(
        db,
        "create view public_plants as select id, latin_name from plants",
    )
    .await;
    let mut values = Vec::new();
    for i in 1..=30 {
        values.push(format!("({i}, 'Plant {i}', 'p{i}@example.test')"));
    }
    w.exec_owner_sql(
        db,
        &format!(
            "insert into plants (id, latin_name, email) values {}",
            values.join(", ")
        ),
    )
    .await;
    w.exec_owner_sql(
        db,
        "insert into private_notes (id, secret_body) values (1, 'top-secret')",
    )
    .await;
    w.s.databases
        .confirm_columns(
            &w.owner_ctx(),
            "https://ruum.test",
            db,
            ConfirmRequest {
                columns: vec![
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "id".into(),
                        class: DataClass::Normal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "latin_name".into(),
                        class: DataClass::Normal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "plants".into(),
                        column: "email".into(),
                        class: DataClass::Personal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "public_plants".into(),
                        column: "id".into(),
                        class: DataClass::Normal,
                    },
                    ConfirmItem {
                        schema: "main".into(),
                        table: "public_plants".into(),
                        column: "latin_name".into(),
                        class: DataClass::Normal,
                    },
                ],
            },
            None,
        )
        .await
        .unwrap();

    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            UpdatePublicationRequest {
                audience: Audience::Public,
                items: vec![PublicationItem {
                    node_id: db,
                    kind: ItemKind::Database,
                    public_schema: Some(vec!["main.plants".into(), "main.public_plants".into()]),
                }],
            },
            None,
        )
        .await
        .unwrap();

    let cfg = PublicQueryConfig::default();
    let cache = PublicQueryCache::new();

    // Plain SELECT on public table and listed view succeeds; email is hidden.
    let ans = query_public(
        &w.s,
        w.team.id,
        db,
        None,
        PublicQueryRequest {
            sql: "select id, email from plants order by id limit 2".into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &cfg,
        &cache,
    )
    .await
    .unwrap();
    assert_eq!(ans.result.row_count, 2);
    assert_eq!(
        ans.result.rows[0][1],
        json!({ "$ruum": "hidden", "class": "personal" })
    );

    let view_ans = query_public(
        &w.s,
        w.team.id,
        db,
        None,
        PublicQueryRequest {
            sql: "select id, latin_name from public_plants order by id limit 2".into(),
            params: vec![],
            max_rows: None,
            timeout_ms: None,
        },
        &cfg,
        &cache,
    )
    .await
    .unwrap();
    assert_eq!(view_ans.result.row_count, 2);

    // Public-schema escape attempts and SQLite hidden-column oracles are all refused.
    for sql in [
        "select * from private_notes",
        "select id from plants union select id from private_notes",
        "select id from plants where id in (select id from private_notes)",
        "select id from plants where exists (select 1 from private_notes)",
        "select (select count(*) from private_notes) from plants",
        "select * from [private_notes]",
        "select * from sqlite_master",
        "select * from sqlite_schema",
        "select * from main.plants",
        "select * from temp.plants",
        "pragma table_info('plants')",
        "select rowid from plants",
        "with x as (select id from plants) select id from x",
        "select * from plants natural join public_plants",
        "select id from plants where email = 'p1@example.test'",
        "select id from plants order by email",
        "select distinct email from plants",
        "select id, count(*) over (partition by email) from plants",
        "select count(*) filter (where email is not null) from plants",
        "select id from (select * from plants) sub",
    ] {
        let err = query_public(
            &w.s,
            w.team.id,
            db,
            None,
            PublicQueryRequest {
                sql: sql.into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &cfg,
            &cache,
        )
        .await
        .expect_err(&format!("expected refused on SQLite: {sql}"));
        assert_eq!(
            err.to_api().code,
            ErrorCode::StatementNotAllowed,
            "{sql}: {err}"
        );
    }

    // Slow legitimate public query (30^6 = 729M cross-join combinations) is killed by timeout.
    let err = query_public(
        &w.s,
        w.team.id,
        db,
        None,
        PublicQueryRequest {
            sql: "select count(*) from plants a, plants b, plants c, plants d, plants e, plants f"
                .into(),
            params: vec![],
            max_rows: None,
            timeout_ms: Some(100),
        },
        &cfg,
        &cache,
    )
    .await
    .expect_err("slow public query must be killed by timeout");
    assert_eq!(
        err.to_api().code,
        ErrorCode::StatementTimeout,
        "expected StatementTimeout, got {err}"
    );
}

/// A view of `people` for the public (card PRIV-1, finding PV-10): its columns, all confirmed as
/// `normal`, published alone. Answers what an anonymous visitor gets for each statement.
async fn ask_published_view(view: &str, columns: &[&str], asks: &[&str]) -> Vec<Result<Value>> {
    use crate::databases::query::{
        PublicQueryCache, PublicQueryConfig, PublicQueryRequest, query_public,
    };
    let w = world().await;
    let db = w.make_db(w.project, "People").await;
    w.wait_db_ready(db).await;
    for sql in [
        "create table people (id integer primary key, team text, email text)",
        "insert into people values (1, 'red', 'mari@example.test'), (2, 'red', null)",
        view,
    ] {
        w.exec_owner_sql(db, sql).await;
    }
    let normal = |table: &str, column: &str| crate::databases::classes::ConfirmItem {
        schema: "main".into(),
        table: table.into(),
        column: column.into(),
        class: ruum_dbengine::DataClass::Normal,
    };
    let mut classes = vec![normal("people", "id"), normal("people", "team")];
    classes.extend(columns.iter().map(|c| normal("contacts", c)));
    w.s.databases
        .confirm_columns(
            &w.owner_ctx(),
            "https://ruum.test",
            db,
            crate::databases::classes::ConfirmRequest { columns: classes },
            None,
        )
        .await
        .unwrap();
    w.s.publications
        .update(
            &w.owner_ctx(),
            w.project,
            publish_req(Audience::Public, vec![db_item(db, &["main.contacts"])]),
            None,
        )
        .await
        .unwrap();
    let mut out = Vec::new();
    for sql in asks {
        let answer = query_public(
            &w.s,
            w.team.id,
            db,
            None,
            PublicQueryRequest {
                sql: (*sql).into(),
                params: vec![],
                max_rows: None,
                timeout_ms: None,
            },
            &PublicQueryConfig::default(),
            &PublicQueryCache::new(),
        )
        .await;
        out.push(answer.map(|a| json!(a.result.rows)));
    }
    out
}

#[tokio::test]
async fn a_published_view_column_over_a_personal_one_is_hidden_whatever_its_class() {
    let hidden = json!({ "$ruum": "hidden", "class": "personal" });
    let got = ask_published_view(
        "create view contacts as select id, email as ref, upper(email) as loud from people \
         where email is not null",
        &["id", "ref", "loud"],
        &[
            "select id, ref, loud from contacts",
            // Every way to link by it, or to change its shape, is refused.
            "select id from contacts where ref = 'x'",
            "select a.id, b.id from contacts a join contacts b on a.ref = b.ref",
            "select count(*) from contacts group by ref",
            "select substr(ref, 3) from contacts",
            "select substr(loud, 3) from contacts",
        ],
    )
    .await;
    let mut got = got.into_iter();
    assert_eq!(
        got.next().unwrap().unwrap(),
        json!([[1, hidden.clone(), hidden]])
    );
    for refused in got {
        assert_eq!(
            api_error(refused.unwrap_err()).code,
            ErrorCode::StatementNotAllowed
        );
    }
}
