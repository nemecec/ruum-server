//! The service and the provider on the in-memory services: create, get, settings and their
//! rules, slugs and retired slugs across tenants, the `copied`, `trashed`, `restored` and
//! `purged` hooks, the deployment reads and the long poll.

use super::*;
use crate::actor::PrincipalRef;
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::identity::VerifiedLogin;
use crate::nodes::{CopyRequest, NewNode};
use crate::providers::deliveries::{Backoff, DeliveryWorker};
use crate::sharing::Grantee;
use crate::tenants::Tenant;
use crate::{Services, UserId};
use serde_json::json;
use store::{Archive, DeploymentSource, MovedChange, NewDeployment};

struct World {
    s: Services,
    /// The same node store as `s.nodes`, for fault tests.
    mem_nodes: Arc<crate::nodes::memory::MemoryNodeStore>,
    team: Tenant,
    owner: UserId,
    member: UserId,
    guest: UserId,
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

/// A team `Garden Club` of `owner`, with `member` (a member) and `guest` (a guest with `edit` on
/// the folder `Projects`).
async fn world() -> World {
    world_named("Garden Club").await
}

async fn world_named(name: &str) -> World {
    let (s, handles) = Services::in_memory_with_handles();
    let mem_nodes = handles.nodes.clone();
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let member = s
        .identity
        .upsert_from_login(&login("member"))
        .await
        .unwrap();
    let guest = s.identity.upsert_from_login(&login("guest")).await.unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), name.into())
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
    s.sharing
        .add_grant(&o, folder, Grantee::User { id: guest.id }, Role::Edit)
        .await
        .unwrap();
    World {
        s,
        mem_nodes,
        team,
        owner: owner.id,
        member: member.id,
        guest: guest.id,
        folder,
    }
}

impl World {
    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    fn m(&self) -> Context {
        ctx(self.team.id, self.member)
    }

    async fn approve(&self) {
        self.s
            .apps
            .set_tenant_approval(
                self.team.id,
                ApprovalChange {
                    public_apps: Some(true),
                    custom_domains: Some(true),
                    by: "admin@ruum.test".into(),
                },
            )
            .await
            .unwrap();
    }

