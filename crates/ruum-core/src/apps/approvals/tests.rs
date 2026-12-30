//! The approvals of agents' publishes (card W-3b) on the in-memory services: the request and
//! its repeat, the decision and its rights, the use once within 15 minutes by the agent that
//! asked, every stale case, the list and the long poll, and the hand-over to card W-3a-m.

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::CreateApp;
use crate::apps::deployments::{
    CreateDeployment, LiveReleaseHook, PublishDeployment, Published, SourceRequest,
};
use crate::apps::store::NewApproval;
use crate::databases::CreateDatabase;
use crate::identity::VerifiedLogin;
use crate::ids::TenantId;
use crate::journal::EventType;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::providers::ProviderState;
use crate::tenants::{MemberRole, Tenant};
use crate::{Services, UserId};
use async_trait::async_trait;
use std::sync::Arc;

const MANIFEST: &[u8] = b"runtime: static\n";
const INDEX: &[u8] = b"<!doctype html><h1>Plants</h1>\n";
const URL: &str = "https://ruum.test";

struct World {
    s: Services,
    team: Tenant,
    /// The team's owner: `manage` on everything of the team.
    owner: UserId,
    /// A member with the content role `edit`: `edit` on the owner's nodes, `manage` on its own.
    editor: UserId,
    /// `Projects` in the team root, made by the owner.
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
    let editor = s
        .identity
        .upsert_from_login(&login("editor"))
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
        .invite_as(
            &o,
            editor.email.clone(),
            MemberRole::Member,
            Some(Role::Edit),
            None,
        )
        .await
        .unwrap();
    s.tenants
        .accept_invitation(&Actor::user(editor.id), &token)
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
        editor: editor.id,
        folder,
    }
}

impl World {
    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    fn e(&self) -> Context {
        ctx(self.team.id, self.editor)
    }

    /// An agent of `user` with the scope `edit` on the whole tenant.
    async fn agent(&self, user: UserId) -> Context {
        self.agent_with(user, Role::Edit).await
    }

    /// An agent of `user` with the scope `max_role` on the whole tenant.
    async fn agent_with(&self, user: UserId, max_role: Role) -> Context {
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

    /// A web app made by the owner (the editor has `edit` on it, not `manage`).
    async fn app(&self, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.o(),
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

    async fn node(&self, parent: NodeId, name: &str, kind: NodeKind) -> NodeId {
        self.s
            .nodes
            .create(
                &self.o(),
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

    /// A folder of `files` in `Projects`.
    async fn site(&self, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let folder = self.node(self.folder, name, NodeKind::Folder).await;
        for (path, data) in files {
            let f = self.node(folder, path, NodeKind::File).await;
            self.s
                .transfers
                .put_content(
                    &self.o(),
                    f,
                    bytes::Bytes::copy_from_slice(data),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        folder
    }

    /// A ready preview of `site`, deployed by `c`.
    async fn preview(&self, c: &Context, app: NodeId, site: NodeId) -> Uuid {
        let d = self
            .s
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
                    draft: None,
                },
            )
            .await
            .unwrap();
        for _ in 0..200 {
            let now = self
                .s
                .apps
                .get_deployment(&self.o(), app, d.id, Duration::from_millis(200))
                .await
                .unwrap();
            if !now.state.is_moving() {
                assert_eq!(now.state, DeploymentState::Ready, "{:?}", now.stages);
                return d.id;
            }
        }
        panic!("deployment {} did not settle", d.id);
    }

    async fn publish(
        &self,
        c: &Context,
        app: NodeId,
        dep: Uuid,
        approval: Option<Uuid>,
    ) -> Result<Published> {
        self.s
            .apps
            .publish_deployment(
                c,
                app,
                dep,
                PublishDeployment {
                    approval_id: approval,
                    ..Default::default()
                },
                URL,
            )
            .await
    }

    /// The agent's publish request of `dep`: its ID.
    async fn ask(&self, agent: &Context, app: NodeId, dep: Uuid) -> Uuid {
        match self.publish(agent, app, dep, None).await.unwrap() {
            Published::ApprovalRequired(v) => {
                assert_eq!(v["approval"]["status"], "pending");
                v["approval"]["id"].as_str().unwrap().parse().unwrap()
            }
            Published::Live(_) => panic!("an agent's publish waits for a person"),
        }
    }

    /// A decision on the current page: it names the review rules that it knows.
    async fn decide(&self, c: &Context, app: NodeId, id: Uuid, mut body: Value) -> Result<Value> {
        body["review_rules"] = json!(REVIEW_RULES);
        self.decide_from_page(c, app, id, body).await
    }

    /// A decision with exactly this body.
    async fn decide_from_page(
        &self,
        c: &Context,
        app: NodeId,
        id: Uuid,
        body: Value,
    ) -> Result<Value> {
        let req: DecideAppApproval = serde_json::from_value(body).unwrap();
        self.s
            .apps
            .decide_approval(&self.s, c, app, id, req, URL)
            .await
            .map(|w| w.value)
    }

    async fn row(&self, app: NodeId, id: Uuid) -> ApprovalRow {
        self.s
            .apps
            .store()
            .get_approval(self.team.id, app, id)
            .await
            .unwrap()
            .unwrap()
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

    /// A ready SQLite database in `Projects`, made by `c`.
    async fn database(&self, c: &Context, name: &str) -> NodeId {
        let id = self
            .s
            .databases
            .create(
                c,
                CreateDatabase {
                    parent_id: self.folder,
                    name: format!("{name} {}", Uuid::now_v7().simple()),
                    manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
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
            match self
                .s
                .databases
                .get(&self.o(), id)
                .await
                .unwrap()
                .status
                .state
            {
                ProviderState::Ready => return id,
                ProviderState::Provisioning => tokio::time::sleep(Duration::from_millis(50)).await,
                other => panic!("database {id}: {other:?}"),
            }
        }
        panic!("database {id} is still provisioning");
    }
}

fn hint(e: &Error) -> Option<String> {
    e.to_api().hint
}

/// A row as the store keeps it (for the pure checks).
fn row(actor: Actor, dep: Uuid, status: &str, decided: Option<OffsetDateTime>) -> ApprovalRow {
    let now = crate::now();
    ApprovalRow {
        tenant_id: TenantId::new(),
        id: Uuid::now_v7(),
        app_node_id: NodeId::new(),
        deployment_id: dep,
        status: status.into(),
        changes: json!({ "roles_added": ["member"], "unconfirmed_telemetry_fields": 0 }),
        bound_archive_hash: [1; 32],
        bound_manifest_hash: if status == "approved" {
            decided_hash(&[2; 32])
        } else {
            [2; 32]
        },
        bound_bindings: json!([]),
        requested_by: actor,
        decided_by: decided.map(|_| Uuid::now_v7()),
        decided_at: decided,
        comment: None,
        expires_at: now + time::Duration::hours(1),
        used_at: None,
        telemetry_fields: json!([]),
        classes: json!([]),
        trash_seq: 0,
        created_at: now,
    }
}

fn agent_actor(user: UserId) -> Actor {
    Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: Uuid::now_v7().into(),
        },
        on_behalf_of: Some(user),
    }
}

// ---------------------------------------------------------------------------- the pure checks

#[test]
fn only_the_agent_that_asked_uses_an_approval_for_its_deployment() {
    let (user, dep, now) = (UserId::new(), Uuid::now_v7(), crate::now());
    let me = agent_actor(user);
    let a = row(me, dep, "approved", Some(now));
    assert!(check_use(&a, &me, dep, now).is_ok());
    // Another agent of the same user.
    let other = agent_actor(user);
    assert_eq!(
        hint(&check_use(&a, &other, dep, now).unwrap_err()).as_deref(),
        Some("approval_stale")
    );
    // The same agent acting for another user (provisional W3B-D2).
    let elsewhere = Actor {
        on_behalf_of: Some(UserId::new()),
        ..me
    };
    assert!(check_use(&a, &elsewhere, dep, now).is_err());
    // The user itself.
    assert!(check_use(&a, &Actor::user(user), dep, now).is_err());
    // Another deployment.
    assert!(check_use(&a, &me, Uuid::now_v7(), now).is_err());
}

#[test]
fn only_an_approved_unused_approval_within_15_minutes_is_used() {
    let (dep, now) = (Uuid::now_v7(), crate::now());
    let me = agent_actor(UserId::new());
    for status in ["pending", "denied", "used", "expired"] {
        let a = row(me, dep, status, Some(now));
        let e = check_use(&a, &me, dep, now).unwrap_err();
        assert_eq!(e.http_status(), 409, "{status}");
        assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{status}");
    }
    // Decided 16 minutes ago, also when its `expires_at` was not moved (the window of the
    // decision itself counts).
    let old = row(me, dep, "approved", Some(now - time::Duration::minutes(16)));
    assert!(old.expires_at > now);
    assert!(check_use(&old, &me, dep, now).is_err());
    let fresh = row(me, dep, "approved", Some(now - time::Duration::minutes(14)));
    assert!(check_use(&fresh, &me, dep, now).is_ok());
    // An approved row past `expires_at` reads as expired.
    let mut gone = row(me, dep, "approved", Some(now));
    gone.expires_at = now - time::Duration::seconds(1);
    assert_eq!(status_at(&gone, now), "expired");
    assert!(check_use(&gone, &me, dep, now).is_err());
}

#[test]
fn an_approval_is_bound_to_its_archive_manifest_bindings_and_changes() {
    let me = agent_actor(UserId::new());
    let a = row(me, Uuid::now_v7(), "approved", Some(crate::now()));
    let same = Requested {
        changes: json!({ "roles_added": ["member"], "unconfirmed_telemetry_fields": 7 }),
        bound_bindings: json!([]),
        manifest_hash: [2; 32],
    };
    // The counts of unconfirmed fields change with telemetry, not with the publish.
    assert!(check_bound(&a, &[1; 32], &same).is_ok());
    let stale = |r: Result<()>| hint(&r.unwrap_err()) == Some("approval_stale".into());
    assert!(stale(check_bound(&a, &[9; 32], &same)));
    assert!(stale(check_bound(
        &a,
        &[1; 32],
        &Requested {
            manifest_hash: [3; 32],
            ..same.clone()
        }
    )));
    assert!(stale(check_bound(
        &a,
        &[1; 32],
        &Requested {
            bound_bindings: json!([{ "name": "docs", "target_node_id": Uuid::now_v7() }]),
            ..same.clone()
        }
    )));
    assert!(stale(check_bound(
        &a,
        &[1; 32],
        &Requested {
            changes: json!({ "roles_added": ["member", "admin"] }),
            ..same.clone()
        }
    )));
}

// ---------------------------------------------------------------------------- the request

#[tokio::test]
async fn a_repeated_request_returns_the_pending_one_and_an_app_holds_at_most_50() {
    let w = world().await;
    let app = w.app("Asked twice").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let first = w.ask(&agent, app, dep).await;
    assert_eq!(w.ask(&agent, app, dep).await, first);
    // Another agent of the same user asks on its own.
    let other = w.agent(w.editor).await;
    let second = w.ask(&other, app, dep).await;
    assert_ne!(second, first);
    // Fill the app up to 50 pending requests through the store, then the 51st is refused.
    let store = w.s.apps.store();
    for _ in 0..48 {
        store
            .insert_approval(
                &agent,
                NewApproval {
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    deployment_id: dep,
                    changes: json!({}),
                    bound_archive_hash: [0; 32],
                    bound_manifest_hash: [0; 32],
                    bound_bindings: json!([]),
                    expires_at: crate::now() + time::Duration::hours(1),
                },
            )
            .await
            .unwrap();
    }
    // The agent's own pending request still matches and comes back.
    assert_eq!(w.ask(&agent, app, dep).await, first);
    let third = w.agent(w.editor).await;
    let e = w.publish(&third, app, dep, None).await.unwrap_err();
    assert_eq!(e.http_status(), 409);
    // A decided request frees a place.
    w.decide(&w.o(), app, second, json!({ "decision": "deny" }))
        .await
        .unwrap();
    w.ask(&third, app, dep).await;
}

// ---------------------------------------------------------------------------- the use

#[tokio::test]
async fn an_approved_publish_goes_live_once_as_the_agent() {
    let w = world().await;
    let app = w.app("Approved").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    // Pending: stale, nothing goes live.
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    assert_eq!(w.live(app).await, None);
    // The agent's user decides (edit on the app, not manage).
    let v = w
        .decide(
            &w.e(),
            app,
            id,
            json!({ "decision": "approve", "comment": "looks right" }),
        )
        .await
        .unwrap();
    assert_eq!(v["status"], "approved");
    assert_eq!(v["decided_by"], json!(w.editor));
    assert_eq!(v["comment"], "looks right");
    let entries =
        w.s.journal
            .node_entries(&w.o(), app, i64::MAX, &[EventType::AppApprovalDecided], 10)
            .await
            .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].data,
        json!({
            "approval_id": id,
            "deployment_id": dep,
            "agent_id": agent.actor.actor.id,
            "decision": "approve",
            "telemetry_fields_confirmed": 0,
        })
    );
    assert_eq!(entries[0].actor, Actor::user(w.editor));
    // The agent publishes with the approval.
    let Published::Live(live) = w.publish(&agent, app, dep, Some(id)).await.unwrap() else {
        panic!("the approved publish goes live");
    };
    assert_eq!(w.live(app).await, Some(live.id));
    let r = w.row(app, id).await;
    assert_eq!(r.status, "used");
    assert!(r.used_at.is_some());
    let release =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, live.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(release.approval_id, Some(id));
    assert_eq!(release.created_by, agent.actor);
    assert_eq!(release.published_from, Some(dep));
    // Once only.
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(e.http_status(), 409);
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    assert_eq!(w.live(app).await, Some(live.id));
}

/// Card PUBLISH-2 (Kimi r12, 2): a restore gives no access back, so a decision from before the trash
/// does not count after it.
#[tokio::test]
async fn an_approval_from_before_a_trash_is_not_used_after_the_restore() {
    let w = world().await;
    let app = w.app("Back again").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let yes = json!({ "decision": "approve" });
    let before = w.ask(&agent, app, dep).await;
    w.decide(&w.e(), app, before, yes.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    w.s.nodes.trash(&w.o(), app, None).await.unwrap();
    w.s.nodes
        .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let e = w.publish(&agent, app, dep, Some(before)).await.unwrap_err();
    assert_eq!(e.http_status(), 409, "{e:?}");
    assert!(e.to_string().contains("in the trash"), "{e:?}");
    assert_eq!(w.live(app).await, None);
    assert_eq!(w.row(app, before).await.status, "approved", "not spent");
    // A person decides again after the restore.
    let after = w.ask(&agent, app, dep).await;
    w.decide(&w.e(), app, after, yes).await.unwrap();
    let done = w.publish(&agent, app, dep, Some(after)).await.unwrap();
    assert!(matches!(done, Published::Live(_)));
}

/// Card PUBLISH-2 (Kimi, third review, 2): the order in the journal decides, not the clocks. A server
/// whose clock is ahead wrote the decision, or the whole trash passed while the person decided.
#[tokio::test]
async fn a_trash_ends_a_decision_whatever_its_time_says() {
    for clock_ahead in [true, false] {
        let w = world().await;
        let app = w.app("Skewed").await;
        let site = w
            .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
            .await;
        let agent = w.agent(w.editor).await;
        let dep = w.preview(&agent, app, site).await;
        let id = w.ask(&agent, app, dep).await;
        let yes = json!({ "decision": "approve" });
        let trash_and_restore = async || {
            w.s.nodes.trash(&w.o(), app, None).await.unwrap();
            w.s.nodes
                .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
                .await
                .unwrap();
        };
        if clock_ahead {
            let yes = ApprovalDecision {
                approve: true,
                comment: None,
                telemetry_fields: json!([]),
                classes: json!([]),
                trash_seq: 0,
                event: json!({}),
            };
            let ahead = crate::now() + time::Duration::minutes(5);
            w.s.apps
                .store()
                .decide_approval(&w.e(), app, id, yes, ahead)
                .await
                .unwrap();
            trash_and_restore().await;
        } else {
            let pause = crate::apps::bindings::database::Pause::arm(&w.s.apps.pause_after_entry);
            let e = w.e();
            let (decided, ()) = tokio::join!(w.decide(&e, app, id, yes), async {
                pause.reached.notified().await;
                trash_and_restore().await;
                pause.go.notify_one();
            });
            decided.unwrap();
        }
        let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
        assert_eq!(e.http_status(), 409, "{e:?}");
        assert!(e.to_string().contains("in the trash"), "{e:?}");
        assert_eq!(w.live(app).await, None, "clock ahead: {clock_ahead}");
        assert_eq!(w.row(app, id).await.status, "approved", "not spent");
    }
}

/// Two publishes at the same time with one approval.
#[tokio::test]
async fn two_publishes_with_one_approval_make_one_release() {
    let w = Arc::new(world().await);
    let app = w.app("Racing").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let run = |w: Arc<World>, agent: Context| {
        tokio::spawn(async move { w.publish(&agent, app, dep, Some(id)).await })
    };
    let (a, b) = (run(w.clone(), agent.clone()), run(w.clone(), agent.clone()));
    let results = [a.await.unwrap(), b.await.unwrap()];
    let live: Vec<_> = results
        .iter()
        .filter_map(|r| match r {
            Ok(Published::Live(d)) => Some(d.id),
            _ => None,
        })
        .collect();
    assert_eq!(live.len(), 1, "{results:?}");
    assert!(results.iter().any(|r| r.is_err()));
    assert_eq!(w.live(app).await, Some(live[0]));
    let releases =
        w.s.apps
            .store()
            .list_deployments(
                w.team.id,
                app,
                Some(Environment::Live),
                PageRequest::default(),
            )
            .await
            .unwrap();
    assert_eq!(releases.items.len(), 1);
}

/// Fails every live change (a release that fails after the approval was taken).
struct Refuse;

#[async_trait]
impl LiveReleaseHook for Refuse {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        Err(Error::Internal("the hook refuses".into()))
    }
}

/// Provisional W3B-D3: the approval is taken before the release; a release that then fails
/// leaves it used, and the agent asks again.
#[tokio::test]
async fn a_failed_release_leaves_the_approval_used() {
    let w = world().await;
    let app = w.app("Failing").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    w.s.apps.add_live_hook(Arc::new(Refuse));
    assert!(w.publish(&agent, app, dep, Some(id)).await.is_err());
    assert_eq!(w.live(app).await, None);
    assert_eq!(w.row(app, id).await.status, "used");
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    // A new request is a new row.
    assert_ne!(w.ask(&agent, app, dep).await, id);
}

#[tokio::test]
async fn every_stale_approval_is_refused_and_nothing_goes_live() {
    let w = world().await;
    let app = w.app("Stale").await;
    let other_app = w.app("Other").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let roles = w
        .site(
            "roles",
            &[
                (
                    "app.yaml",
                    b"runtime: static\nroles:\n  member:\n    description: Can use it\n    default: true\n",
                ),
                ("index.html", INDEX),
            ],
        )
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let refused = |r: Result<Published>| {
        let e = r.expect_err("refused");
        assert_eq!(e.http_status(), 409, "{e:?}");
        assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    };
    // Denied.
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "deny" }))
        .await
        .unwrap();
    refused(w.publish(&agent, app, dep, Some(id)).await);
    // Approved, but used by another agent, by the same agent for another user, for another
    // deployment of the app, or under another app.
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let other = w.agent(w.editor).await;
    refused(w.publish(&other, app, dep, Some(id)).await);
    let elsewhere = Context {
        actor: Actor {
            on_behalf_of: Some(w.owner),
            ..agent.actor
        },
        ..agent.clone()
    };
    refused(w.publish(&elsewhere, app, dep, Some(id)).await);
    let dep2 = w.preview(&agent, app, site).await;
    refused(w.publish(&agent, app, dep2, Some(id)).await);
    let foreign = w.preview(&agent, other_app, site).await;
    refused(w.publish(&agent, other_app, foreign, Some(id)).await);
    // A missing approval.
    refused(w.publish(&agent, app, dep, Some(Uuid::now_v7())).await);
    assert_eq!(w.live(app).await, None);
    // Still usable by the agent that asked (the refusals took nothing).
    assert_eq!(w.row(app, id).await.status, "approved");
    // The live deployment changed since the request: the request of the roles preview named
    // `roles_added: [member]` against no live deployment; after a person publishes that preview
    // the agent's publish would add no role any more.
    let rdep = w.preview(&agent, app, roles).await;
    let rid = w.ask(&agent, app, rdep).await;
    w.decide(&w.o(), app, rid, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let Published::Live(by_person) = w.publish(&w.o(), app, rdep, None).await.unwrap() else {
        panic!("a person publishes at once");
    };
    refused(w.publish(&agent, app, rdep, Some(rid)).await);
    assert_eq!(w.row(app, rid).await.status, "approved");
    assert_eq!(w.live(app).await, Some(by_person.id));
    // Expired: a request decided more than 15 minutes ago (the decision written at that time).
    let old = w.ask(&agent, app, dep2).await;
    let store = w.s.apps.store();
    store
        .decide_approval(
            &w.o(),
            app,
            old,
            ApprovalDecision {
                approve: true,
                comment: None,
                telemetry_fields: json!([]),
                classes: json!([]),
                trash_seq: 0,
                event: json!({}),
            },
            crate::now() - time::Duration::minutes(16),
        )
        .await
        .unwrap();
    refused(w.publish(&agent, app, dep2, Some(old)).await);
    assert_eq!(
        w.s.apps
            .get_approval(&w.o(), app, old, Duration::ZERO, URL)
            .await
            .unwrap()["status"],
        "expired"
    );
}