    async fn agent(&self, user: UserId, max_role: Role) -> Context {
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

    async fn create(&self, c: &Context, name: &str, settings: Value) -> Result<App> {
        self.s
            .apps
            .create(
                c,
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: self.folder,
                    name: name.into(),
                    settings: serde_json::from_value(settings).unwrap(),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .map(|w| w.value)
    }

    /// `createApp` with `reuse_retired_address` (card ADDR-1).
    async fn create_reusing(&self, c: &Context, name: &str) -> Result<(App, bool)> {
        self.s
            .apps
            .create_reporting(
                c,
                CreateApp {
                    reuse_retired_address: true,
                    parent_id: self.folder,
                    name: name.into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
                Some((self.s.audit.clone(), moved_entry("app.address_reused"))),
            )
            .await
            .map(|(w, reused)| (w.value, reused))
    }

    /// Deletes the app for good and runs the provider's `purged` delivery.
    async fn delete_for_good(&self, app: NodeId) {
        self.s.nodes.trash(&self.o(), app, None).await.unwrap();
        self.s.nodes.purge(&self.o(), app).await.unwrap();
        self.deliver().await;
    }

    async fn deliver(&self) {
        DeliveryWorker::new(
            self.s.typed_nodes.clone(),
            self.s.providers.clone(),
            Backoff::default(),
        )
        .run_once(100)
        .await
        .unwrap();
    }

    async fn deployment(
        &self,
        app: NodeId,
        env: Environment,
        state: DeploymentState,
    ) -> DeploymentRow {
        self.s
            .apps
            .store()
            .insert_deployment(
                &self.m(),
                NewDeployment {
                    image_digest: None,
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    environment: env,
                    state,
                    short_id: slugs::short_id(),
                    label: Some("plant list".into()),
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
                    manifest: Some(json!({ "runtime": "static" })),
                    stages: json!([{ "name": "check", "state": "failed",
                        "message": "console error: secret line", "error": {
                            "code": "validation_failed", "hint": "fix it",
                            "details": { "route": "/" } },
                        "started_at": null, "finished_at": null }]),
                    migrations: json!([{ "binding": "db", "database_id": NodeId::new(),
                        "name": "0001_init", "status": "applied",
                        "closed_to_public": ["table public.patients"] }]),
                    published_from: None,
                    new_chunks: Vec::new(),
                    expires_at: None,
                },
            )
            .await
            .unwrap()
    }
}

fn status_hint<T: std::fmt::Debug>(r: Result<T>) -> (u16, String) {
    match r {
        Ok(v) => panic!("expected a refusal, got {v:?}"),
        Err(e) => (e.http_status(), e.to_api().hint.unwrap_or_default()),
    }
}

#[tokio::test]
async fn create_and_get_an_app() {
    let w = world().await;
    let app = w
        .create(&w.m(), "Plant planner", json!(null))
        .await
        .unwrap();
    assert_eq!(app.node.kind, NodeKind::Typed);
    assert_eq!(app.node.node_type.as_deref(), Some(NODE_TYPE));
    assert_eq!(app.slug, "plant-planner");
    assert_eq!(app.url, "https://plant-planner.garden-club.ruumapps.net");
    assert_eq!(app.status.state, ProviderState::Provisioning);
    assert_eq!(app.status.reason.as_deref(), Some("no_deployment"));
    assert_eq!(app.settings, AppSettings::default());
    assert!(app.live_deployment.is_none() && app.previews.is_empty());
    let p = app.my_permissions.unwrap();
    assert!(p.use_app && p.deploy && p.publish && p.configure);
    let v = serde_json::to_value(&app).unwrap();
    assert_eq!(v["my_permissions"]["use"], true);
    // An agent never uses a live app in step 3 (a live host refuses agent tokens), so `use`
    // is false for it, also with manage; the rest follows its role (review W-1, 3).
    let agent = w.agent(w.member, Role::Manage).await;
    let seen = w.s.apps.get(&agent, app.node.id).await.unwrap();
    let p = seen.my_permissions.unwrap();
    assert!(!p.use_app && p.deploy && p.publish && p.configure);
    assert_eq!(
        serde_json::to_value(&seen).unwrap()["my_permissions"]["use"],
        false
    );
    for key in [
        "node",
        "settings",
        "url",
        "status",
        "live_deployment",
        "previews",
        "slug",
    ] {
        assert!(v.get(key).is_some(), "App needs {key}: {v}");
    }
    // The control plane reported the typed node ready, so the reconciler leaves it alone.
    let row =
        w.s.typed_nodes
            .get(w.team.id, app.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.state, ProviderState::Ready);
    assert!(!row.needs_reconcile());
    // getApp: the same app; a node that is not an app is 404.
    let got = w.s.apps.get(&w.m(), app.node.id).await.unwrap();
    assert_eq!(got.slug, "plant-planner");
    assert_eq!(status_hint(w.s.apps.get(&w.m(), w.folder).await).0, 404);
    // A second app of the same name (another folder name rule: on_conflict rename) gets the
    // next free slug.
    let second =
        w.s.apps
            .create(
                &w.m(),
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: w.folder,
                    name: "Plant planner".into(),
                    settings: None,
                    on_conflict: OnConflict::Rename,
                },
            )
            .await
            .unwrap()
            .value;
    assert_eq!(second.slug, "plant-planner-2");
    // A reserved name gives a slug from the name.
    let www = w.create(&w.m(), "www", json!(null)).await.unwrap();
    assert_eq!(www.slug, "www-2");
    let short = w.create(&w.m(), "id", json!(null)).await.unwrap();
    assert_eq!(short.slug, "id-2");
}

#[tokio::test]
async fn who_may_create() {
    let w = world().await;
    // The guest has edit on the folder but the policy guests_create_resources is false.
    assert_eq!(
        status_hint(
            w.create(&ctx(w.team.id, w.guest), "Guest app", json!(null))
                .await
        ),
        (403, "guests_create_resources".into())
    );
    // An agent with view cannot create; with edit it can.
    let viewer = w.agent(w.member, Role::View).await;
    assert_eq!(
        status_hint(w.create(&viewer, "Viewer app", json!(null)).await).0,
        403
    );
    let editor = w.agent(w.member, Role::Edit).await;
    let app = w.create(&editor, "Agent app", json!(null)).await.unwrap();
    assert_eq!(app.node.created_by.actor.kind, PrincipalKind::Agent);
    assert_eq!(app.node.created_by.on_behalf_of, Some(w.member));
}

#[tokio::test]
async fn public_needs_the_approval_and_an_owner_or_admin() {
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    let public = || SettingsInput {
        access: Some(settings::Access::Public),
        ..Default::default()
    };
    // Without the platform admin's approval: refused for the owner too.
    assert_eq!(
        status_hint(
            w.s.apps
                .update_settings(&w.o(), app.node.id, public(), None)
                .await
        ),
        (403, "public_apps_not_allowed".into())
    );
    assert_eq!(
        status_hint(
            w.create(&w.o(), "Public one", json!({ "access": "public" }))
                .await
        ),
        (403, "public_apps_not_allowed".into())
    );
    w.approve().await;
    // A member of the team (manage on the app) is not an owner or admin.
    assert_eq!(
        status_hint(
            w.s.apps
                .update_settings(&w.m(), app.node.id, public(), None)
                .await
        ),
        (403, "tenant_admin_required".into())
    );
    assert_eq!(
        status_hint(
            w.create(&w.m(), "Member public", json!({ "access": "public" }))
                .await
        ),
        (403, "tenant_admin_required".into())
    );
    // An agent of the owner never sets access.
    let agent = w.agent(w.owner, Role::Manage).await;
    assert_eq!(
        status_hint(
            w.s.apps
                .update_settings(&agent, app.node.id, public(), None)
                .await
        )
        .0,
        403
    );
    let e =
        w.s.apps
            .update_settings(&agent, app.node.id, public(), None)
            .await
            .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    // The owner with the approval.
    let done =
        w.s.apps
            .update_settings(&w.o(), app.node.id, public(), None)
            .await
            .unwrap();
    assert_eq!(done.value.settings.access, settings::Access::Public);
    assert!(done.change.seq.is_some());
    let made = w
        .create(&w.o(), "Public two", json!({ "access": "public" }))
        .await
        .unwrap();
    assert_eq!(made.settings.access, settings::Access::Public);
}

#[tokio::test]
async fn an_agent_cannot_raise_telemetry_but_may_lower_it() {
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    let id = app.node.id;
    let agent = w.agent(w.member, Role::Manage).await;
    let input = |v: Value| -> SettingsInput { serde_json::from_value(v).unwrap() };
    for v in [
        json!({ "telemetry_mode": "full" }),
        json!({ "raw_copy_days": 7 }),
    ] {
        let e =
            w.s.apps
                .update_settings(&agent, id, input(v.clone()), None)
                .await
                .unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::UserRequired, "{v}");
    }
    assert_eq!(
        w.s.apps.get(&w.m(), id).await.unwrap().settings,
        AppSettings::default()
    );
    // A person raises both; then the agent lowers them.
    let up =
        w.s.apps
            .update_settings(
                &w.m(),
                id,
                input(json!({ "telemetry_mode": "full", "raw_copy_days": 7 })),
                None,
            )
            .await
            .unwrap();
    assert_eq!(up.value.settings.raw_copy_days, 7);
    let down =
        w.s.apps
            .update_settings(
                &agent,
                id,
                input(json!({ "telemetry_mode": "privacy", "raw_copy_days": 1 })),
                None,
            )
            .await
            .unwrap();
    assert_eq!(
        down.value.settings.telemetry_mode,
        settings::TelemetryMode::Privacy
    );
    assert_eq!(down.value.settings.raw_copy_days, 1);
    // An agent with edit only (not manage) changes nothing.
    let editor = w.agent(w.member, Role::Edit).await;
    let e =
        w.s.apps
            .update_settings(
                &editor,
                id,
                input(json!({ "telemetry_mode": "privacy" })),
                None,
            )
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 403);
    // If-Match, an empty request.
    assert_eq!(
        status_hint(
            w.s.apps
                .update_settings(&w.m(), id, input(json!({ "raw_copy_days": 2 })), Some(-1))
                .await
        )
        .0,
        412
    );
    assert_eq!(
        status_hint(
            w.s.apps
                .update_settings(&w.m(), id, input(json!({})), None)
                .await
        )
        .0,
        422
    );
    // The journal has the entries of the person and the agent.
    let entries = w.s.journal.read(&w.m(), None, 1000).await.unwrap().items;
    let changed: Vec<_> = entries
        .iter()
        .filter(|e| e.event == crate::journal::EventType::AppSettingsChanged)
        .collect();
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[1].actor.actor.kind, PrincipalKind::Agent);
    assert_eq!(
        changed[1].data["changed"],
        json!(["telemetry_mode", "raw_copy_days"])
    );
}