/// The archive, the manifest and the binding targets of a deployment do not change, so these
/// cases seed approvals whose bound values differ through the store.
#[tokio::test]
async fn an_approval_for_another_archive_manifest_or_bindings_is_refused() {
    let w = world().await;
    let app = w.app("Bound").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let row =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, dep)
            .await
            .unwrap()
            .unwrap();
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    let now =
        w.s.apps
            .requested(&agent, &app_row, &row, false)
            .await
            .unwrap();
    let store = w.s.apps.store();
    let seeded = |archive: [u8; 32], manifest: [u8; 32], bindings: Value| {
        let now = now.clone();
        let agent = agent.clone();
        async move {
            let id = Uuid::now_v7();
            store
                .insert_approval(
                    &agent,
                    NewApproval {
                        id,
                        app_node_id: app,
                        deployment_id: dep,
                        changes: now.changes.clone(),
                        bound_archive_hash: archive,
                        bound_manifest_hash: manifest,
                        bound_bindings: bindings,
                        expires_at: crate::now() + time::Duration::hours(1),
                    },
                )
                .await
                .unwrap();
            id
        }
    };
    let good = (
        row.archive.content_hash,
        now.manifest_hash,
        now.bound_bindings.clone(),
    );
    let cases = [
        ("archive", seeded([9; 32], good.1, good.2.clone()).await),
        ("manifest", seeded(good.0, [9; 32], good.2.clone()).await),
        (
            "bindings",
            seeded(
                good.0,
                good.1,
                json!([{ "name": "docs", "kind": "node", "target_node_id": w.folder,
                         "role": "view", "api": null, "scopes": [] }]),
            )
            .await,
        ),
    ];
    for (what, id) in cases {
        w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
            .await
            .unwrap();
        let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
        assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{what}");
        assert_eq!(w.row(app, id).await.status, "approved", "{what}");
    }
    assert_eq!(w.live(app).await, None);
    // The same seed with the true values goes live.
    let id = seeded(good.0, good.1, good.2).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let Published::Live(_) = w.publish(&agent, app, dep, Some(id)).await.unwrap() else {
        panic!("live");
    };
}

/// A binding that keeps its name but changes its target shows as removed and added again, and
/// a later change of the live binding's target makes the approval stale (Kimi W-3b, 1).
#[tokio::test]
async fn a_changed_binding_target_is_shown_and_binds_the_approval() {
    let w = world().await;
    let app = w.app("Bound targets").await;
    let (a, b, c) = (
        w.node(w.folder, "A", NodeKind::Folder).await,
        w.node(w.folder, "B", NodeKind::Folder).await,
        w.node(w.folder, "C", NodeKind::Folder).await,
    );
    let bound = |name: &str, target: NodeId| {
        let manifest = format!(
            "runtime: static\nbindings:\n  docs:\n    node: \"node:{target}\"\n    role: view\n"
        );
        let w = &w;
        let name = name.to_string();
        async move {
            w.site(
                &name,
                &[("app.yaml", manifest.as_bytes()), ("index.html", INDEX)],
            )
            .await
        }
    };
    let site_a = bound("to a", a).await;
    let site_b = bound("to b", b).await;
    let site_c = bound("to c", c).await;
    let first = w.preview(&w.o(), app, site_a).await;
    let Published::Live(_) = w.publish(&w.o(), app, first, None).await.unwrap() else {
        panic!("live");
    };
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site_b).await;
    let id = w.ask(&agent, app, dep).await;
    let changes = w.row(app, id).await.changes;
    assert_eq!(changes["bindings_removed"], json!(["docs"]), "{changes}");
    assert!(
        changes["bindings_added"]
            .to_string()
            .contains(&b.to_string()),
        "{changes}"
    );
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // The live binding moves from A to C: the same names, another live target.
    let third = w.preview(&w.o(), app, site_c).await;
    let Published::Live(live) = w.publish(&w.o(), app, third, None).await.unwrap() else {
        panic!("live");
    };
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    assert_eq!(w.live(app).await, Some(live.id));
}

/// The same manifest text resolving to another folder (a path binding after a rename) is a
/// changed binding too, on the request and after the decision (Kimi W-3b re-check, 1).
#[tokio::test]
async fn a_path_binding_that_resolves_elsewhere_is_shown_and_binds_the_approval() {
    let w = world().await;
    let app = w.app("Bound paths").await;
    let a = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let path = w.s.nodes.path_of(&w.o(), a).await.unwrap();
    let manifest =
        format!("runtime: static\nbindings:\n  docs:\n    node: \"{path}\"\n    role: view\n");
    let site = w
        .site(
            "by path",
            &[("app.yaml", manifest.as_bytes()), ("index.html", INDEX)],
        )
        .await;
    let move_away = |n: NodeId, name: &str| {
        let w = &w;
        let name = name.to_string();
        async move {
            w.s.nodes
                .rename(&w.o(), n, name, OnConflict::Fail, None)
                .await
                .unwrap();
        }
    };
    let first = w.preview(&w.o(), app, site).await;
    let Published::Live(_) = w.publish(&w.o(), app, first, None).await.unwrap() else {
        panic!("live");
    };
    // Another folder takes the name: the same manifest now resolves to B.
    move_away(a, "Shared A").await;
    let b = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    let changes = w.row(app, id).await.changes;
    assert_eq!(changes["bindings_removed"], json!(["docs"]), "{changes}");
    assert!(
        changes["bindings_added"]
            .to_string()
            .contains(&b.to_string()),
        "{changes}"
    );
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // Then the live binding moves to C through the same path: stale.
    move_away(b, "Shared B").await;
    let c = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let third = w.preview(&w.o(), app, site).await;
    let Published::Live(live) = w.publish(&w.o(), app, third, None).await.unwrap() else {
        panic!("live");
    };
    let _ = c;
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    assert_eq!(w.live(app).await, Some(live.id));
}