#[tokio::test]
async fn retired_slugs_and_tenant_slugs_across_tenants() {
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    assert_eq!(app.slug, "planner");
    w.s.nodes.trash(&w.o(), app.node.id, None).await.unwrap();
    w.s.nodes.purge(&w.o(), app.node.id).await.unwrap();
    // Before the provider's `purged` delivery runs, the app row still holds the slug: the
    // slug is retired at once all the same (review W-2s, 1).
    assert_eq!(
        status_hint(w.create(&w.m(), "Planner", json!(null)).await),
        (409, "slug_retired".into())
    );
    w.deliver().await;
    assert!(
        w.s.apps
            .store()
            .get_app(w.team.id, app.node.id)
            .await
            .unwrap()
            .is_none()
    );
    // The name's own slug was used by another app of this tenant: never again.
    assert_eq!(
        status_hint(w.create(&w.m(), "Planner", json!(null)).await),
        (409, "slug_retired".into())
    );
    // Nothing was made by the refusal.
    assert_eq!(w.s.apps.store().count_apps(w.team.id).await.unwrap(), 0);
    // Another tenant has its own app slugs, but never this tenant's slug.
    let other = world_named("Garden Club").await;
    let theirs = other
        .create(&other.m(), "Planner", json!(null))
        .await
        .unwrap();
    assert_eq!(theirs.slug, "planner");
    let a =
        w.s.apps
            .store()
            .tenant_settings(w.team.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(a.slug, "garden-club");
    // The worlds have their own stores; in one store two tenants of the same name get two
    // slugs (the conformance suite checks the store; here the service picks the next one).
    let store = w.s.apps.store();
    let second_team =
        w.s.tenants
            .create_team(&Actor::user(w.owner), "Garden Club".into())
            .await
            .unwrap();
    let t2 = w.s.apps.ensure_tenant(second_team.id).await.unwrap();
    // A random suffix, not a counter that tells how many tenants took the name (0008-1).
    let tail = t2.slug.strip_prefix("garden-club-").unwrap();
    assert_eq!(tail.len(), 6, "{}", t2.slug);
    assert!(slugs::is_valid(&t2.slug, SlugKind::Tenant));
    assert_ne!(t2.slug, "garden-club-2");
    assert_eq!(
        store
            .tenant_settings(w.team.id)
            .await
            .unwrap()
            .unwrap()
            .slug,
        "garden-club"
    );
}

#[tokio::test]
async fn copy_makes_a_new_app_and_trash_suspends() {
    let w = world().await;
    w.approve().await;
    let app = w
        .create(
            &w.o(),
            "Planner",
            json!({ "access": "public", "raw_copy_days": 3 }),
        )
        .await
        .unwrap();
    let live = w
        .deployment(app.node.id, Environment::Live, DeploymentState::Live)
        .await;
    let copy =
        w.s.nodes
            .copy(
                &w.o(),
                app.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("Planner copy".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    w.deliver().await;
    let row =
        w.s.apps
            .store()
            .get_app(w.team.id, copy.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.slug, "planner-2");
    // The copy keeps the settings but is never public by itself, and has no deployment.
    assert_eq!(row.settings.access, settings::Access::Platform);
    assert_eq!(row.settings.raw_copy_days, 3);
    assert!(row.live_deployment_id.is_none());
    // The source became public at create, so its report widget is off (decision 0006-19).
    assert!(!app.settings.report_widget.enabled);
    // A copy made by an agent starts with the default telemetry and raw copy: those are a
    // person's choice (review W-1, 2).
    w.s.apps
        .update_settings(
            &w.o(),
            app.node.id,
            serde_json::from_value(json!({ "telemetry_mode": "full" })).unwrap(),
            None,
        )
        .await
        .unwrap();
    let agent = w.agent(w.owner, Role::Manage).await;
    let by_agent =
        w.s.nodes
            .copy(
                &agent,
                app.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("Planner agent copy".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    w.deliver().await;
    let agent_row =
        w.s.apps
            .store()
            .get_app(w.team.id, by_agent.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(agent_row.settings.access, settings::Access::Platform);
    assert_eq!(
        agent_row.settings.telemetry_mode,
        settings::TelemetryMode::Privacy
    );
    assert_eq!(agent_row.settings.raw_copy_days, 0);
    // The intent of a preview from the source's live archive is recorded (card W-2 makes it).
    let typed =
        w.s.typed_nodes
            .get(w.team.id, copy.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(typed.detail["copy_of"], json!(app.node.id));
    assert_eq!(typed.detail["preview_from"], json!(live.id));
    let got = w.s.apps.get(&w.o(), copy.id).await.unwrap();
    assert_eq!(got.status.state, ProviderState::Provisioning);
    assert!(
        w.s.apps
            .list_deployments(&w.o(), copy.id, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // The source is ready (it has a live deployment); trash suspends it.
    assert_eq!(
        w.s.apps
            .get(&w.o(), app.node.id)
            .await
            .unwrap()
            .status
            .state,
        ProviderState::Ready
    );
    w.s.nodes.trash(&w.o(), app.node.id, None).await.unwrap();
    w.deliver().await;
    let typed =
        w.s.typed_nodes
            .get(w.team.id, app.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(typed.state, ProviderState::Suspended);
    assert_eq!(typed.reason.as_deref(), Some("trashed"));
    w.s.nodes
        .restore(&w.o(), app.node.id, Default::default())
        .await
        .unwrap();
    w.deliver().await;
    let typed =
        w.s.typed_nodes
            .get(w.team.id, app.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(typed.state, ProviderState::Ready);
    let back = w.s.apps.get(&w.o(), app.node.id).await.unwrap();
    assert_eq!(back.status.state, ProviderState::Ready);
    assert_eq!(back.slug, "planner");
}

/// Card SEC-2 (Kimi review sec2k, finding 4): the `previews` of the `App` answer are the ready
/// previews, filtered in the query, so more than a page (100) of newer previews in other states
/// never pushes an older ready one out.
#[tokio::test]
async fn an_old_ready_preview_is_listed_behind_many_newer_ones() {
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    let id = app.node.id;
    let ready = w
        .deployment(id, Environment::Preview, DeploymentState::Ready)
        .await;
    let states = [
        DeploymentState::Pending,
        DeploymentState::Running,
        DeploymentState::Failed,
        DeploymentState::Superseded,
        DeploymentState::Expired,
    ];
    for i in 0..=100 {
        w.deployment(id, Environment::Preview, states[i % states.len()])
            .await;
    }
    let got = w.s.apps.get(&w.m(), id).await.unwrap();
    assert_eq!(
        got.previews.iter().map(|d| d.id).collect::<Vec<_>>(),
        [ready.id]
    );
}

/// Card SEC-2 (Kimi review sec2k, finding 4): `compareAppDeployment` names the nearest older
/// deployment of the same environment also when the deployment is behind more than the old
/// 1000-row page of newer ones.
#[tokio::test]
async fn the_comparison_finds_the_previous_deployment_behind_many_newer_ones() {
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    let id = app.node.id;
    let first = w
        .deployment(id, Environment::Preview, DeploymentState::Superseded)
        .await;
    let previous = w
        .deployment(id, Environment::Preview, DeploymentState::Superseded)
        .await;
    // Another environment between them is not the previous one.
    w.deployment(id, Environment::Live, DeploymentState::Live)
        .await;
    let target = w
        .deployment(id, Environment::Preview, DeploymentState::Ready)
        .await;
    for _ in 0..=crate::paging::MAX_PAGE_SIZE {
        w.deployment(id, Environment::Preview, DeploymentState::Failed)
            .await;
    }
    let compare = |dep: Uuid| {
        let w = &w;
        async move {
            w.s.telemetry
                .compare(&w.s, &w.m(), id, dep, None)
                .await
                .unwrap()
                .previous_deployment_id
        }
    };
    assert_eq!(compare(target.id).await, Some(previous.id));
    assert_eq!(compare(previous.id).await, Some(first.id));
    assert_eq!(compare(first.id).await, None);
}

#[tokio::test]
async fn deployments_are_read_with_view_and_details_with_edit() {
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    let id = app.node.id;
    let preview = w
        .deployment(id, Environment::Preview, DeploymentState::Ready)
        .await;
    let live = w
        .deployment(id, Environment::Live, DeploymentState::Live)
        .await;
    let got = w.s.apps.get(&w.m(), id).await.unwrap();
    assert_eq!(got.status.state, ProviderState::Ready);
    let l = got.live_deployment.unwrap();
    assert_eq!(l.id, live.id);
    assert!(l.version_id.is_some());
    assert_eq!(
        l.url.as_deref(),
        Some("https://planner.garden-club.ruumapps.net")
    );
    assert_eq!(got.previews.len(), 1);
    assert_eq!(
        got.previews[0].url,
        Some(format!(
            "https://{}--planner.garden-club.ruumapps.net",
            preview.short_id
        ))
    );
    let page =
        w.s.apps
            .list_deployments(&w.m(), id, None, PageRequest::default())
            .await
            .unwrap();
    assert_eq!(
        page.items.iter().map(|d| d.id).collect::<Vec<_>>(),
        [live.id, preview.id]
    );
    let only_live =
        w.s.apps
            .list_deployments(&w.m(), id, Some(Environment::Live), PageRequest::default())
            .await
            .unwrap();
    assert_eq!(only_live.items.len(), 1);
    // An agent with view reads the deployment without stage messages and details.
    let viewer = w.agent(w.member, Role::View).await;
    let d =
        w.s.apps
            .get_deployment(&viewer, id, preview.id, Duration::ZERO)
            .await
            .unwrap();
    assert_eq!(d.stages[0]["message"], Value::Null);
    assert!(d.stages[0]["error"].get("details").is_none());
    assert!(d.check.is_none());
    // Nor the names of tables and routines of a database that the viewer may have no role on.
    let v = w.s.apps.get(&viewer, id).await.unwrap();
    let page =
        w.s.apps
            .list_deployments(&viewer, id, None, PageRequest::default())
            .await
            .unwrap();
    for d in page.items.iter().chain([&d]).chain(&v.live_deployment) {
        assert_eq!(d.migrations[0]["name"], "0001_init");
        assert!(d.migrations[0].get("closed_to_public").is_none());
        // Without `edit`, only `source.kind` is returned (node_id and version_id are null, files is absent).
        assert_eq!(d.source.kind, "file");
        assert!(d.source.node_id.is_none());
        assert!(d.source.version_id.is_none());
        assert!(d.source.files.is_none());
        assert_eq!(
            serde_json::to_value(&d.source).unwrap(),
            json!({ "kind": "file", "node_id": null, "version_id": null })
        );
    }
    assert!(v.previews.is_empty(), "previews only for edit");
    let full =
        w.s.apps
            .get_deployment(&w.m(), id, preview.id, Duration::ZERO)
            .await
            .unwrap();
    assert_eq!(full.stages[0]["message"], "console error: secret line");
    assert_eq!(
        full.migrations[0]["closed_to_public"],
        json!(["table public.patients"])
    );
    assert!(full.source.node_id.is_some());
    assert!(full.source.version_id.is_some());
    // A folder deployment with packed files: `view` gets only its kind, `edit` gets
    // `node_id` and `files`.
    let folder_dep =
        w.s.apps
            .store()
            .insert_deployment(
                &w.m(),
                NewDeployment {
                    image_digest: None,
                    id: Uuid::now_v7(),
                    app_node_id: id,
                    environment: Environment::Preview,
                    state: DeploymentState::Ready,
                    short_id: slugs::short_id(),
                    label: Some("from folder".into()),
                    draft: None,
                    source: DeploymentSource {
                        kind: "folder".into(),
                        node_id: Some(NodeId::new()),
                        version_id: None,
                        files: Some(vec![store::SourceFile {
                            node_id: NodeId::new(),
                            version_id: VersionId::new(),
                            path: "docs/private-notes.md".into(),
                        }]),
                    },
                    archive: Archive {
                        content_hash: [2; 32],
                        size: 3,
                        chunks: vec![2],
                    },
                    manifest: Some(json!({ "runtime": "static" })),
                    stages: json!([]),
                    migrations: json!([]),
                    published_from: None,
                    new_chunks: Vec::new(),
                    expires_at: None,
                },
            )
            .await
            .unwrap();
    let v_folder =
        w.s.apps
            .get_deployment(&viewer, id, folder_dep.id, Duration::ZERO)
            .await
            .unwrap();
    assert_eq!(
        serde_json::to_value(&v_folder.source).unwrap(),
        json!({ "kind": "folder", "node_id": null, "version_id": null })
    );
    assert!(v_folder.source.node_id.is_none());
    assert!(v_folder.source.version_id.is_none());
    assert!(v_folder.source.files.is_none());
    let v_list =
        w.s.apps
            .list_deployments(&viewer, id, None, PageRequest::default())
            .await
            .unwrap();
    let listed_folder = v_list
        .items
        .iter()
        .find(|x| x.id == folder_dep.id)
        .expect("folder deployment listed");
    assert_eq!(
        serde_json::to_value(&listed_folder.source).unwrap(),
        json!({ "kind": "folder", "node_id": null, "version_id": null })
    );
    let e_folder =
        w.s.apps
            .get_deployment(&w.m(), id, folder_dep.id, Duration::ZERO)
            .await
            .unwrap();
    assert!(e_folder.source.node_id.is_some());
    assert_eq!(e_folder.source.files.as_ref().map(Vec::len), Some(1));
    // Another app's deployment is not found under this app.
    let other = w.create(&w.m(), "Other", json!(null)).await.unwrap();
    assert_eq!(
        status_hint(
            w.s.apps
                .get_deployment(&w.m(), other.node.id, preview.id, Duration::ZERO)
                .await
        )
        .0,
        404
    );
    // Share-link bearers call no app operation.
    let link = Context {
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
    assert_eq!(status_hint(w.s.apps.get(&link, id).await).0, 403);
}

/// The long poll answers at the state change, and holds at most the cap whatever `wait` says.
/// The cap is 30 s in the contract; this service has a short one, so the test stays fast.
#[tokio::test]
async fn the_long_poll_wakes_on_a_change_and_is_capped() {
    assert_eq!(AppConfig::default().max_wait, Duration::from_secs(30));
    assert_eq!(MAX_WAIT, Duration::from_secs(30));
    let w = world().await;
    let app = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    let id = app.node.id;
    let d = w
        .deployment(id, Environment::Preview, DeploymentState::Pending)
        .await;
    let mut deps = w.s.apps.deps().clone();
    deps.config.max_wait = Duration::from_millis(300);
    deps.config.poll_every = Duration::from_millis(50);
    let apps = Arc::new(AppService::new(deps));
    // No change: the answer comes at the cap, not after the 120 s asked for.
    let start = std::time::Instant::now();
    let got = apps
        .get_deployment(&w.m(), id, d.id, Duration::from_secs(120))
        .await
        .unwrap();
    let took = start.elapsed();
    assert_eq!(got.state, DeploymentState::Pending);
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(3),
        "{took:?}"
    );
    // A change of this process wakes the poll at once, long before the next look at the store.
    let mut deps = w.s.apps.deps().clone();
    deps.config.max_wait = Duration::from_secs(20);
    deps.config.poll_every = Duration::from_secs(20);
    let apps = Arc::new(AppService::new(deps));
    let (a2, tenant) = (apps.clone(), w.team.id);
    let changer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        a2.set_deployment_state(tenant, d.id, DeploymentState::Running)
            .await
            .unwrap();
    });
    let start = std::time::Instant::now();
    let got = apps
        .get_deployment(&w.m(), id, d.id, Duration::from_secs(30))
        .await
        .unwrap();
    let took = start.elapsed();
    changer.await.unwrap();
    assert_eq!(got.state, DeploymentState::Running);
    assert!(took < Duration::from_secs(5), "{took:?}");
    // A change by another server (straight in the store) is seen at the next look.
    let mut deps = w.s.apps.deps().clone();
    deps.config.poll_every = Duration::from_millis(50);
    let apps = Arc::new(AppService::new(deps));
    let (store, tenant) = (apps.store().clone(), w.team.id);
    let changer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        store
            .set_deployment_state(tenant, d.id, DeploymentState::Failed)
            .await
            .unwrap();
    });
    let start = std::time::Instant::now();
    w.s.apps
        .store()
        .set_deployment_state(w.team.id, d.id, DeploymentState::Pending)
        .await
        .unwrap();
    let got = apps
        .get_deployment(&w.m(), id, d.id, Duration::from_secs(30))
        .await
        .unwrap();
    changer.await.unwrap();
    assert_eq!(got.state, DeploymentState::Failed);
    assert!(start.elapsed() < Duration::from_secs(5));
    // A deployment that is not moving is answered at once.
    let live = w
        .deployment(id, Environment::Live, DeploymentState::Live)
        .await;
    let start = std::time::Instant::now();
    apps.get_deployment(&w.m(), id, live.id, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn the_provider_follows_the_contract() {
    let w = world().await;
    use crate::providers::Provider;
    let d = w.s.apps.deps().provider.descriptor();
    crate::providers::registry::check_descriptor(&d).unwrap();
    assert_eq!(d.id, PROVIDER_ID);
    assert_eq!(d.types[0].type_name, NODE_TYPE);
    assert_eq!(d.types[0].manifest_schema, manifest::SCHEMA_ID);
    // The first-party providers are in the registry the node store's hooks use (`ruum.issue`
    // since card X-1).
    let ids: Vec<String> = w.s.providers.provider_ids().collect();
    assert_eq!(ids, ["ruum.database", "ruum.issue", "ruum.webapp"]);
    assert!(
        w.s.providers
            .wants_hook(NODE_TYPE, crate::providers::HookKind::Trashed)
    );
    let r =
        w.s.apps
            .deps()
            .provider
            .validate_manifest(
                crate::providers::DeliveryId::new(),
                crate::providers::ValidateRequest {
                    tenant_id: w.team.id,
                    node_id: None,
                    type_name: NODE_TYPE.into(),
                    manifest: json!({ "runtime": "static", "env": { "A": "1" }, "secrets": ["A"] }),
                    current: None,
                    plan: Some("team".into()),
                    by: None,
                },
            )
            .await
            .unwrap();
    assert!(!r.valid);
    assert_eq!(r.problems[0].pointer, "/env/A");
}

/// The personal tenant of `user`.
async fn personal_of(w: &World, user: UserId) -> Tenant {
    w.s.tenants
        .list_for_user(user)
        .await
        .unwrap()
        .into_iter()
        .find(|(t, r)| t.kind == TenantKind::Personal && *r == MemberRole::Owner)
        .map(|(t, _)| t)
        .expect("a personal tenant")
}

/// `createApp` in the personal tenant `t` of `user`, at its root.
async fn create_personal(w: &World, t: &Tenant, user: UserId, name: &str) -> Result<App> {
    w.s.apps
        .create(
            &ctx(t.id, user),
            CreateApp {
                reuse_retired_address: false,
                parent_id: t.root_node_id,
                name: name.into(),
                settings: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .map(|w| w.value)
}

/// The tenant label of an app address (`https://<app>.<tenant>.<domain>`).
fn tenant_label(url: &str) -> String {
    let host = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    host.split('.').nth(1).unwrap_or_default().to_string()
}

fn is_neutral(slug: &str) -> bool {
    slug.len() == 9
        && slug.starts_with("ws-")
        && slug[3..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

#[tokio::test]
async fn personal_tenants_get_neutral_random_slugs() {
    let w = world().await;
    let mut seen = std::collections::HashSet::new();
    for user in [w.owner, w.member, w.guest] {
        let t = personal_of(&w, user).await;
        // Before the first app: nothing is stored, and the provisional slug is neutral too.
        assert!(
            w.s.apps
                .store()
                .tenant_settings(t.id)
                .await
                .unwrap()
                .is_none()
        );
        let app = create_personal(&w, &t, user, "Plant planner")
            .await
            .unwrap();
        let slug = tenant_label(&app.url);
        assert!(is_neutral(&slug), "{slug} ({})", t.name);
        // Nothing of the display name ("owner's space"): no word of the name is in the slug.
        let name = t.name.to_lowercase();
        for word in name.split(|c: char| !c.is_ascii_alphanumeric()) {
            if word.len() >= 3 {
                assert!(!slug.contains(word), "{slug} holds {word:?} of {name:?}");
            }
        }
        let stored =
            w.s.apps
                .store()
                .tenant_settings(t.id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.slug, slug);
        // The slug stays: a second app has the same tenant label.
        let again = create_personal(&w, &t, user, "Second").await.unwrap();
        assert_eq!(tenant_label(&again.url), slug);
        assert!(seen.insert(slug), "two personal tenants got one slug");
    }
    // Team tenants keep the slug of their name.
    let team = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    assert_eq!(tenant_label(&team.url), "garden-club");
}

#[tokio::test]
async fn a_personal_slug_skips_taken_candidates() {
    let w = world().await;
    let t = personal_of(&w, w.owner).await;
    // Every candidate but the last is taken by other tenants: the store takes the free one.
    let store = w.s.apps.store();
    let candidates = slugs::personal_candidates(5);
    for c in &candidates[..4] {
        let other =
            w.s.tenants
                .create_team(&Actor::user(w.owner), format!("other {c}"))
                .await
                .unwrap();
        store
            .ensure_tenant_settings(other.id, std::slice::from_ref(c))
            .await
            .unwrap();
    }
    let got = store
        .ensure_tenant_settings(t.id, &candidates)
        .await
        .unwrap();
    assert_eq!(got.slug, candidates[4]);
    // All taken: `409`, never a slug from the name.
    let me = personal_of(&w, w.member).await;
    let err = store
        .ensure_tenant_settings(me.id, &candidates)
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), 409);
}

#[tokio::test]
async fn a_person_chooses_the_slug_of_a_personal_tenant() {
    let w = world().await;
    let t = personal_of(&w, w.owner).await;
    let me = ctx(t.id, w.owner);
    let apps = &w.s.apps;
    // Rules of the slug: 422 with a pointer.
    let long = "a".repeat(41);
    for bad in [
        "ab",
        "admin",
        "a--b",
        "xn--abc",
        "-abc",
        "Abc",
        long.as_str(),
    ] {
        assert_eq!(
            status_hint(apps.choose_tenant_slug(&me, bad).await),
            (422, "/app_slug".into()),
            "{bad}"
        );
    }
    // People only, owners and admins only, personal tenants only.
    let agent = Context {
        tenant: t.id,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: Uuid::now_v7().into(),
            },
            on_behalf_of: Some(w.owner),
        },
        scope: None,
        idempotency_key: None,
    };
    assert_eq!(
        apps.choose_tenant_slug(&agent, "my-apps")
            .await
            .unwrap_err()
            .http_status(),
        403
    );
    assert_eq!(
        apps.choose_tenant_slug(&ctx(t.id, w.member), "my-apps")
            .await
            .unwrap_err()
            .http_status(),
        404
    );
    assert_eq!(
        status_hint(apps.choose_tenant_slug(&w.m(), "my-apps").await).0,
        403
    );
    assert_eq!(
        status_hint(apps.choose_tenant_slug(&w.o(), "my-apps").await),
        (422, "/app_slug".into())
    );
    assert!(apps.store().tenant_settings(t.id).await.unwrap().is_none());
    // The choice is fixed; the same slug again is fine, another one is not.
    let (chosen, new) = apps.choose_tenant_slug(&me, "owner-apps").await.unwrap();
    assert_eq!(chosen.slug, "owner-apps");
    assert!(new, "the first choice fixes the slug");
    let (again, new) = apps.choose_tenant_slug(&me, "owner-apps").await.unwrap();
    assert_eq!(again.slug, "owner-apps");
    assert!(!new, "the same slug again fixes nothing new");
    assert_eq!(
        status_hint(apps.choose_tenant_slug(&me, "other-apps").await),
        (409, "app_slug_fixed".into())
    );
    let app = create_personal(&w, &t, w.owner, "Planner").await.unwrap();
    assert_eq!(tenant_label(&app.url), "owner-apps");
    // Another person cannot take it, nor the team's slug.
    let theirs = personal_of(&w, w.member).await;
    let them = ctx(theirs.id, w.member);
    assert_eq!(
        status_hint(apps.choose_tenant_slug(&them, "owner-apps").await),
        (409, "app_slug_taken".into())
    );
    w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    assert_eq!(
        status_hint(apps.choose_tenant_slug(&them, "garden-club").await),
        (409, "app_slug_taken".into())
    );
    // Once the first app fixed a random slug, no choice is left.
    create_personal(&w, &theirs, w.member, "Mine")
        .await
        .unwrap();
    assert_eq!(
        status_hint(apps.choose_tenant_slug(&them, "member-apps").await),
        (409, "app_slug_fixed".into())
    );
}

/// Card I-6 (backlog G1A-4): the apps domain of a server comes from `RUUM_APPS_DOMAIN`, the
/// same value as the gateway's; empty or missing keeps `ruumapps.net`.
#[test]
fn the_apps_domain_follows_the_setting() {
    assert_eq!(
        AppConfig::with_apps_domain(Some(" Apps.Staging.RuumApps.net. ")).apps_domain,
        "apps.staging.ruumapps.net"
    );
    assert_eq!(
        AppConfig::with_apps_domain(Some("")).apps_domain,
        "ruumapps.net"
    );
    assert_eq!(
        AppConfig::with_apps_domain(None).apps_domain,
        "ruumapps.net"
    );
}

/// Card ADDR-1: a person of the tenant may give a former address to a new app of the same
/// tenant, explicitly; agents and guests may not; the refusal names the deleted app to members.
#[tokio::test]
async fn a_person_reuses_a_former_address_of_the_same_space() {
    let w = world().await;
    let old = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    assert_eq!(old.slug, "planner");
    // While the old app exists (also in the trash), the flag changes nothing: the next slug.
    w.s.nodes.trash(&w.o(), old.node.id, None).await.unwrap();
    let (next, reused) = w.create_reusing(&w.m(), "Planner").await.unwrap();
    assert!(!reused);
    assert_ne!(next.slug, "planner");
    w.s.nodes.purge(&w.o(), old.node.id).await.unwrap();
    w.deliver().await;
    // The folder keeps one node per name: that second app goes for good too.
    w.delete_for_good(next.node.id).await;
    // Without the flag: 409 slug_retired, with the slug and, for a member, the old name.
    let err = w
        .create(&w.m(), "Planner", json!(null))
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(err.hint.as_deref(), Some("slug_retired"));
    let details = err.details.as_deref().cloned().unwrap();
    assert_eq!(details["slug"], "planner");
    assert_eq!(details["used_by_name"], "Planner");
    // An agent of the member: the same refusal, without the name; with the flag, 403.
    let agent = w.agent(w.member, Role::Manage).await;
    let err = w
        .create(&agent, "Planner", json!(null))
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(err.hint.as_deref(), Some("slug_retired"));
    assert!(
        err.details
            .as_deref()
            .unwrap()
            .get("used_by_name")
            .is_none()
    );
    let err = w.create_reusing(&agent, "Planner").await.unwrap_err();
    assert_eq!(err.http_status(), 403);
    assert_eq!(err.to_api().code, ErrorCode::UserRequired);
    // A guest with edit on the folder: 403 for the reuse (before the guest policy).
    let guest = ctx(w.team.id, w.guest);
    let err = w.create_reusing(&guest, "Planner").await.unwrap_err();
    assert_eq!(err.http_status(), 403);
    assert_eq!(err.to_api().hint.as_deref(), Some("reuse_retired_address"));
    // The member asks explicitly: the new app has the old address.
    let before = w.s.apps.store().count_apps(w.team.id).await.unwrap();
    let (new, reused) = w.create_reusing(&w.m(), "Planner").await.unwrap();
    assert!(reused);
    assert_eq!(new.slug, "planner");
    assert_eq!(new.url, old.url);
    assert_eq!(
        w.s.apps.store().count_apps(w.team.id).await.unwrap(),
        before + 1
    );
    // The reuse is in the audit log, with the new app as its target.
    let log =
        w.s.audit
            .list(&w.o(), crate::audit::AuditQuery::default())
            .await
            .unwrap();
    assert!(
        log.items.iter().any(|e| e.action == "app.address_reused"
            && e.data["slug"] == "planner"
            && e.target_id.as_deref() == Some(new.node.id.to_string().as_str())),
        "{:?}",
        log.items
    );
    // The address is held again: a third app gets the next slug.
    // ("Planner!" has the same own slug; the folder already has a node named "Planner".)
    let third = w.create(&w.m(), "Planner!", json!(null)).await.unwrap();
    assert_ne!(third.slug, "planner");
}

/// Card ADDR-1: another tenant's former address is never a reason to refuse and never visible.
#[tokio::test]
async fn a_former_address_of_another_space_changes_nothing() {
    let a = world().await;
    let old = a.create(&a.m(), "Orchard", json!(null)).await.unwrap();
    a.delete_for_good(old.node.id).await;
    let b = world_named("Garden Club").await;
    // B's own app named Orchard gets the slug orchard: hosts carry the tenant slug.
    let theirs = b.create(&b.m(), "Orchard", json!(null)).await.unwrap();
    assert_eq!(theirs.slug, "orchard");
    // B lists no former address of A.
    let page =
        b.s.apps
            .list_retired_addresses(&b.m(), PageRequest::default())
            .await
            .unwrap();
    assert!(page.items.is_empty(), "{:?}", page.items);
    // A still refuses without the flag.
    assert_eq!(
        status_hint(a.create(&a.m(), "Orchard", json!(null)).await),
        (409, "slug_retired".into())
    );
}

/// Card ADDR-1: the "moved" page of a former address, chosen by a person with `manage` on the
/// target app; it ends on reuse.
#[tokio::test]
async fn a_moved_page_points_a_former_address_to_another_app() {
    let w = world().await;
    let old = w.create(&w.m(), "Orchard", json!(null)).await.unwrap();
    let grove = w.create(&w.m(), "Grove", json!(null)).await.unwrap();
    w.delete_for_good(old.node.id).await;
    let page =
        w.s.apps
            .list_retired_addresses(&w.m(), PageRequest::default())
            .await
            .unwrap();
    assert_eq!(page.items.len(), 1);
    let r = &page.items[0];
    assert_eq!(r.slug, "orchard");
    assert_eq!(r.url, old.url);
    assert_eq!(r.used_by_name.as_deref(), Some("Orchard"));
    assert_eq!(r.moved_to, None);
    // Agents and guests: not theirs to see or change.
    let agent = w.agent(w.member, Role::Manage).await;
    for c in [&agent, &ctx(w.team.id, w.guest)] {
        let e =
            w.s.apps
                .list_retired_addresses(c, PageRequest::default())
                .await
                .unwrap_err();
        assert_eq!(e.http_status(), 403);
    }
    assert_eq!(
        w.s.apps
            .set_moved_from(
                &agent,
                grove.node.id,
                MovedChange {
                    add: vec!["orchard".into()],
                    remove: vec![]
                },
                (&*w.s.audit, moved_entry("app.address_moved"))
            )
            .await
            .unwrap_err()
            .to_api()
            .code,
        ErrorCode::UserRequired
    );
    // Not a former address: 422 with the index.
    assert_eq!(
        status_hint(
            w.s.apps
                .set_moved_from(
                    &w.m(),
                    grove.node.id,
                    MovedChange {
                        add: vec!["orchard".into(), "grove".into()],
                        remove: vec![]
                    },
                    (&*w.s.audit, moved_entry("app.address_moved"))
                )
                .await
        ),
        (422, "/add/1".into())
    );
    let set =
        w.s.apps
            .set_moved_from(
                &w.m(),
                grove.node.id,
                MovedChange {
                    add: vec!["orchard".into()],
                    remove: vec![],
                },
                (&*w.s.audit, moved_entry("app.address_moved")),
            )
            .await
            .unwrap();
    assert_eq!(set.moved_from.len(), 1);
    assert_eq!(set.moved_from[0].url, old.url);
    let page =
        w.s.apps
            .list_retired_addresses(&w.m(), PageRequest::default())
            .await
            .unwrap();
    let moved = page.items[0].moved_to.clone().unwrap();
    assert_eq!(moved.app_id, Some(grove.node.id));
    assert_eq!(moved.url, grove.url);
    // The tls-ask check knows the former address now (it serves the page).
    let t =
        w.s.apps
            .store()
            .tenant_settings(w.team.id)
            .await
            .unwrap()
            .unwrap();
    assert!(
        w.s.apps
            .store()
            .app_host_known(&t.slug, "orchard", None)
            .await
            .unwrap()
    );
    // Another app cannot take the page while it links to Grove.
    let meadow = w.create(&w.m(), "Meadow", json!(null)).await.unwrap();
    assert_eq!(
        status_hint(
            w.s.apps
                .set_moved_from(
                    &w.m(),
                    meadow.node.id,
                    MovedChange {
                        add: vec!["orchard".into()],
                        remove: vec![]
                    },
                    (&*w.s.audit, moved_entry("app.address_moved"))
                )
                .await
        ),
        (409, "moved_elsewhere".into())
    );
    // A reuse ends the page.
    let (again, reused) = w.create_reusing(&w.m(), "Orchard").await.unwrap();
    assert!(reused);
    assert_eq!(again.slug, "orchard");
    assert!(
        w.s.apps
            .list_retired_addresses(&w.m(), PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        w.s.apps
            .set_moved_from(
                &w.m(),
                grove.node.id,
                MovedChange {
                    add: vec![],
                    remove: vec!["orchard".into()]
                },
                (&*w.s.audit, moved_entry("app.address_moved"))
            )
            .await
            .unwrap()
            .moved_from
            .is_empty()
    );
}

/// An audit entry of ADDR-1 with only its action (the service adds the target and data).
fn moved_entry(action: &str) -> crate::audit::NewAuditEntry {
    crate::audit::NewAuditEntry::new(action)
}

/// An audit log that is down.
struct DownAudit;

#[async_trait::async_trait]
impl crate::audit::AuditLog for DownAudit {
    async fn record(&self, _: &Context, _: crate::audit::NewAuditEntry) -> Result<()> {
        Err(Error::Internal("the audit store is down".into()))
    }
    async fn record_first_use(
        &self,
        _: &Context,
        _: Uuid,
        _: crate::audit::NewAuditEntry,
    ) -> Result<bool> {
        Err(Error::Internal("the audit store is down".into()))
    }
    async fn list(
        &self,
        _: &Context,
        _: crate::audit::AuditQuery,
    ) -> Result<Page<crate::audit::AuditEntry>> {
        Ok(Page::empty())
    }
}

/// Kimi re-check 5 of ADDR-1: a reuse that fails after the node was made leaves no node behind,
/// and the same request works again.
#[tokio::test]
async fn a_failed_reuse_leaves_no_node_and_can_be_sent_again() {
    let w = world().await;
    let old = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    w.delete_for_good(old.node.id).await;
    let req = || CreateApp {
        reuse_retired_address: true,
        parent_id: w.folder,
        name: "Planner".into(),
        settings: None,
        on_conflict: OnConflict::Fail,
    };
    let err =
        w.s.apps
            .create_reporting(
                &w.m(),
                req(),
                Some((Arc::new(DownAudit), moved_entry("app.address_reused"))),
            )
            .await
            .unwrap_err();
    assert_eq!(err.http_status(), 500);
    let live =
        w.s.nodes
            .list_children(&w.m(), w.folder, Default::default(), PageRequest::default())
            .await
            .unwrap();
    assert!(
        live.items.iter().all(|n| n.name != "Planner"),
        "a node of the failed reuse stays: {:?}",
        live.items.iter().map(|n| &n.name).collect::<Vec<_>>()
    );
    let (again, reused) = w.create_reusing(&w.m(), "Planner").await.unwrap();
    assert!(reused);
    assert_eq!(again.slug, "planner");
}

/// Kimi finding 13 of ADDR-1: a node creation that fails after its commit (the row read) leaves
/// no live node behind, with `fail` and with `rename`, and the same request works again.
#[tokio::test]
async fn a_reuse_whose_node_creation_fails_after_the_commit_leaves_no_node() {
    let w = world().await;
    let old = w.create(&w.m(), "Planner", json!(null)).await.unwrap();
    w.delete_for_good(old.node.id).await;
    for on_conflict in [OnConflict::Fail, OnConflict::Rename] {
        w.mem_nodes.fail_next_create_after_commit();
        let err =
            w.s.apps
                .create_reporting(
                    &w.m(),
                    CreateApp {
                        reuse_retired_address: true,
                        parent_id: w.folder,
                        name: "Planner".into(),
                        settings: None,
                        on_conflict,
                    },
                    Some((w.s.audit.clone(), moved_entry("app.address_reused"))),
                )
                .await
                .unwrap_err();
        assert_eq!(err.http_status(), 500, "{on_conflict:?}");
        let live =
            w.s.nodes
                .list_children(&w.m(), w.folder, Default::default(), PageRequest::default())
                .await
                .unwrap();
        assert!(
            live.items.iter().all(|n| !n.name.starts_with("Planner")),
            "a node of the failed reuse stays ({on_conflict:?}): {:?}",
            live.items.iter().map(|n| &n.name).collect::<Vec<_>>()
        );
    }
    let (again, reused) = w.create_reusing(&w.m(), "Planner").await.unwrap();
    assert!(reused);
    assert_eq!(again.slug, "planner");
    assert_eq!(again.node.name, "Planner");
}

/// Card PLAN-2, T-314: a new app waits while the limit lock of its space is held (by a plan
/// change or another counted write), so its count and its row never interleave with them.
#[tokio::test]
async fn a_new_app_waits_for_the_limit_lock() {
    use std::time::Duration;
    let w = world().await;
    let hold = w.s.tenants.hold_limits(w.team.id).await.unwrap();
    let (apps, c, folder) = (w.s.apps.clone(), w.o(), w.folder);
    let made = tokio::spawn(async move {
        apps.create(
            &c,
            CreateApp {
                reuse_retired_address: false,
                parent_id: folder,
                name: "Waiting app".into(),
                settings: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!made.is_finished(), "a new app waits for the lock");
    assert_eq!(w.s.apps.store().count_apps(w.team.id).await.unwrap(), 0);
    drop(hold);
    tokio::time::timeout(Duration::from_secs(10), made)
        .await
        .expect("the create goes on")
        .unwrap()
        .unwrap();
    assert_eq!(w.s.apps.store().count_apps(w.team.id).await.unwrap(), 1);
}