/// A rollback to an older release with the same manifest text shows the older release's
/// targets, and a live binding without a row (as after a restore of the app) counts as a
/// change too (Kimi W-3b re-check 2).
#[tokio::test]
async fn a_rollback_and_a_missing_live_row_show_their_binding_changes() {
    let w = world().await;
    let app = w.app("Rolled").await;
    let a = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let path = w.s.nodes.path_of(&w.o(), a).await.unwrap();
    let manifest =
        format!("runtime: static\nbindings:\n  docs:\n    node: \"{path}\"\n    role: view\n");
    let site = w
        .site(
            "by path",
            &[("app.yaml", manifest.as_bytes()), ("index.html", INDEX)],
        )
        .await;
    // L1 binds A; then B takes the name and L2 binds B.
    let p1 = w.preview(&w.o(), app, site).await;
    let Published::Live(l1) = w.publish(&w.o(), app, p1, None).await.unwrap() else {
        panic!("live");
    };
    w.s.nodes
        .rename(&w.o(), a, "Shared A".into(), OnConflict::Fail, None)
        .await
        .unwrap();
    let b = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let p2 = w.preview(&w.o(), app, site).await;
    let Published::Live(_) = w.publish(&w.o(), app, p2, None).await.unwrap() else {
        panic!("live");
    };
    // The agent asks to roll back to L1: A is added, docs (B) removed.
    let agent = w.agent(w.editor).await;
    let id = w.ask(&agent, app, l1.id).await;
    let changes = w.row(app, id).await.changes;
    assert_eq!(changes["bindings_removed"], json!(["docs"]), "{changes}");
    assert!(
        changes["bindings_added"]
            .to_string()
            .contains(&a.to_string()),
        "{changes}"
    );
    // The live principal loses its row (as a trash of the app does; a restore does not give it
    // back): the next request shows docs as removed and added, against no live grant.
    let store = w.s.apps.store();
    let live_rows = store
        .list_bindings(
            w.team.id,
            &crate::apps::store::BindingQuery {
                principal: Some(app.0),
                active_only: true,
                limit: 100,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(live_rows.len(), 1);
    store
        .revoke_bindings(
            &w.o(),
            &*w.s.authz,
            &[live_rows[0].id],
            crate::apps::store::RevokeReason::AppTrashed,
        )
        .await
        .unwrap();
    let p3 = w.preview(&agent, app, site).await;
    let id3 = w.ask(&agent, app, p3).await;
    let changes = w.row(app, id3).await.changes;
    assert_eq!(changes["bindings_removed"], json!(["docs"]), "{changes}");
    assert!(
        changes["bindings_added"]
            .to_string()
            .contains(&b.to_string()),
        "{changes}"
    );
    // The rollback's approval was made against the live row of B; it is stale now.
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let e = w.publish(&agent, app, l1.id, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
}

#[tokio::test]
async fn a_persons_publish_ignores_approval_id() {
    let w = world().await;
    let app = w.app("Person").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    let Published::Live(live) = w.publish(&w.o(), app, dep, Some(id)).await.unwrap() else {
        panic!("a person publishes at once");
    };
    assert_eq!(w.live(app).await, Some(live.id));
    // The agent's request is untouched and the release names no approval.
    assert_eq!(w.row(app, id).await.status, "pending");
    let release =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, live.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(release.approval_id, None);
}

// ---------------------------------------------------------------------------- the decision

#[tokio::test]
async fn who_decides_and_with_which_rights() {
    let w = world().await;
    let app = w.app("Deciders").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    // The editor has edit on the owner's app, not manage.
    assert_eq!(
        authz::role_on(&*w.s.authz, &*w.s.nodes, &w.e(), app)
            .await
            .unwrap(),
        Some(Role::Edit)
    );
    let owners_agent = w.agent(w.owner).await;
    let editors_agent = w.agent(w.editor).await;
    let dep = w.preview(&owners_agent, app, site).await;
    let id = w.ask(&owners_agent, app, dep).await;
    // Agents never decide (also the one that asked).
    for c in [&owners_agent, &editors_agent] {
        let e = w
            .decide(c, app, id, json!({ "decision": "approve" }))
            .await
            .unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    }
    // The editor is not the agent's user and has no manage: 403, for deny too.
    for d in ["approve", "deny"] {
        let e = w
            .decide(&w.e(), app, id, json!({ "decision": d }))
            .await
            .unwrap_err();
        assert_eq!(e.http_status(), 403, "{d}");
    }
    // Classes from someone who may not decide: 403 whether the column is planned or not, so
    // no one learns the planned columns of a request (Kimi W-3b, 4).
    let e = w
        .decide(
            &w.e(),
            app,
            id,
            json!({ "decision": "approve", "classes": [{
                "database_id": Uuid::now_v7(), "schema": "public", "table": "plants",
                "column": "owner_email", "class": "personal" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 403);
    // The body: a long comment, a comment with NUL (Postgres `text` cannot hold it), classes for
    // a column that is not planned, lists with a deny.
    let e = w
        .decide(
            &w.o(),
            app,
            id,
            json!({ "decision": "approve", "comment": "x".repeat(501) }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    let e = w
        .decide(
            &w.o(),
            app,
            id,
            json!({ "decision": "approve", "comment": "a\u{0}b" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    assert_eq!(e.to_api().details.unwrap()["pointer"], "/comment");
    let e = w
        .decide(
            &w.o(),
            app,
            id,
            json!({ "decision": "approve", "classes": [{
                "database_id": Uuid::now_v7(), "schema": "public", "table": "plants",
                "column": "owner_email", "class": "personal" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    assert_eq!(e.to_api().details.unwrap()["pointer"], "/classes/0");
    let e = w
        .decide(
            &w.o(),
            app,
            id,
            json!({ "decision": "deny", "telemetry_fields": [
                { "field": "order_id", "kind": "log_field", "class": "personal" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    assert_eq!(w.row(app, id).await.status, "pending");
    // The owner (manage on the app) decides, with a telemetry field confirmed in the same step.
    let v = w
        .decide(
            &w.o(),
            app,
            id,
            json!({ "decision": "approve", "comment": "ok", "telemetry_fields": [
                { "field": "order_id", "kind": "log_field", "class": "personal" }] }),
        )
        .await
        .unwrap();
    assert_eq!(v["status"], "approved");
    let entries =
        w.s.journal
            .node_entries(&w.o(), app, i64::MAX, &[EventType::AppApprovalDecided], 10)
            .await
            .unwrap();
    assert_eq!(entries[0].data["telemetry_fields_confirmed"], 1);
    let fields =
        w.s.telemetry
            .list_fields(&w.s, &w.o(), app, false, PageRequest::default())
            .await
            .unwrap();
    assert!(
        fields
            .items
            .iter()
            .any(|f| serde_json::to_value(f).unwrap()["field"] == "order_id")
    );
    assert_eq!(
        serde_json::to_value(&fields.items[0]).unwrap()["confirmable_classes"],
        json!(["normal", "personal", "secret"])
    );
    // Decided: a second decision is 409.
    let e = w
        .decide(&w.o(), app, id, json!({ "decision": "deny" }))
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
}

#[tokio::test]
async fn a_refused_telemetry_confirmation_leaves_the_request_pending() {
    let w = world().await;
    let app = w.app("Fields").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    // The agent's user decides with edit, but confirming fields needs manage.
    let e = w
        .decide(
            &w.e(),
            app,
            id,
            json!({ "decision": "approve", "telemetry_fields": [
                { "field": "order_id", "kind": "log_field", "class": "normal" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 403);
    assert_eq!(w.row(app, id).await.status, "pending");
    // A field against the rules: 422 with the decision's pointer.
    let e = w
        .decide(
            &w.o(),
            app,
            id,
            json!({ "decision": "approve", "telemetry_fields": [
                { "field": "latency", "kind": "metric_label", "class": "personal" }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    assert_eq!(
        e.to_api().details.unwrap()["pointer"],
        "/telemetry_fields/0/class"
    );
    assert_eq!(w.row(app, id).await.status, "pending");
    // Without fields the agent's user decides.
    w.decide(&w.e(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pending_request_past_its_time_is_expired() {
    let w = world().await;
    let app = w.app("Late").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = Uuid::now_v7();
    w.s.apps
        .store()
        .insert_approval(
            &agent,
            NewApproval {
                id,
                app_node_id: app,
                deployment_id: dep,
                changes: json!({}),
                bound_archive_hash: [0; 32],
                bound_manifest_hash: [0; 32],
                bound_bindings: json!([]),
                expires_at: crate::now() - time::Duration::seconds(1),
            },
        )
        .await
        .unwrap();
    let v =
        w.s.apps
            .get_approval(&w.o(), app, id, Duration::ZERO, URL)
            .await
            .unwrap();
    assert_eq!(v["status"], "expired");
    let e = w
        .decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 409);
}

// ---------------------------------------------------------------------------- the hand-over

/// A request (seeded through the store) that lists a migration and a planned column on
/// `databases`.
async fn seed_migrations(w: &World, agent: &Context, app: NodeId, databases: &[NodeId]) -> Uuid {
    let site = w
        .site(
            &format!("site {}", Uuid::now_v7().simple()),
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let dep = w.preview(agent, app, site).await;
    let migrations: Vec<Value> = databases
        .iter()
        .map(|db| {
            json!({ "binding": format!("db{}", db.0.simple()), "database_id": db,
                    "name": "0002_add_owner", "status": "pending" })
        })
        .collect();
    let planned: Vec<Value> = databases
        .iter()
        .map(|db| {
            json!({ "database_id": db, "schema": "main", "table": "plants",
                    "column": "owner_email", "change": "added", "type": "text",
                    "suggested_class": "personal" })
        })
        .collect();
    let id = Uuid::now_v7();
    w.s.apps
        .store()
        .insert_approval(
            agent,
            NewApproval {
                id,
                app_node_id: app,
                deployment_id: dep,
                changes: json!({
                    "bindings_added": [], "bindings_removed": [], "roles_added": [],
                    "roles_removed": [], "secrets_missing": [], "migrations": migrations,
                    "planned_columns": planned, "unconfirmed_telemetry_fields": 0,
                    "unconfirmed_columns": databases.len(),
                }),
                bound_archive_hash: [0; 32],
                bound_manifest_hash: [0; 32],
                bound_bindings: json!([]),
                expires_at: crate::now() + time::Duration::hours(1),
            },
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn the_decider_needs_manage_on_every_listed_database_and_the_publish_gets_the_classes() {
    let w = world().await;
    let app = w.app("Data").await;
    // The editor manages one database (a grant of the owner) and only edits the other.
    let mine = w.database(&w.o(), "mine").await;
    let theirs = w.database(&w.o(), "theirs").await;
    w.s.sharing
        .add_grant(
            &w.o(),
            mine,
            crate::sharing::Grantee::User { id: w.editor },
            Role::Manage,
        )
        .await
        .unwrap();
    assert_eq!(
        authz::role_on(&*w.s.authz, &*w.s.nodes, &w.e(), mine)
            .await
            .unwrap(),
        Some(Role::Manage)
    );
    assert!(
        authz::role_on(&*w.s.authz, &*w.s.nodes, &w.e(), theirs)
            .await
            .unwrap()
            < Some(Role::Manage)
    );
    let agent = w.agent(w.editor).await;
    // A database the decider does not manage: 403, the error names no database.
    let both = seed_migrations(&w, &agent, app, &[mine, theirs]).await;
    let e = w
        .decide(&w.e(), app, both, json!({ "decision": "approve" }))
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 403);
    let text = format!("{:?}", e.to_api());
    assert!(!text.contains(&theirs.to_string()) && !text.contains(&mine.to_string()));
    assert_eq!(w.row(app, both).await.status, "pending");
    // A deny needs no database right.
    w.decide(&w.e(), app, both, json!({ "decision": "deny" }))
        .await
        .unwrap();
    // A class on a database the decider does not manage, through `classes` only: 422 first
    // (not planned), so no database outside the request is ever checked or named.
    let only_mine = seed_migrations(&w, &agent, app, &[mine]).await;
    let class = |db: NodeId| {
        json!({ "database_id": db, "schema": "main", "table": "plants",
                "column": "owner_email", "class": "secret" })
    };
    let e = w
        .decide(
            &w.e(),
            app,
            only_mine,
            json!({ "decision": "approve", "classes": [class(theirs)] }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 422);
    // Its own database: approved with the class.
    let v = w
        .decide(
            &w.e(),
            app,
            only_mine,
            json!({ "decision": "approve", "classes": [class(mine)] }),
        )
        .await
        .unwrap();
    assert_eq!(v["status"], "approved");
    assert_eq!(w.row(app, only_mine).await.classes, json!([class(mine)]));
    // Before the take there is nothing to hand over.
    let e =
        w.s.apps
            .approved_migrations(&agent, app, only_mine)
            .await
            .unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    // The publish takes it (step 4), then gets the migrations and the classes per database.
    let dep = w.row(app, only_mine).await.deployment_id;
    w.s.apps
        .store()
        .take_approval(&agent, app, only_mine, dep, crate::now())
        .await
        .unwrap()
        .unwrap();
    let got =
        w.s.apps
            .approved_migrations(&agent, app, only_mine)
            .await
            .unwrap();
    assert_eq!(got.approval_id, Some(only_mine));
    assert_eq!(got.decided_by, w.editor);
    assert_eq!(
        got.databases,
        vec![ApprovedDatabase {
            database_id: mine,
            migrations: vec![ApprovedMigration {
                binding: format!("db{}", mine.0.simple()),
                name: "0002_add_owner".into(),
            }],
            classes: vec![DecidedClass {
                schema: "main".into(),
                table: "plants".into(),
                column: "owner_email".into(),
                class: DataClass::Secret,
            }],
        }]
    );
    // Only for the agent that took it.
    let other = w.agent(w.editor).await;
    assert!(
        w.s.apps
            .approved_migrations(&other, app, only_mine)
            .await
            .is_err()
    );
}

// ---------------------------------------------------------------------------- list and get

#[tokio::test]
async fn an_agent_lists_and_reads_only_its_own_requests() {
    let w = world().await;
    let app = w.app("Listed").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let a1 = w.agent(w.editor).await;
    let a2 = w.agent(w.editor).await;
    let dep = w.preview(&a1, app, site).await;
    let mine = w.ask(&a1, app, dep).await;
    let theirs = w.ask(&a2, app, dep).await;
    let ids = |p: Page<Value>| -> Vec<String> {
        p.items
            .iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect()
    };
    let list = |c: Context, status: Option<&'static str>, page: PageRequest| {
        let w = &w;
        async move {
            w.s.apps
                .list_approvals(&c, app, status, page, URL)
                .await
                .unwrap()
        }
    };
    // A person sees both, newest first; an agent only its own.
    assert_eq!(
        ids(list(w.e(), None, PageRequest::default()).await),
        [theirs.to_string(), mine.to_string()]
    );
    assert_eq!(
        ids(list(a1.clone(), None, PageRequest::default()).await),
        [mine.to_string()]
    );
    assert_eq!(
        ids(list(a2.clone(), None, PageRequest::default()).await),
        [theirs.to_string()]
    );
    // The status filter and the cursor.
    w.decide(&w.o(), app, theirs, json!({ "decision": "deny" }))
        .await
        .unwrap();
    assert_eq!(
        ids(list(w.e(), Some("pending"), PageRequest::default()).await),
        [mine.to_string()]
    );
    assert_eq!(
        ids(list(w.e(), Some("denied"), PageRequest::default()).await),
        [theirs.to_string()]
    );
    let first = list(
        w.e(),
        None,
        PageRequest {
            cursor: None,
            limit: Some(1),
        },
    )
    .await;
    assert_eq!(ids(first.clone()), [theirs.to_string()]);
    let next = list(
        w.e(),
        None,
        PageRequest {
            cursor: first.next_cursor,
            limit: Some(1),
        },
    )
    .await;
    assert_eq!(ids(next.clone()), [mine.to_string()]);
    assert!(next.next_cursor.is_none());
    // getAppApproval: another agent's request is not found.
    let e =
        w.s.apps
            .get_approval(&a1, app, theirs, Duration::ZERO, URL)
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 404);
    let v =
        w.s.apps
            .get_approval(&a1, app, mine, Duration::ZERO, URL)
            .await
            .unwrap();
    assert_eq!(
        v["review_url"],
        format!("{URL}/t/{}/apps/{app}/approvals/{mine}", w.team.id)
    );
    // An agent with the scope view gets 403: reading requests needs edit (review R14).
    let viewer = w.agent_with(w.editor, Role::View).await;
    assert_eq!(
        w.s.apps
            .list_approvals(&viewer, app, None, PageRequest::default(), URL)
            .await
            .unwrap_err()
            .http_status(),
        403
    );
}

#[tokio::test]
async fn get_with_wait_returns_when_the_person_decides() {
    let w = Arc::new(world().await);
    let app = w.app("Waiting").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    // Nothing changes: the same state after the wait.
    let t = std::time::Instant::now();
    let v =
        w.s.apps
            .get_approval(&agent, app, id, Duration::from_millis(300), URL)
            .await
            .unwrap();
    assert_eq!(v["status"], "pending");
    assert!(t.elapsed() >= Duration::from_millis(250));
    // A decision during the wait answers at once.
    let waiter = {
        let (w, agent) = (w.clone(), agent.clone());
        tokio::spawn(async move {
            let t = std::time::Instant::now();
            let v =
                w.s.apps
                    .get_approval(&agent, app, id, Duration::from_secs(20), URL)
                    .await
                    .unwrap();
            (v, t.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let (v, took) = waiter.await.unwrap();
    assert_eq!(v["status"], "approved");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// A waited read of a request in a final state (`expired`, `denied`, `used`) returns at once: it
/// can never change, so the call neither holds nor reads the store in a loop (review of W-3b, 1;
/// before the fix an expired request was read every 10 ms for the whole wait).
#[tokio::test]
async fn get_with_wait_returns_at_once_for_a_final_state() {
    let w = world().await;
    let app = w.app("Final").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let waited = |id: Uuid| {
        let (w, agent) = (&w, agent.clone());
        async move {
            let t = std::time::Instant::now();
            let v =
                w.s.apps
                    .get_approval(&agent, app, id, Duration::from_secs(20), URL)
                    .await
                    .unwrap();
            let took = t.elapsed();
            assert!(
                took < Duration::from_secs(2),
                "{} took {took:?}",
                v["status"]
            );
            v["status"].as_str().unwrap().to_owned()
        }
    };
    // Expired: pending past its time.
    let expired = Uuid::now_v7();
    w.s.apps
        .store()
        .insert_approval(
            &agent,
            NewApproval {
                id: expired,
                app_node_id: app,
                deployment_id: dep,
                changes: json!({}),
                bound_archive_hash: [0; 32],
                bound_manifest_hash: [0; 32],
                bound_bindings: json!([]),
                expires_at: crate::now() - time::Duration::seconds(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(waited(expired).await, "expired");
    // Denied.
    let denied = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, denied, json!({ "decision": "deny" }))
        .await
        .unwrap();
    assert_eq!(waited(denied).await, "denied");
    // Used.
    let used = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, used, json!({ "decision": "approve" }))
        .await
        .unwrap();
    assert!(matches!(
        w.publish(&agent, app, dep, Some(used)).await.unwrap(),
        Published::Live(_)
    ));
    assert_eq!(waited(used).await, "used");
}

/// `app.approval_decided` in the changes feed reaches only those who read publish requests:
/// `edit` on the app, and an agent only for its own request (Kimi W-3b, 2).
#[tokio::test]
async fn the_decision_entry_reaches_only_readers_of_publish_requests() {
    use crate::journal::feed::{ChangesQuery, ServicesAccess, list_changes};
    let w = world().await;
    let app = w.app("Feed").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "deny" }))
        .await
        .unwrap();
    let sees = |c: Context| {
        let w = &w;
        async move {
            let access = ServicesAccess {
                services: &w.s,
                ctx: &c,
            };
            let mut after = None;
            loop {
                let page = list_changes(
                    &*w.s.journal,
                    &access,
                    &c,
                    ChangesQuery {
                        after,
                        limit: Some(500),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                if page
                    .items
                    .iter()
                    .any(|e| e.event == EventType::AppApprovalDecided)
                {
                    return true;
                }
                if !page.has_more {
                    return false;
                }
                after = crate::journal::decode_cursor(&page.next_cursor).ok();
            }
        }
    };
    assert!(sees(w.o()).await, "the owner");
    assert!(sees(w.e()).await, "the editor (edit on the app)");
    assert!(sees(agent.clone()).await, "the agent that asked");
    let other = w.agent(w.editor).await;
    assert!(!sees(other).await, "another agent of the same user");
    let viewer = w.agent_with(w.editor, Role::View).await;
    assert!(!sees(viewer).await, "an agent with the scope view");
}

/// The release of an approved publish compares the plan it grants (under the live switch) with
/// the approval's bindings: another plan than the approved one is refused before anything
/// changes (Kimi W-3b re-check 3: a path that resolves elsewhere between the use's check and the
/// release's own resolution).
#[tokio::test]
async fn the_release_grants_only_the_approved_binding_plan() {
    let w = world().await;
    let app = w.app("Release plan").await;
    let a = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let path = w.s.nodes.path_of(&w.o(), a).await.unwrap();
    let manifest =
        format!("runtime: static\nbindings:\n  docs:\n    node: \"{path}\"\n    role: view\n");
    let site = w
        .site(
            "plan",
            &[("app.yaml", manifest.as_bytes()), ("index.html", INDEX)],
        )
        .await;
    let agent = w.agent(w.editor).await;
    let dep = w.preview(&agent, app, site).await;
    let row =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, dep)
            .await
            .unwrap()
            .unwrap();
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    let approved =
        w.s.apps
            .requested(&agent, &app_row, &row, false)
            .await
            .unwrap();
    let planned =
        w.s.apps
            .check_publish_bindings(&agent, app, dep, row.manifest.as_ref().unwrap())
            .await
            .unwrap();
    fn release(bound: &Value) -> ApprovedRelease<'_> {
        ApprovedRelease {
            id: Uuid::nil(),
            bound_bindings: bound,
            migrations: None,
            trash_seq: 0,
        }
    }
    // The approved plan passes.
    w.s.apps
        .check_release_plan(
            w.team.id,
            &app_row,
            &planned,
            release(&approved.bound_bindings),
        )
        .await
        .unwrap();
    // A plan that names another target than the approved one is refused.
    let mut other = approved.bound_bindings.clone();
    other["plan"]["docs"]["target_node_id"] = json!(w.folder);
    let e =
        w.s.apps
            .check_release_plan(w.team.id, &app_row, &planned, release(&other))
            .await
            .unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"));
    // So is a change of the live side.
    let mut live = approved.bound_bindings.clone();
    live["live_rows"]["docs"] = json!({ "target_node_id": a });
    assert!(
        w.s.apps
            .check_release_plan(w.team.id, &app_row, &planned, release(&live))
            .await
            .is_err()
    );
}

/// End to end (Kimi W-3b re-check 4): an approved rollback to a release without rows of its own
/// resolves its path binding again in the release; when the path moves to another folder
/// between the use's check and the release, the release refuses (approval_stale) and nothing
/// changes: the same live deployment, the same live grant, no grant to the new folder.
#[tokio::test]
async fn a_path_that_moves_during_an_approved_rollback_stops_the_release() {
    let w = Arc::new(world().await);
    let app = w.app("Moving path").await;
    let a = w.node(w.folder, "Shared", NodeKind::Folder).await;
    let path = w.s.nodes.path_of(&w.o(), a).await.unwrap();
    let manifest =
        format!("runtime: static\nbindings:\n  docs:\n    node: \"{path}\"\n    role: view\n");
    let site = w
        .site(
            "moving",
            &[("app.yaml", manifest.as_bytes()), ("index.html", INDEX)],
        )
        .await;
    // Three releases of the same manifest; the live row stays the first release's.
    let mut releases = Vec::new();
    for _ in 0..3 {
        let p = w.preview(&w.o(), app, site).await;
        let Published::Live(l) = w.publish(&w.o(), app, p, None).await.unwrap() else {
            panic!("live");
        };
        releases.push(l.id);
    }
    let live_rows = || {
        let w = w.clone();
        async move {
            w.s.apps
                .store()
                .list_bindings(
                    w.team.id,
                    &crate::apps::store::BindingQuery {
                        principal: Some(app.0),
                        active_only: true,
                        limit: 100,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        }
    };
    let before = live_rows().await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].target_node_id, a);
    // The agent asks to roll back to the second release; nothing changes about bindings.
    let agent = w.agent(w.editor).await;
    let id = w.ask(&agent, app, releases[1]).await;
    assert_eq!(w.row(app, id).await.changes["bindings_removed"], json!([]));
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // Stop the publish after its checks and the take, move the path, then let it go on.
    let (entered, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *USE_PAUSE.lock().unwrap() = Some((id, entered.clone(), release.clone()));
    let publishing = {
        let (w, agent, rollback) = (w.clone(), agent.clone(), releases[1]);
        tokio::spawn(async move { w.publish(&agent, app, rollback, Some(id)).await })
    };
    entered.notified().await;
    w.s.nodes
        .rename(&w.o(), a, "Shared A".into(), OnConflict::Fail, None)
        .await
        .unwrap();
    let b = w.node(w.folder, "Shared", NodeKind::Folder).await;
    release.notify_one();
    let e = publishing.await.unwrap().unwrap_err();
    *USE_PAUSE.lock().unwrap() = None;
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    assert_eq!(w.live(app).await, Some(releases[2]));
    let after = live_rows().await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, before[0].id);
    assert_ne!(after[0].target_node_id, b);
    assert_eq!(w.row(app, id).await.status, "used");
}

// ------------------------------------------------------------------ card PUBLISH-2

const V1: &[u8] = b"runtime: static\nroles:\n  member:\n    description: Can use it\n    default: true\n  admin:\n    description: Runs it\n    grants_roles: true\n";
const V2: &[u8] = b"runtime: static\nroles:\n  member:\n    description: Can use it\n  admin:\n    description: Runs it\n    default: true\n    grants_roles: true\n";

/// WEB-1: the request names a role that gets a new power, although no role is added or removed,
/// and another source folder; and it is stale once the live side of the power changed.
#[tokio::test]
async fn a_request_names_the_new_powers_of_a_role_and_binds_them() {
    let w = world().await;
    let app = w.app("Powers").await;
    let v1 = w
        .site("powers v1", &[("app.yaml", V1), ("index.html", INDEX)])
        .await;
    let v2 = w
        .site("powers v2", &[("app.yaml", V2), ("index.html", INDEX)])
        .await;
    let first = w.preview(&w.o(), app, v1).await;
    w.publish(&w.o(), app, first, None).await.unwrap();
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, v2).await;
    let id = w.ask(&agent, app, dep).await;
    let changes = w.row(app, id).await.changes;
    assert_eq!(changes["roles_added"], json!([]));
    assert_eq!(changes["roles_removed"], json!([]));
    assert_eq!(
        changes["roles_changed"],
        json!([
            { "role": "admin", "default": { "from": false, "to": true },
              "grants_roles": { "from": true, "to": true } },
            { "role": "member", "default": { "from": true, "to": false },
              "grants_roles": { "from": false, "to": false } },
        ])
    );
    assert_eq!(changes["runtime"], Value::Null);
    assert_eq!(changes["source"], json!({ "from": v1, "to": v2 }));
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // The live version gets these powers meanwhile: the person approved another change.
    let same = w.preview(&w.o(), app, v2).await;
    w.publish(&w.o(), app, same, None).await.unwrap();
    let live = w.live(app).await;
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    assert_eq!(w.live(app).await, live);
}

/// The pure rules: a new role shows its powers, the runtime shows only against a live version,
/// and a request of a server before these keys is stale.
#[test]
fn powers_and_the_runtime_are_compared() {
    let live = json!({ "runtime": "static", "roles": { "member": { "default": true } } });
    let next = json!({ "runtime": "node22", "roles": {
        "member": { "default": true }, "boss": { "grants_roles": true }, "plain": {} } });
    let changed = roles_changed(&next, Some(&live));
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0]["role"], "boss");
    assert_eq!(
        changed_pair(live.get("runtime"), next.get("runtime")),
        json!({ "from": "static", "to": "node22" })
    );
    assert_eq!(changed_pair(None, next.get("runtime")), Value::Null);
    let old = json!({ "roles_added": [] });
    let new = json!({ "roles_added": [], "roles_changed": [], "runtime": null, "source": null });
    assert!(!same_changes(&old, &new));
    assert!(same_changes(&new, &new));
}

/// Kimi r23: a server of the release before compares the plain hash of the canonical JSON and fewer
/// `changes`. The hash of today differs, so that server refuses the approval of a new request.
#[tokio::test]
async fn a_server_of_the_release_before_refuses_a_new_approval() {
    let w = world().await;
    let app = w.app("Rollout").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let a = w.row(app, id).await;
    let store = w.s.apps.store();
    let d = store.get_deployment(w.team.id, app, dep).await.unwrap();
    let d = d.unwrap();
    let canonical = crate::apps::deployments::canonical(d.manifest.as_ref().unwrap());
    let before = Requested {
        changes: a.changes.clone(),
        bound_bindings: a.bound_bindings.clone(),
        manifest_hash: *blake3::hash(&canonical).as_bytes(),
    };
    let e = check_bound(&a, &d.archive.content_hash, &before).unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    // Also the servers of PUBLISH-2 (2), APPROVER (3) and EVT-A (4) compute a different hash. The
    // second does not know that an agent cannot publish events that nobody saw, and the page of the
    // third does not show the class that a planned column has now (card DB-GATE-2).
    let mut e = e;
    for version in [2, 3, 4] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(format!("ruum approval {version}\n").as_bytes());
        hasher.update(&canonical);
        let older = Requested {
            manifest_hash: *hasher.finalize().as_bytes(),
            ..before.clone()
        };
        e = check_bound(&a, &d.archive.content_hash, &older).unwrap_err();
        assert_eq!(
            hint(&e).as_deref(),
            Some("approval_stale"),
            "{version}: {e:?}"
        );
    }
    // The agent reads that it has to ask again, not that somebody changed its app.yaml.
    let said = e.to_string();
    assert!(said.contains("Ruum was updated"), "{said}");
    assert!(said.contains("without approval_id"), "{said}");
    let now = Requested {
        manifest_hash: manifest_hash(d.manifest.as_ref().unwrap()),
        ..before
    };
    check_bound(&a, &d.archive.content_hash, &now).unwrap();
}

/// Kimi, card APPROVER, 1: a server of the release before takes the decision on a new request. It
/// shows not all that the request names, and leaves the hash of the request as it is.
#[tokio::test]
async fn a_decision_of_a_server_of_the_release_before_is_refused() {
    let w = world().await;
    let app = w.app("Rollout decision").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    let asked = w.row(app, id).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    let decided = w.row(app, id).await;
    assert_ne!(decided.bound_manifest_hash, asked.bound_manifest_hash);
    let store = w.s.apps.store();
    let d = store.get_deployment(w.team.id, app, dep).await.unwrap();
    let d = d.unwrap();
    let now = Requested {
        changes: asked.changes.clone(),
        bound_bindings: asked.bound_bindings.clone(),
        manifest_hash: asked.bound_manifest_hash,
    };
    let old = ApprovalRow {
        bound_manifest_hash: asked.bound_manifest_hash,
        ..decided.clone()
    };
    let e = check_bound(&old, &d.archive.content_hash, &now).unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    check_bound(&decided, &d.archive.content_hash, &now).unwrap();
    w.publish(&agent, app, dep, Some(id)).await.unwrap();
}

/// Independent Kimi review of card APPROVER: a page from before an update does not show all that a new
/// request names, so its approval is refused and writes nothing; the reloaded page can approve.
#[tokio::test]
async fn an_approval_from_a_page_of_the_release_before_is_refused() {
    let w = world().await;
    let app = w.app("Old page").await;
    let site = w
        .site("site", &[("app.yaml", MANIFEST), ("index.html", INDEX)])
        .await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    let asked = w.row(app, id).await;
    let field = json!([{ "field": "order_id", "kind": "log_field", "class": "normal" }]);
    for rules in [None, Some(REVIEW_RULES - 1), Some(REVIEW_RULES + 1)] {
        let mut body = json!({ "decision": "approve", "telemetry_fields": field.clone() });
        if let Some(r) = rules {
            body["review_rules"] = json!(r);
        }
        let e = w.decide_from_page(&w.o(), app, id, body).await.unwrap_err();
        assert_eq!(e.http_status(), 409, "{rules:?}: {e:?}");
        assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{rules:?}");
        assert_eq!(e.to_api().details.unwrap()["reason"], "review_rules");
        assert_eq!(w.row(app, id).await, asked, "{rules:?}");
        let fields =
            w.s.telemetry
                .list_fields(&w.s, &w.o(), app, false, PageRequest::default())
                .await
                .unwrap();
        assert!(fields.items.is_empty(), "nothing is confirmed: {rules:?}");
    }
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // An old page can always deny.
    let second = w.app("Old page, deny").await;
    let dep = w.preview(&agent, second, site).await;
    let id = w.ask(&agent, second, dep).await;
    w.decide_from_page(&w.o(), second, id, json!({ "decision": "deny" }))
        .await
        .unwrap();
}

/// The version of the bound hash, the number that an approval names and the number in the web page are
/// one: a change of the rules that forgets the page would refuse every approval.
#[test]
fn the_page_and_the_server_have_the_same_review_rules() {
    assert_eq!(
        BOUND_VERSION,
        format!("ruum approval {REVIEW_RULES}\n").as_bytes()
    );
    let page = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../web/src/pages/apps/changes.ts"
    );
    let page = std::fs::read_to_string(page).unwrap();
    assert!(page.contains(&format!("export const REVIEW_RULES = {REVIEW_RULES}\n")));
}

/// Where the server may connect: no list is every address, an empty list is none, and a site
/// without a server says nothing.
#[test]
fn addresses_are_compared() {
    let server = |egress: Value| json!({ "runtime": "node22", "egress": egress });
    let any = json!({ "any": true, "hosts": [] });
    let none = json!({ "any": false, "hosts": [] });
    let two = json!({ "any": false, "hosts": ["a.example", "b.example"] });
    let list = server(json!({ "allow": ["b.example", "a.example", "b.example"] }));
    let site = json!({ "runtime": "static" });
    let free = json!({ "runtime": "node22" });
    let changed = |new: &Value, live: Option<&Value>| egress_changed(new, live);
    assert_eq!(changed(&free, None), json!({ "from": null, "to": any }));
    assert_eq!(
        changed(&free, Some(&site)),
        json!({ "from": null, "to": any })
    );
    assert_eq!(
        changed(&free, Some(&list)),
        json!({ "from": two, "to": any })
    );
    assert_eq!(
        changed(&server(json!({ "allow": [] })), Some(&list)),
        json!({ "from": two, "to": none })
    );
    let sorted = server(json!({ "allow": ["a.example", "b.example"] }));
    assert_eq!(changed(&sorted, Some(&list)), Value::Null);
    assert_eq!(changed(&server(json!({})), Some(&free)), Value::Null);
    assert_eq!(changed(&site, Some(&list)), Value::Null);
    let (a, b) = (
        json!({ "egress": null }),
        json!({ "egress": { "to": any } }),
    );
    assert!(!same_changes(&a, &b));
}

/// A job counts as changed by its schedule, path or time limit; without one the limit is that of a run.
#[test]
fn jobs_are_compared() {
    let job = |path: &str| json!({ "schedule": "0 3 * * *", "path": path });
    let terms = |path: &str, limit: u32| json!({ "schedule": "0 3 * * *", "path": path, "timeout_seconds": limit });
    let live = json!({ "jobs": { "gone": job("/g"), "kept": job("/k"), "slow": job("/s") } });
    let next =
        json!({ "jobs": { "new": job("/n"), "kept": terms("/k", 60), "slow": terms("/s", 900) } });
    assert_eq!(
        json!(jobs_changed(&next, Some(&live))),
        json!([
            { "job": "gone", "from": terms("/g", 60), "to": null },
            { "job": "new", "from": null, "to": terms("/n", 60) },
            { "job": "slow", "from": terms("/s", 60), "to": terms("/s", 900) },
        ])
    );
    assert_eq!(jobs_changed(&next, None).len(), 3);
}

/// Blocks the live change until it is opened.
struct Held {
    entered: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

#[async_trait]
impl LiveReleaseHook for Held {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        self.entered.notify_one();
        self.open.notified().await;
        Ok(())
    }
}

/// RELIABILITY-1: an agent whose connection closes after its approval was taken still gets its
/// release; before, the approval was used and nothing was live.
#[tokio::test]
async fn an_approved_publish_goes_on_when_its_caller_is_gone() {
    let w = world().await;
    let hook = Arc::new(Held {
        entered: tokio::sync::Notify::new(),
        open: tokio::sync::Notify::new(),
    });
    w.s.apps.add_live_hook(hook.clone());
    let app = w.app("Agent gone").await;
    let site = w
        .site(
            "agent gone site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, site).await;
    let id = w.ask(&agent, app, dep).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    {
        let mut publish = Box::pin(w.publish(&agent, app, dep, Some(id)));
        tokio::select! {
            r = &mut publish => panic!("the hook did not hold the publish: {r:?}"),
            () = hook.entered.notified() => {}
        }
    }
    assert_eq!(w.row(app, id).await.status, "used");
    hook.open.notify_one();
    tokio::time::timeout(Duration::from_secs(20), w.s.apps.background_idle())
        .await
        .expect("the publish ends");
    assert!(
        w.live(app).await.is_some(),
        "the approval is used and nothing is live"
    );
}

/// Classes are a person's word: an agent's publish that carries some is refused.
#[tokio::test]
async fn an_agent_confirms_no_classes_with_its_publish() {
    let w = world().await;
    let app = w.app("Agent classes").await;
    let site = w
        .site(
            "agent classes site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, site).await;
    let e =
        w.s.apps
            .publish_deployment(
                &agent,
                app,
                dep,
                PublishDeployment {
                    classes: Some(Vec::new()),
                    ..Default::default()
                },
                URL,
            )
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 422);
    assert_eq!(hint(&e).as_deref(), Some("/classes"));
}

/// Backlog W3B-1: an agent's publish request reports the real count of unconfirmed telemetry
/// fields of the app (not a constant 0). The count is not bound: confirming a field, or a field
/// that comes in after the decision, does not make the approval stale.
#[tokio::test]
async fn a_request_counts_unconfirmed_telemetry_fields() {
    use crate::telemetry::FieldKind;

    let w = world().await;
    let app = w.app("Telemetry count").await;
    let site = w
        .site(
            "telemetry count site",
            &[("app.yaml", MANIFEST), ("index.html", INDEX)],
        )
        .await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, site).await;
    // Before any field is recorded: 0.
    let id0 = w.ask(&agent, app, dep).await;
    assert_eq!(
        w.row(app, id0).await.changes["unconfirmed_telemetry_fields"],
        0
    );
    w.decide(&w.o(), app, id0, json!({ "decision": "deny" }))
        .await
        .unwrap();
    // Record one unconfirmed telemetry field via the telemetry field store.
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
    let id1 = w.ask(&agent, app, dep).await;
    assert_eq!(
        w.row(app, id1).await.changes["unconfirmed_telemetry_fields"],
        1
    );
    // Another field comes in, and the agent sends the same call again: still one request.
    w.s.telemetry
        .fields()
        .record_seen(
            w.team.id,
            app,
            &[(FieldKind::LogField, "customer_city".into())],
            crate::now(),
        )
        .await
        .unwrap();
    assert_eq!(w.ask(&agent, app, dep).await, id1);
    // Approving and confirming the field in the same decision lets the publish succeed (the
    // unconfirmed field count is intentionally not in CHANGE_KEYS).
    w.decide(
        &w.o(),
        app,
        id1,
        json!({
            "decision": "approve",
            "telemetry_fields": [{
                "field": "customer_email",
                "kind": "log_field",
                "class": "personal",
            }],
        }),
    )
    .await
    .unwrap();
    // A field that comes in after the decision does not end the approval; it stays unconfirmed.
    w.s.telemetry
        .fields()
        .record_seen(
            w.team.id,
            app,
            &[(FieldKind::LogField, "customer_phone".into())],
            crate::now(),
        )
        .await
        .unwrap();
    w.publish(&agent, app, dep, Some(id1)).await.unwrap();
    // The next request counts the two that nobody confirmed.
    let dep2 = w.preview(&agent, app, site).await;
    let id2 = w.ask(&agent, app, dep2).await;
    assert_eq!(
        w.row(app, id2).await.changes["unconfirmed_telemetry_fields"],
        2
    );
}

/// Pure rules for `apis_changed` and `secret_names` (card APPROVER).
#[test]
fn apis_and_secrets_are_compared() {
    let live = json!({
        "apis": {
            "orders": {
                "visibility": "external",
                "protocol": "http",
                "spec": "o.yaml",
                "scopes": ["orders.write", "orders.read"],
                "audience": ["partners", "users"],
                "granted_by": "approver",
            },
            "internal_only": {
                "visibility": "internal",
                "protocol": "http",
                "spec": "i.yaml",
                "scopes": ["i.read"],
            },
        },
        "secrets": ["ALPHA", "BETA"],
    });
    // Same semantics with different array order and object-form secrets: no change.
    let same = json!({
        "apis": {
            "orders": {
                "visibility": "external",
                "protocol": "http",
                "spec": "o.yaml",
                "scopes": ["orders.read", "orders.write"],
                "audience": ["users", "partners"],
                "granted_by": "approver",
            },
            "internal_only": {
                "visibility": "internal",
                "protocol": "http",
                "spec": "i.yaml",
                "scopes": ["i.read"],
            },
        },
        "secrets": { "BETA": {}, "ALPHA": { "generate": "random-32-bytes" } },
    });
    assert_eq!(apis_changed(&same, Some(&live)), Vec::<Value>::new());
    assert_eq!(secret_names(Some(&same)), secret_names(Some(&live)));
    // Changing audience (default `["users"]`), removing an API, adding a new one.
    let changed = json!({
        "apis": {
            "orders": {
                "visibility": "external",
                "protocol": "http",
                "spec": "o.yaml",
                "scopes": ["orders.read"],
            },
            "billing": {
                "visibility": "internal",
                "protocol": "http",
                "spec": "b.yaml",
                "scopes": ["b.read"],
            },
        },
    });
    let diff = apis_changed(&changed, Some(&live));
    assert_eq!(diff.len(), 3, "{diff:?}");
    assert_eq!(diff[0]["api"], "billing");
    assert_eq!(diff[0]["from"], Value::Null);
    assert_eq!(diff[0]["to"]["audience"], json!([]));
    assert_eq!(diff[0]["to"]["preview_scopes"], json!([]));
    assert_eq!(diff[1]["api"], "internal_only");
    assert_eq!(diff[1]["to"], Value::Null);
    assert_eq!(diff[2]["api"], "orders");
    assert_eq!(diff[2]["to"]["audience"], json!(["users"]));
    assert_eq!(diff[2]["to"]["granted_by"], Value::Null);
    // Missing key in an older request differs from an empty array.
    let old = json!({ "roles_added": [] });
    let with_apis = json!({ "roles_added": [], "apis_changed": [] });
    let with_secrets = json!({ "roles_added": [], "secrets_added": [], "secrets_removed": [] });
    assert!(!same_changes(&old, &with_apis));
    assert!(!same_changes(&old, &with_secrets));
}

/// Card APPROVER: an agent's approval is bound to `apis_changed` (visibility, audience, scopes,
/// `granted_by`, previews, protocol, or an API brought back after live removed it). Uses one folder so only
/// `apis_changed` differs when live changes between decision and use.
#[tokio::test]
async fn a_request_names_offered_apis_and_binds_them() {
    const SPEC: &[u8] = b"openapi: 3.1.0\ninfo:\n  title: Orders\n  version: 1.0.0\npaths: {}\n";
    const FULL: &str = "runtime: static\nroles:\n  approver:\n    description: Can grant\napis:\n  orders:\n    visibility: external\n    protocol: http\n    spec: o.yaml\n    scopes: [orders.read, orders.write]\n    audience: [users, partners]\n    granted_by: approver\n";
    let removed = "runtime: static\nroles:\n  approver:\n    description: Can grant\n";
    let internal = "runtime: static\nroles:\n  approver:\n    description: Can grant\napis:\n  orders:\n    visibility: internal\n    protocol: http\n    spec: o.yaml\n    scopes: [orders.read, orders.write]\n    granted_by: approver\n";
    let narrow_audience = FULL.replace("audience: [users, partners]", "audience: [users]");
    let narrow_scopes = FULL.replace(
        "scopes: [orders.read, orders.write]",
        "scopes: [orders.read]",
    );
    let no_granter = FULL.replace("    granted_by: approver\n", "");
    let preview = format!("{FULL}    preview_scopes: [orders.read]\n");
    // An `events` API is always internal and names its topics (card EVT-A).
    let events = format!(
        "{}    topics:\n      orders.created: {{ scope: orders.read }}\n",
        internal.replace("protocol: http", "protocol: events")
    );
    let full_terms = json!({
        "visibility": "external",
        "protocol": "http",
        "audience": ["partners", "users"],
        "scopes": ["orders.read", "orders.write"],
        "preview_scopes": [],
        "granted_by": "approver",
    });
    // The live version differs in exactly one term; `from` is the full terms with that one.
    let with = |term: &str, value: Value| {
        let mut t = full_terms.clone();
        t[term] = value;
        t
    };
    let mut internal_terms = with("visibility", json!("internal"));
    internal_terms["audience"] = json!([]);
    let mut events_terms = internal_terms.clone();
    events_terms["protocol"] = json!("events");

    for (case_name, live_yaml, expected_from) in [
        ("brought_back", removed.to_owned(), Value::Null),
        ("visibility", internal.to_owned(), internal_terms),
        (
            "audience",
            narrow_audience,
            with("audience", json!(["users"])),
        ),
        (
            "scopes",
            narrow_scopes,
            with("scopes", json!(["orders.read"])),
        ),
        ("granted_by", no_granter, with("granted_by", Value::Null)),
        (
            "preview_scopes",
            preview,
            with("preview_scopes", json!(["orders.read"])),
        ),
        ("protocol", events, events_terms),
    ] {
        let w = world().await;
        w.s.apps.set_events_enabled(true);
        let app = w.app(&format!("Apis {case_name}")).await;
        let folder = w
            .node(w.folder, &format!("apis-{case_name}"), NodeKind::Folder)
            .await;
        let yaml = w.node(folder, "app.yaml", NodeKind::File).await;
        let idx = w.node(folder, "index.html", NodeKind::File).await;
        let spec = w.node(folder, "o.yaml", NodeKind::File).await;
        w.s.transfers
            .put_content(&w.o(), idx, bytes::Bytes::from_static(INDEX), None, None)
            .await
            .unwrap();
        w.s.transfers
            .put_content(&w.o(), spec, bytes::Bytes::from_static(SPEC), None, None)
            .await
            .unwrap();
        w.s.transfers
            .put_content(
                &w.o(),
                yaml,
                bytes::Bytes::from(FULL.as_bytes().to_vec()),
                None,
                None,
            )
            .await
            .unwrap();
        let first = w.preview(&w.o(), app, folder).await;
        w.publish(&w.o(), app, first, None).await.unwrap();
        let agent = w.agent(w.owner).await;
        let dep = w.preview(&agent, app, folder).await;
        let id = w.ask(&agent, app, dep).await;
        assert_eq!(
            w.row(app, id).await.changes["apis_changed"],
            json!([]),
            "{case_name}"
        );
        w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
            .await
            .unwrap();
        // Change only the live manifest in the same folder between decision and use.
        w.s.transfers
            .put_content(
                &w.o(),
                yaml,
                bytes::Bytes::from(live_yaml.into_bytes()),
                None,
                None,
            )
            .await
            .unwrap();
        let other = w.preview(&w.o(), app, folder).await;
        w.publish(&w.o(), app, other, None).await.unwrap();
        let live = w.live(app).await;
        let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
        assert_eq!(
            hint(&e).as_deref(),
            Some("approval_stale"),
            "{case_name}: {e:?}"
        );
        assert_eq!(w.live(app).await, live, "{case_name}");
        // Asking again names the API change against the new live version.
        let id2 = w.ask(&agent, app, dep).await;
        assert_eq!(
            w.row(app, id2).await.changes["apis_changed"],
            json!([{ "api": "orders", "from": expected_from, "to": full_terms }]),
            "{case_name}"
        );
    }
}

/// Card EVT-A: the request does not show topics and event subscriptions, so an agent cannot ask for a
/// publish that adds or changes them. What the live version has already, and what goes away with
/// its API (`apis_changed` shows that), does not stop it.
#[test]
fn an_agent_cannot_publish_events_that_the_request_does_not_show() {
    let api = |topics: Value| {
        json!({ "visibility": "internal", "protocol": "events", "spec": "o.yaml",
            "scopes": ["orders.read", "orders.finance"], "topics": topics })
    };
    let topics = json!({ "orders.created": { "scope": "orders.read" } });
    let with = json!({ "apis": { "orders": api(topics.clone()) } });
    let none = json!({ "runtime": "static" });
    let http = json!({ "apis": { "orders": { "visibility": "internal", "protocol": "http",
        "spec": "o.yaml", "scopes": ["orders.read"] } } });
    let subs = |topic: &str| {
        json!({ "events": { "subscribes": [
        { "binding": "shop", "topic": topic, "path": "/hooks" }] } })
    };
    let refused = |new: &Value, live: Option<&Value>| -> Option<String> {
        let e = refuse_unshown_events(new, live).err()?;
        assert_eq!(e.http_status(), 409);
        assert_eq!(hint(&e).as_deref(), Some("events_need_a_person"));
        let details = e.to_api().details.expect("details");
        Some(details["pointer"].as_str().unwrap().to_owned())
    };
    // Nothing about events, the same as live, or an API that goes away.
    assert_eq!(refused(&none, None), None);
    assert_eq!(refused(&http, Some(&none)), None);
    assert_eq!(refused(&with, Some(&with)), None);
    assert_eq!(refused(&none, Some(&with)), None);
    assert_eq!(refused(&http, Some(&with)), None);
    assert_eq!(refused(&subs("orders.*"), Some(&subs("orders.*"))), None);
    // A new API, another protocol, another topic, a topic that moves to another scope.
    let orders = Some("/apis/orders".to_owned());
    for live in [None, Some(&none), Some(&http)] {
        assert_eq!(refused(&with, live), orders);
    }
    for changed in [
        json!({ "orders.created": { "scope": "orders.finance" } }),
        json!({ "orders.created": { "scope": "orders.read" }, "orders.paid": { "scope": "orders.finance" } }),
        json!({ "orders.paid": { "scope": "orders.read" } }),
    ] {
        let new = json!({ "apis": { "orders": api(changed) } });
        assert_eq!(refused(&new, Some(&with)), orders);
    }
    // A live version from before the list of topics.
    let mut old = with.clone();
    old["apis"]["orders"]
        .as_object_mut()
        .unwrap()
        .remove("topics");
    assert_eq!(refused(&with, Some(&old)), orders);
    // A subscription that is new, changes or ends.
    let events = Some("/events/subscribes".to_owned());
    assert_eq!(refused(&subs("orders.*"), None), events);
    assert_eq!(refused(&subs("orders.*"), Some(&none)), events);
    assert_eq!(
        refused(&subs("orders.*"), Some(&subs("orders.paid"))),
        events
    );
    assert_eq!(refused(&none, Some(&subs("orders.*"))), events);
}

/// Card EVT-A: the refusal stands in the request and in the use. A person publishes the version, and
/// then an agent's publish that leaves the topics as they are works again.
#[tokio::test]
async fn a_publish_with_new_topics_needs_a_person() {
    const PLAIN: &str = "runtime: static\n";
    const EVENTS: &str = "runtime: static\napis:\n  orders:\n    visibility: internal\n    protocol: events\n    spec: o.yaml\n    scopes: [orders.read]\n    topics:\n      orders.created: { scope: orders.read }\n";
    let w = world().await;
    w.s.apps.set_events_enabled(true);
    let app = w.app("Topics").await;
    let folder = w.node(w.folder, "topics-source", NodeKind::Folder).await;
    let yaml = w.node(folder, "app.yaml", NodeKind::File).await;
    let idx = w.node(folder, "index.html", NodeKind::File).await;
    let spec = w.node(folder, "o.yaml", NodeKind::File).await;
    let put = async |node, content: &'static [u8]| {
        w.s.transfers
            .put_content(&w.o(), node, bytes::Bytes::from_static(content), None, None)
            .await
            .unwrap();
    };
    put(idx, INDEX).await;
    put(spec, b"asyncapi: 3.0.0\n").await;
    put(yaml, PLAIN.as_bytes()).await;
    let plain = w.preview(&w.o(), app, folder).await;
    w.publish(&w.o(), app, plain, None).await.unwrap();
    put(yaml, EVENTS.as_bytes()).await;
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, folder).await;
    let live = w.live(app).await;
    let e = w.publish(&agent, app, dep, None).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("events_need_a_person"), "{e:?}");
    assert_eq!(w.live(app).await, live);

    // A person publishes it; the agent can ask for the next version with the same topics.
    w.publish(&w.o(), app, dep, None).await.unwrap();
    let next = w.preview(&agent, app, folder).await;
    let id = w.ask(&agent, app, next).await;
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // Live loses the topics between the decision and the use: they would be new again.
    put(yaml, PLAIN.as_bytes()).await;
    let without = w.preview(&w.o(), app, folder).await;
    w.publish(&w.o(), app, without, None).await.unwrap();
    let live = w.live(app).await;
    let e = w.publish(&agent, app, next, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("events_need_a_person"), "{e:?}");
    assert_eq!(w.live(app).await, live);
}

/// Card EVT-A (Kimi, final review): a server of the release before would publish a stored preview with
/// topics and show nobody the topics. So a server without the switch makes no such preview, also for a
/// person, and publishes none that a later server with the switch made.
#[tokio::test]
async fn no_preview_has_topics_before_the_switch() {
    const EVENTS: &str = "runtime: static\napis:\n  orders:\n    visibility: internal\n    protocol: events\n    spec: o.yaml\n    scopes: [orders.read]\n    topics:\n      orders.created: { scope: orders.read }\n";
    let w = world().await;
    let app = w.app("Switch").await;
    let folder = w.node(w.folder, "switch-source", NodeKind::Folder).await;
    for (name, content) in [
        ("app.yaml", EVENTS.as_bytes()),
        ("index.html", INDEX),
        ("o.yaml", b"asyncapi: 3.0.0\n".as_slice()),
    ] {
        let node = w.node(folder, name, NodeKind::File).await;
        w.s.transfers
            .put_content(&w.o(), node, bytes::Bytes::from_static(content), None, None)
            .await
            .unwrap();
    }
    let agent = w.agent(w.owner).await;
    let request = || CreateDeployment {
        source: SourceRequest {
            kind: "folder".into(),
            node_id: folder,
            version_id: None,
        },
        label: None,
        draft: None,
    };
    for who in [&w.o(), &agent] {
        let e =
            w.s.apps
                .create_deployment(who, app, request())
                .await
                .unwrap_err();
        assert_eq!(hint(&e).as_deref(), Some("runtime_not_ready"), "{e:?}");
    }
    // A later server with the switch makes the preview; this one publishes it for nobody.
    w.s.apps.set_events_enabled(true);
    let dep = w.preview(&agent, app, folder).await;
    w.s.apps.set_events_enabled(false);
    let e = w.publish(&w.o(), app, dep, None).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("runtime_not_ready"), "{e:?}");
    let e = w.publish(&agent, app, dep, None).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("events_need_a_person"), "{e:?}");
    assert_eq!(w.live(app).await, None);
}

/// Card APPROVER: an agent's approval is bound to `secrets_added` (if the live version drops a
/// secret between decision and use, the approved version would bring it back and is stale).
#[tokio::test]
async fn a_request_names_new_secrets_and_binds_them() {
    const WITH_SECRET: &[u8] = b"runtime: static\nsecrets: [STRIPE_KEY]\n";
    let w = world().await;
    let app = w.app("Secrets added").await;
    w.s.apps
        .set_app_secret(
            &w.o(),
            app,
            "STRIPE_KEY",
            crate::apps::secrets::SetSecretInput {
                value: Some(crate::runtime::SecretValue::new("example-value")),
                preview: None,
            },
        )
        .await
        .unwrap();
    let folder = w.node(w.folder, "secrets-added", NodeKind::Folder).await;
    let yaml = w.node(folder, "app.yaml", NodeKind::File).await;
    let idx = w.node(folder, "index.html", NodeKind::File).await;
    w.s.transfers
        .put_content(&w.o(), idx, bytes::Bytes::from_static(INDEX), None, None)
        .await
        .unwrap();
    w.s.transfers
        .put_content(
            &w.o(),
            yaml,
            bytes::Bytes::from_static(WITH_SECRET),
            None,
            None,
        )
        .await
        .unwrap();
    let first = w.preview(&w.o(), app, folder).await;
    w.publish(&w.o(), app, first, None).await.unwrap();
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, folder).await;
    let id = w.ask(&agent, app, dep).await;
    assert_eq!(w.row(app, id).await.changes["secrets_added"], json!([]));
    assert_eq!(w.row(app, id).await.changes["secrets_removed"], json!([]));
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // Live drops STRIPE_KEY between decision and use (same folder, so only `secrets_added` differs).
    w.s.transfers
        .put_content(
            &w.o(),
            yaml,
            bytes::Bytes::from_static(MANIFEST),
            None,
            None,
        )
        .await
        .unwrap();
    let other = w.preview(&w.o(), app, folder).await;
    w.publish(&w.o(), app, other, None).await.unwrap();
    let live = w.live(app).await;
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    assert_eq!(w.live(app).await, live);
    // Asking again names STRIPE_KEY as a new secret.
    let id2 = w.ask(&agent, app, dep).await;
    assert_eq!(
        w.row(app, id2).await.changes["secrets_added"],
        json!(["STRIPE_KEY"])
    );
    assert_eq!(w.row(app, id2).await.changes["secrets_removed"], json!([]));
}

/// Card APPROVER: an agent's approval is bound to `secrets_removed` (if the live version already
/// dropped a secret between decision and use, the approval's changes no longer match).
#[tokio::test]
async fn a_request_names_removed_secrets_and_binds_them() {
    const TWO: &[u8] = b"runtime: static\nsecrets: [OTHER_KEY, STRIPE_KEY]\n";
    const ONE: &[u8] = b"runtime: static\nsecrets: [STRIPE_KEY]\n";
    let w = world().await;
    let app = w.app("Secrets removed").await;
    for name in ["STRIPE_KEY", "OTHER_KEY"] {
        w.s.apps
            .set_app_secret(
                &w.o(),
                app,
                name,
                crate::apps::secrets::SetSecretInput {
                    value: Some(crate::runtime::SecretValue::new("example-value")),
                    preview: None,
                },
            )
            .await
            .unwrap();
    }
    let folder = w.node(w.folder, "secrets-removed", NodeKind::Folder).await;
    let yaml = w.node(folder, "app.yaml", NodeKind::File).await;
    let idx = w.node(folder, "index.html", NodeKind::File).await;
    w.s.transfers
        .put_content(&w.o(), idx, bytes::Bytes::from_static(INDEX), None, None)
        .await
        .unwrap();
    w.s.transfers
        .put_content(&w.o(), yaml, bytes::Bytes::from_static(TWO), None, None)
        .await
        .unwrap();
    let first = w.preview(&w.o(), app, folder).await;
    w.publish(&w.o(), app, first, None).await.unwrap();
    // Preview removes OTHER_KEY.
    w.s.transfers
        .put_content(&w.o(), yaml, bytes::Bytes::from_static(ONE), None, None)
        .await
        .unwrap();
    let agent = w.agent(w.owner).await;
    let dep = w.preview(&agent, app, folder).await;
    let id = w.ask(&agent, app, dep).await;
    assert_eq!(w.row(app, id).await.changes["secrets_added"], json!([]));
    assert_eq!(
        w.row(app, id).await.changes["secrets_removed"],
        json!(["OTHER_KEY"])
    );
    w.decide(&w.o(), app, id, json!({ "decision": "approve" }))
        .await
        .unwrap();
    // Live also removes OTHER_KEY between decision and use.
    let other = w.preview(&w.o(), app, folder).await;
    w.publish(&w.o(), app, other, None).await.unwrap();
    let live = w.live(app).await;
    let e = w.publish(&agent, app, dep, Some(id)).await.unwrap_err();
    assert_eq!(hint(&e).as_deref(), Some("approval_stale"), "{e:?}");
    assert_eq!(w.live(app).await, live);
    let id2 = w.ask(&agent, app, dep).await;
    assert_eq!(w.row(app, id2).await.changes["secrets_removed"], json!([]));
}

mod bound;
