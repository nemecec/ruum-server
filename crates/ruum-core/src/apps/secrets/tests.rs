//! App secrets on the in-memory services (card W-4): the operations, the deploy and publish
//! rules, the values a start gets, the scheduled rotation, and that no answer, journal entry or
//! `Debug` output holds a value.

use super::*;
use crate::actor::PrincipalKind;
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::CreateApp;
use crate::apps::deployments::{CreateDeployment, PublishDeployment, Published, SourceRequest};
use crate::apps::store::DeploymentState;
use crate::identity::VerifiedLogin;
use crate::journal::EventType;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::runtime::EnvValue;
use crate::telemetry::secrets::SecretMatcher;
use crate::tenants::{MemberRole, Tenant};
use crate::{Services, UserId};
use std::time::Duration;
use uuid::Uuid;

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    member: UserId,
    viewer: UserId,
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
    let viewer = s
        .identity
        .upsert_from_login(&login("viewer"))
        .await
        .unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Garden Club".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
    for (who, role) in [(&member, MemberRole::Member), (&viewer, MemberRole::Member)] {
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
    World {
        s,
        team,
        owner: owner.id,
        member: member.id,
        viewer: viewer.id,
        folder,
    }
}

const INDEX: &[u8] = b"<!doctype html><title>x</title>";

impl World {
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

    async fn site(&self, manifest: &str) -> NodeId {
        let c = self.m();
        let folder = self
            .s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: self.folder,
                    name: format!("site {}", Uuid::now_v7().simple()),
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
        for (name, data) in [("app.yaml", manifest.as_bytes()), ("index.html", INDEX)] {
            let node = self
                .s
                .nodes
                .create(
                    &c,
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
            self.s
                .transfers
                .put_content(&c, node, bytes::Bytes::copy_from_slice(data), None, None)
                .await
                .unwrap();
        }
        folder
    }

    async fn deploy(&self, app: NodeId, manifest: &str) -> Result<Uuid> {
        self.deploy_as(&self.m(), app, manifest).await
    }

    async fn deploy_as(&self, c: &Context, app: NodeId, manifest: &str) -> Result<Uuid> {
        let folder = self.site(manifest).await;
        let d = self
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
            .await?;
        for _ in 0..200 {
            let got = self
                .s
                .apps
                .get_deployment(&self.m(), app, d.id, Duration::from_millis(200))
                .await
                .unwrap();
            if !got.state.is_moving() {
                return Ok(d.id);
            }
        }
        panic!("deployment did not settle");
    }

    async fn publish(&self, c: &Context, app: NodeId, dep: Uuid) -> Result<Published> {
        self.s
            .apps
            .publish_deployment(
                c,
                app,
                dep,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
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
                actor: crate::actor::PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(self.member),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        }
    }

    async fn set(&self, c: &Context, app: NodeId, name: &str, body: Value) -> Result<()> {
        let input = SetSecretInput::parse(body)?;
        self.s.apps.set_app_secret(c, app, name, input).await
    }

    async fn start_env(
        &self,
        app: NodeId,
        manifest: &str,
        env: crate::runtime::Environment,
    ) -> StartSecrets {
        let m = crate::apps::deployments::yaml::parse(manifest).unwrap();
        self.s
            .apps
            .secret_env_for_start(self.team.id, app, &m, env)
            .await
            .unwrap()
    }

    async fn secret_entries(&self, app: NodeId) -> Vec<crate::journal::JournalEntry> {
        self.s
            .journal
            .node_entries(
                &self.o(),
                app,
                i64::MAX,
                &[EventType::AppSecretChanged],
                100,
            )
            .await
            .unwrap()
    }
}

fn env_value<'a>(s: &'a StartSecrets, name: &str) -> Option<&'a str> {
    s.env
        .iter()
        .find(|e| e.name == name)
        .map(|e| match &e.value {
            EnvValue::Secret(v) => v.expose(),
            EnvValue::Plain(_) => panic!("a secret went in as a plain value"),
        })
}

fn code(e: &Error) -> (u16, Option<String>) {
    let api = e.to_api();
    (e.http_status(), api.hint)
}

/// Every text an answer, entry or `Debug` could carry, checked for the values.
fn assert_no_value(texts: &[String], values: &[&str]) {
    for t in texts {
        for v in values {
            assert!(!t.contains(v), "a value leaked into an output");
        }
    }
}

#[test]
fn manifests_declare_secrets_in_both_forms() {
    let m = serde_json::json!({ "secrets": ["B_KEY", "A_KEY"] });
    let d = declared(&m);
    assert_eq!(
        d.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
        ["A_KEY", "B_KEY"]
    );
    assert!(d.iter().all(|d| d.kind == SecretKind::Entered));
    let m = serde_json::json!({ "secrets": {
        "SESSION_KEY": { "generate": "random-32-bytes", "rotate": "30d", "overlap": "2d" },
        "STRIPE_KEY": { "entered": true, "description": "the live key" },
    }});
    let d = declared(&m);
    assert_eq!(d[0].kind, SecretKind::Generated);
    assert_eq!(d[0].rotate_days, Some(30));
    assert_eq!(d[0].overlap_hours, Some(48));
    assert_eq!(d[1], Declared::entered("STRIPE_KEY"));
    assert!(declared(&serde_json::json!({})).is_empty());
    assert!(
        valid_name("STRIPE_KEY") && !valid_name(&format!("RUUM_{}", "X")) && !valid_name("PORT")
    );
    assert!(!valid_name("lower") && !valid_name(""));
}

/// The body is read by hand: no error message quotes a value, also a value of the wrong type
/// or a field name that is not part of the request.
#[test]
fn errors_of_the_body_never_quote_it() {
    let probe = "fixture-probe-value-aaaa";
    for body in [
        serde_json::json!({ "value": 4815162342u64 }),
        serde_json::json!({ "value": [probe] }),
        serde_json::json!({ "value": { "x": probe } }),
        serde_json::json!({ "value": "" }),
        serde_json::json!({ "value": format!("{probe}\0") }),
        serde_json::json!({ "value": probe, "preview": probe }),
        serde_json::json!({ "value": probe, probe: 1 }),
        serde_json::json!({ "value": "x".repeat(MAX_VALUE_CHARS + 1) }),
        serde_json::json!([probe]),
        serde_json::json!({}),
    ] {
        let e = SetSecretInput::parse(body).err().expect("refused");
        let text = format!(
            "{:?} {}",
            e.to_api(),
            serde_json::to_string(&e.to_api()).unwrap()
        );
        assert_no_value(&[text], &[probe, "4815162342", &"x".repeat(100)]);
        assert_eq!(e.http_status(), 422);
    }
    let ok = SetSecretInput::parse(serde_json::json!({ "value": probe, "preview": true })).unwrap();
    assert_eq!(ok.value.as_ref().map(SecretValue::expose), Some(probe));
    assert_eq!(ok.preview, Some(true));
}

/// A sealed value opens only with its tenant, app, name and environment.
#[tokio::test]
async fn a_sealed_value_opens_only_where_it_was_sealed() {
    let w = world().await;
    let app = w.app("Sealed").await;
    let other = w.app("Other").await;
    let secrets = w.s.apps.secrets().unwrap();
    let sealer = secrets.sealer(w.team.id, app).await.unwrap();
    let sealed = sealer
        .seal("STRIPE_KEY", Environment::Live, 1, "sk_test_1")
        .unwrap();
    assert!(!sealed.windows(9).any(|x| x == b"sk_test_1"));
    let v = |name: &str, env| SealedValue {
        name: name.into(),
        environment: env,
        version: 1,
        sealed: sealed.clone(),
        expires_at: None,
    };
    assert_eq!(
        sealer
            .open(&v("STRIPE_KEY", Environment::Live))
            .unwrap()
            .expose(),
        "sk_test_1"
    );
    assert!(sealer.open(&v("OTHER_KEY", Environment::Live)).is_err());
    assert!(sealer.open(&v("STRIPE_KEY", Environment::Preview)).is_err());
    // Another version (a value moved between the current and the previous row) does not open.
    let mut moved = v("STRIPE_KEY", Environment::Live);
    moved.version = 2;
    assert!(sealer.open(&moved).is_err());
    let theirs = secrets.sealer(w.team.id, other).await.unwrap();
    assert!(theirs.open(&v("STRIPE_KEY", Environment::Live)).is_err());
    let other_tenant = secrets.sealer(TenantId::new(), app).await.unwrap();
    assert!(
        other_tenant
            .open(&v("STRIPE_KEY", Environment::Live))
            .is_err()
    );
    // The debug forms of a sealed value and a change hold no bytes of it.
    let dbg = format!(
        "{:?} {:?}",
        v("STRIPE_KEY", Environment::Live),
        Change::Value {
            environment: Environment::Live,
            sealed: sealed.clone(),
            version: 1,
            previous_until: None,
            rotated: false,
            next_rotation_at: None
        }
    );
    assert!(!dbg.contains(&format!("{:?}", &sealed[..4])));
}

/// A person enters a value before the first deploy; the list shows the name and the state, the
/// journal entry the name and the action; nothing holds the value. Agents, viewers below manage
/// and share links cannot set it; an agent lists names.
#[tokio::test]
async fn an_entered_value_is_write_only() {
    let w = world().await;
    let app = w.app("Paid").await;
    let value = format!("sk_test_{}", Uuid::now_v7().simple());
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": value }),
    )
    .await
    .unwrap();
    let list = w.s.apps.list_app_secrets(&w.m(), app).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "STRIPE_KEY");
    assert_eq!(list[0].kind, SecretKind::Entered);
    assert!(list[0].set && !list[0].preview);
    assert_eq!(
        list[0].set_by.map(|a| a.actor.kind),
        Some(PrincipalKind::User)
    );
    let entries = w.secret_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].data,
        serde_json::json!({ "name": "STRIPE_KEY", "kind": "entered", "action": "entered" })
    );
    let texts = vec![
        serde_json::to_string(&list).unwrap(),
        format!("{list:?}"),
        serde_json::to_string(&entries).unwrap(),
        format!(
            "{:?}",
            w.s.apps
                .secrets()
                .unwrap()
                .store
                .values(w.team.id, app)
                .await
                .unwrap()
        ),
    ];
    assert_no_value(&texts, &[&value]);
    // An agent lists names (edit) but never sets a value, even with manage.
    let agent = w.agent(Role::Manage).await;
    assert_eq!(
        w.s.apps.list_app_secrets(&agent, app).await.unwrap().len(),
        1
    );
    let e = w
        .set(
            &agent,
            app,
            "STRIPE_KEY",
            serde_json::json!({ "value": "x" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    let e =
        w.s.apps
            .delete_app_secret(&agent, app, "STRIPE_KEY")
            .await
            .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::UserRequired);
    // A name outside the rule is not found.
    let e = w
        .set(&w.m(), app, "lower", serde_json::json!({ "value": "x" }))
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 404);
    // Another tenant does not find the app.
    let other = ctx(TenantId::new(), w.owner);
    assert!(w.s.apps.list_app_secrets(&other, app).await.is_err());
    let _ = w.viewer;
}

/// A static app with an entered secret: the preview deploys without a value; the publish needs
/// it (`secret_missing`, also before an agent's approval), and works once it is set.
#[tokio::test]
async fn a_publish_needs_every_entered_value() {
    let w = world().await;
    let app = w.app("Shop").await;
    let p = w
        .deploy(app, "runtime: static\nsecrets: [STRIPE_KEY]\n")
        .await
        .unwrap();
    let e = w.publish(&w.m(), app, p).await.unwrap_err();
    assert_eq!(code(&e), (409, Some("secret_missing".into())));
    assert_eq!(e.to_api().details.unwrap()["secret"], "STRIPE_KEY");
    let agent = w.agent(Role::Edit).await;
    let e = w.publish(&agent, app, p).await.unwrap_err();
    assert_eq!(code(&e), (409, Some("secret_missing".into())));
    // Listed from the open preview, without a value.
    let list = w.s.apps.list_app_secrets(&w.m(), app).await.unwrap();
    assert_eq!(list.len(), 1);
    assert!(!list[0].set);
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_ok" }),
    )
    .await
    .unwrap();
    assert!(matches!(
        w.publish(&w.m(), app, p).await.unwrap(),
        Published::Live(_)
    ));
}

/// Generated secrets: a preview gets its own value, the publish makes the live value, a
/// rotation makes a new one and keeps the old one as a previous value (redacted, and given as
/// `RUUM_SECRET_<NAME>_PREVIOUS` while the overlap runs). A generated secret cannot be set, an
/// entered one cannot be rotated.
#[tokio::test]
async fn generated_values_are_made_rotated_and_kept_apart() {
    let w = world().await;
    let app = w.app("Sessions").await;
    let manifest = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-32-bytes\n    overlap: 24h\n  STRIPE_KEY:\n    entered: true\n";
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_live" }),
    )
    .await
    .unwrap();
    let p = w.deploy(app, manifest).await.unwrap();
    let preview = w
        .start_env(app, manifest, crate::runtime::Environment::Preview)
        .await;
    let pv = env_value(&preview, "SESSION_KEY").unwrap().to_owned();
    assert_eq!(pv.len(), 64);
    assert_eq!(
        env_value(&preview, "STRIPE_KEY"),
        None,
        "no entered value without the preview flag"
    );
    w.publish(&w.m(), app, p).await.unwrap();
    let live = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    let lv = env_value(&live, "SESSION_KEY").unwrap().to_owned();
    assert_ne!(lv, pv, "a preview never gets the live generated value");
    assert_eq!(env_value(&live, "STRIPE_KEY"), Some("sk_test_live"));
    assert!(live.previous.is_empty());
    // The same values at the next start.
    let again = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert_eq!(env_value(&again, "SESSION_KEY"), Some(lv.as_str()));
    // A rotation.
    let view =
        w.s.apps
            .rotate_app_secret(&w.m(), app, "SESSION_KEY")
            .await
            .unwrap();
    assert!(view.set && view.rotated_at.is_some());
    assert_no_value(&[serde_json::to_string(&view).unwrap()], &[&lv]);
    let rotated = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    let nv = env_value(&rotated, "SESSION_KEY").unwrap().to_owned();
    assert_ne!(nv, lv);
    assert_eq!(
        env_value(&rotated, &format!("RUUM_SECRET_{}_PREVIOUS", "SESSION_KEY")),
        Some(lv.as_str())
    );
    // The preview keeps its own value.
    let preview = w
        .start_env(app, manifest, crate::runtime::Environment::Preview)
        .await;
    assert_eq!(env_value(&preview, "SESSION_KEY"), Some(pv.as_str()));
    // A new entered value: the old one is only redacted.
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_new" }),
    )
    .await
    .unwrap();
    let live = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert_eq!(env_value(&live, "STRIPE_KEY"), Some("sk_test_new"));
    assert!(live.previous.iter().any(|v| v.expose() == "sk_test_live"));
    assert!(
        live.env
            .iter()
            .all(|e| matches!(e.value, EnvValue::Secret(_)))
    );
    // Wrong kinds.
    let e = w
        .set(
            &w.m(),
            app,
            "SESSION_KEY",
            serde_json::json!({ "value": "x" }),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), (409, Some("rotateAppSecret".into())));
    let e =
        w.s.apps
            .rotate_app_secret(&w.m(), app, "STRIPE_KEY")
            .await
            .unwrap_err();
    assert_eq!(code(&e), (409, Some("setAppSecret".into())));
    // An agent with manage may rotate; one with edit may not.
    assert!(
        w.s.apps
            .rotate_app_secret(&w.agent(Role::Manage).await, app, "SESSION_KEY")
            .await
            .is_ok()
    );
    let e =
        w.s.apps
            .rotate_app_secret(&w.agent(Role::Edit).await, app, "SESSION_KEY")
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 403);
    // The journal names actions only.
    let actions: Vec<String> = w
        .secret_entries(app)
        .await
        .iter()
        .map(|e| e.data["action"].as_str().unwrap().to_owned())
        .collect();
    assert!(actions.contains(&"generated".to_owned()) && actions.contains(&"rotated".to_owned()));
    let all = serde_json::to_string(&w.secret_entries(app).await).unwrap();
    assert_no_value(&[all], &[&lv, &nv, &pv, "sk_test_live", "sk_test_new"]);
}

/// The preview flag: an entered value reaches a preview only when a user turned it on.
#[tokio::test]
async fn the_preview_flag_decides_whether_a_preview_gets_an_entered_value() {
    let w = world().await;
    let app = w.app("Flags").await;
    let manifest = "runtime: static\nsecrets: [STRIPE_KEY]\n";
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_p" }),
    )
    .await
    .unwrap();
    let preview = w
        .start_env(app, manifest, crate::runtime::Environment::Preview)
        .await;
    assert!(preview.env.is_empty() && preview.previous.is_empty());
    let before = w.s.apps.secrets_revision(w.team.id, app).await.unwrap();
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "preview": true }),
    )
    .await
    .unwrap();
    assert!(w.s.apps.secrets_revision(w.team.id, app).await.unwrap() > before);
    // The same flag again changes nothing and writes no entry.
    let rev = w.s.apps.secrets_revision(w.team.id, app).await.unwrap();
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "preview": true }),
    )
    .await
    .unwrap();
    assert_eq!(
        w.s.apps.secrets_revision(w.team.id, app).await.unwrap(),
        rev
    );
    assert_eq!(
        w.secret_entries(app)
            .await
            .iter()
            .filter(|e| e.data["action"] == "preview_changed")
            .count(),
        1
    );
    let preview = w
        .start_env(app, manifest, crate::runtime::Environment::Preview)
        .await;
    assert_eq!(env_value(&preview, "STRIPE_KEY"), Some("sk_test_p"));
    let entries = w.secret_entries(app).await;
    assert_eq!(entries[0].data["action"], "preview_changed");
    assert_eq!(entries[0].data["preview"], true);
    // Turned off again.
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "preview": false }),
    )
    .await
    .unwrap();
    let preview = w
        .start_env(app, manifest, crate::runtime::Environment::Preview)
        .await;
    assert!(preview.env.is_empty());
}

/// Deleting a secret deletes every value; the live start then has none; the next publish needs
/// a value again. A declared name without a row answers ok; an unknown one is `404`.
#[tokio::test]
async fn deleting_a_secret_deletes_its_values() {
    let w = world().await;
    let app = w.app("Delete").await;
    let manifest = "runtime: static\nsecrets: [STRIPE_KEY]\n";
    let p = w.deploy(app, manifest).await.unwrap();
    w.s.apps
        .delete_app_secret(&w.m(), app, "STRIPE_KEY")
        .await
        .unwrap();
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_d" }),
    )
    .await
    .unwrap();
    w.publish(&w.m(), app, p).await.unwrap();
    w.s.apps
        .delete_app_secret(&w.m(), app, "STRIPE_KEY")
        .await
        .unwrap();
    let live = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert!(live.env.is_empty() && live.previous.is_empty());
    assert!(
        w.s.apps
            .secrets()
            .unwrap()
            .store
            .values(w.team.id, app)
            .await
            .unwrap()
            .is_empty()
    );
    let list = w.s.apps.list_app_secrets(&w.m(), app).await.unwrap();
    assert!(!list[0].set);
    assert_eq!(w.secret_entries(app).await[0].data["action"], "removed");
    let e =
        w.s.apps
            .delete_app_secret(&w.m(), app, "NEVER_SEEN")
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 404);
}

/// A manifest that declares a stored secret with another kind is refused before the answer;
/// a key pair generator is not built.
#[tokio::test]
async fn deploy_refusals_of_secrets() {
    let w = world().await;
    let app = w.app("Kinds").await;
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_k" }),
    )
    .await
    .unwrap();
    let e = w
        .deploy(
            app,
            "runtime: static\nsecrets:\n  STRIPE_KEY:\n    generate: random-16-bytes\n",
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), (409, Some("deleteAppSecret".into())));
    let e = w
        .deploy(
            app,
            "runtime: static\nsecrets:\n  SIGNING_KEY:\n    generate: ed25519-keypair\n",
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), (409, Some("secrets_not_ready".into())));
}

/// A due rotation runs with the app as the actor; a secret that is not due stays.
#[tokio::test]
async fn due_rotations_run_with_the_app_as_actor() {
    let w = world().await;
    let app = w.app("Rotate").await;
    let manifest = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 30d\n";
    let p = w.deploy(app, manifest).await.unwrap();
    w.publish(&w.m(), app, p).await.unwrap();
    assert_eq!(
        w.s.apps.rotate_due_secrets().await.unwrap(),
        0,
        "not due yet"
    );
    let first = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    let first = env_value(&first, "SESSION_KEY").unwrap().to_owned();
    // Make it due: a live value whose next rotation has passed.
    let secrets = w.s.apps.secrets().unwrap();
    let rows = secrets.store.rows(w.team.id, app).await.unwrap();
    let d = Declared {
        name: "SESSION_KEY".into(),
        kind: SecretKind::Generated,
        generator: Some("random-16-bytes".into()),
        rotate_days: Some(30),
        overlap_hours: None,
    };
    let sealer = secrets.sealer(w.team.id, app).await.unwrap();
    secrets
        .store
        .write(
            &w.m(),
            app,
            Write {
                declared: d,
                change: Change::Value {
                    environment: Environment::Live,
                    version: 3,
                    sealed: sealer
                        .seal("SESSION_KEY", Environment::Live, 3, &first)
                        .unwrap(),
                    previous_until: None,
                    rotated: false,
                    next_rotation_at: Some(crate::now() - time::Duration::seconds(1)),
                },
                event: None,
                also_preview: None,
                if_due: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(w.s.apps.rotate_due_secrets().await.unwrap(), 1);
    let entry = &w.secret_entries(app).await[0];
    assert_eq!(entry.data["action"], "rotated");
    assert_eq!(entry.actor.actor.kind, PrincipalKind::App);
    assert_eq!(entry.actor.actor.id.0, app.0);
    let after = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert_ne!(env_value(&after, "SESSION_KEY"), Some(first.as_str()));
    let row = &secrets.store.rows(w.team.id, app).await.unwrap()[0];
    assert!(row.next_rotation_at.unwrap() > crate::now() + time::Duration::days(29));
    assert_eq!(w.s.apps.rotate_due_secrets().await.unwrap(), 0);
}

/// A database writer who swaps the sealed bytes of the current and the previous value does not
/// undo a rotation: neither opens under the other's version, and a start fails closed.
#[tokio::test]
async fn swapped_current_and_previous_values_do_not_start() {
    let w = world().await;
    let app = w.app("Swap").await;
    let manifest = "runtime: static\nsecrets: [STRIPE_KEY]\n";
    for v in ["sk_test_one", "sk_test_two"] {
        w.set(&w.m(), app, "STRIPE_KEY", serde_json::json!({ "value": v }))
            .await
            .unwrap();
    }
    let secrets = w.s.apps.secrets().unwrap();
    let values = secrets.store.values(w.team.id, app).await.unwrap();
    assert_eq!(values.len(), 2);
    let sealer = secrets.sealer(w.team.id, app).await.unwrap();
    let (cur, prev) = if values[0].expires_at.is_none() {
        (&values[0], &values[1])
    } else {
        (&values[1], &values[0])
    };
    let mut swapped = cur.clone();
    swapped.sealed = prev.sealed.clone();
    assert!(sealer.open(&swapped).is_err());
    let mut swapped = prev.clone();
    swapped.sealed = cur.sealed.clone();
    assert!(sealer.open(&swapped).is_err());
    // The honest rows start.
    let live = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert_eq!(env_value(&live, "STRIPE_KEY"), Some("sk_test_two"));
}

/// After a deletion, a new value never reuses a version, so an old sealed value copied back
/// under a reused version does not open (Kimi re-check of W-4).
#[tokio::test]
async fn versions_are_never_reused_after_a_deletion() {
    let w = world().await;
    let app = w.app("Replay").await;
    let manifest = "runtime: static\nsecrets: [STRIPE_KEY]\n";
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_old" }),
    )
    .await
    .unwrap();
    let secrets = w.s.apps.secrets().unwrap();
    let old = secrets
        .store
        .values(w.team.id, app)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(old.version, 1);
    w.s.apps
        .delete_app_secret(&w.m(), app, "STRIPE_KEY")
        .await
        .unwrap();
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_new" }),
    )
    .await
    .unwrap();
    let new = secrets
        .store
        .values(w.team.id, app)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(new.version, 2, "the deleted version is not used again");
    let sealer = secrets.sealer(w.team.id, app).await.unwrap();
    let mut replayed = new.clone();
    replayed.sealed = old.sealed.clone();
    assert!(sealer.open(&replayed).is_err());
    let live = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert_eq!(env_value(&live, "STRIPE_KEY"), Some("sk_test_new"));
}

/// Several writes of one generated secret at the same time keep one current value: every
/// start reads the same value (Kimi review of W-4, finding 5).
#[tokio::test]
async fn concurrent_generation_keeps_one_value() {
    let w = world().await;
    let app = w.app("Race").await;
    let manifest = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    let m = crate::apps::deployments::yaml::parse(manifest).unwrap();
    let starts = (0..8).map(|_| {
        let apps = w.s.apps.clone();
        let (t, m) = (w.team.id, m.clone());
        tokio::spawn(async move {
            apps.secret_env_for_start(t, app, &m, crate::runtime::Environment::Live)
                .await
                .unwrap()
        })
    });
    let mut seen = std::collections::BTreeSet::new();
    for s in futures::future::join_all(starts).await {
        let s = s.unwrap();
        seen.insert(env_value(&s, "SESSION_KEY").unwrap().to_owned());
    }
    let now = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    let current = env_value(&now, "SESSION_KEY").unwrap().to_owned();
    // Every start that finished saw a value that is current or kept as the previous one.
    let values =
        w.s.apps
            .secrets()
            .unwrap()
            .store
            .values(w.team.id, app)
            .await
            .unwrap();
    assert_eq!(values.iter().filter(|v| v.expires_at.is_none()).count(), 1);
    assert!(seen.contains(&current));
}

/// The secret values join a node22 spec as secret entries (a plain `env` entry of the same
/// name gives way), add no route, and the previous values go to the redaction list.
#[test]
fn secrets_join_a_spec_without_a_route() {
    use crate::apps::deployments::node22;
    let m = serde_json::json!({
        "runtime": "node22", "start": "node s.js", "env": { "STRIPE_KEY": "plain", "MODE": "x" }
    });
    let identity = crate::runtime::WorkloadIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: Uuid::now_v7(),
        environment: crate::runtime::Environment::Live,
    };
    let spec = node22::workload_spec(
        identity,
        &m,
        Some(&format!("sha256:{}", "a".repeat(64))),
        &crate::apps::plan::AppPlanLimits::of(crate::tenants::Plan::Team),
        &node22::Node22Settings::default(),
        SecretValue::new("token"),
        Vec::new(),
    )
    .unwrap();
    let routes = spec.routes.clone();
    let spec = node22::with_secrets(
        spec,
        StartSecrets {
            env: vec![EnvVar::secret(
                "STRIPE_KEY",
                SecretValue::new("sk_test_spec"),
            )],
            previous: vec![SecretValue::new("sk_test_old")],
        },
    );
    assert_eq!(spec.routes, routes);
    let stripe: Vec<_> = spec.env.iter().filter(|e| e.name == "STRIPE_KEY").collect();
    assert_eq!(stripe.len(), 1);
    assert!(matches!(stripe[0].value, EnvValue::Secret(_)));
    let redacted = spec.redacted_values();
    assert!(redacted.contains(&"sk_test_spec") && redacted.contains(&"sk_test_old"));
    assert!(!format!("{spec:?}").contains("sk_test_spec"));
}

/// The purge of an app deletes its secrets.
#[tokio::test]
async fn a_purge_deletes_the_secrets() {
    let w = world().await;
    let app = w.app("Purged").await;
    w.set(
        &w.m(),
        app,
        "STRIPE_KEY",
        serde_json::json!({ "value": "sk_test_g" }),
    )
    .await
    .unwrap();
    let hook = SecretPurge(w.s.apps.secrets().unwrap());
    use crate::apps::provider::PurgeHook;
    hook.app_purged(w.team.id, app).await.unwrap();
    let s = w.s.apps.secrets().unwrap();
    assert!(s.store.rows(w.team.id, app).await.unwrap().is_empty());
    assert!(s.store.values(w.team.id, app).await.unwrap().is_empty());
}

/// Review of W-4, finding 2: an agent's preview that declares a name as generated before a
/// person enters its value is no dead end. setAppSecret says how to clear it, deleteAppSecret
/// clears it, and the person then enters the value and publishes; the version counter goes on.
#[tokio::test]
async fn a_name_an_agent_claimed_as_generated_is_cleared_by_delete() {
    let w = world().await;
    let app = w.app("Claim").await;
    let agent = w.agent(Role::Edit).await;
    w.deploy_as(
        &agent,
        app,
        "runtime: static\nsecrets:\n  STRIPE_KEY:\n    generate: random-16-bytes\n",
    )
    .await
    .unwrap();
    let secrets = w.s.apps.secrets().unwrap();
    let rows = secrets.store.rows(w.team.id, app).await.unwrap();
    assert_eq!(
        rows[0].kind,
        SecretKind::Generated,
        "the agent's preview made the row"
    );
    let body = serde_json::json!({ "value": "sk_test_claimed" });
    let e = w
        .set(&w.m(), app, "STRIPE_KEY", body.clone())
        .await
        .unwrap_err();
    assert_eq!(code(&e), (409, Some("deleteAppSecret".into())));
    // The person's live manifest names it as entered: refused while the generated value is
    // stored, with the same hint.
    let manifest = "runtime: static\nsecrets: [STRIPE_KEY]\n";
    let e = w.deploy(app, manifest).await.unwrap_err();
    assert_eq!(code(&e), (409, Some("deleteAppSecret".into())));
    w.s.apps
        .delete_app_secret(&w.m(), app, "STRIPE_KEY")
        .await
        .unwrap();
    // Without a value the stored kind no longer blocks the deploy; the publish waits for the
    // value.
    let p = w.deploy(app, manifest).await.unwrap();
    let e = w.publish(&w.m(), app, p).await.unwrap_err();
    assert_eq!(code(&e), (409, Some("secret_missing".into())));
    w.set(&w.m(), app, "STRIPE_KEY", body).await.unwrap();
    let row = secrets.store.rows(w.team.id, app).await.unwrap().remove(0);
    assert_eq!(row.kind, SecretKind::Entered);
    assert_eq!(
        row.version,
        Some(2),
        "the preview value's version is not used again"
    );
    assert!(matches!(
        w.publish(&w.m(), app, p).await.unwrap(),
        Published::Live(_)
    ));
    let live = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    assert_eq!(env_value(&live, "STRIPE_KEY"), Some("sk_test_claimed"));
    // The agent's old preview no longer claims it back: its start skips the entered secret.
    let preview = w
        .start_env(
            app,
            "runtime: static\nsecrets:\n  STRIPE_KEY:\n    generate: random-16-bytes\n",
            crate::runtime::Environment::Preview,
        )
        .await;
    assert!(preview.env.is_empty());
    assert_eq!(
        secrets.store.rows(w.team.id, app).await.unwrap()[0].kind,
        SecretKind::Entered
    );
}

/// Review of W-4, finding 3: a publish applies `rotate` and the generator to a generated
/// secret that already has a live value. A new generator is recorded for the next rotation;
/// the publish keeps the value (second review of W-4, A).
#[tokio::test]
async fn a_publish_applies_rotate_and_generator_changes() {
    let w = world().await;
    let app = w.app("Schedule").await;
    let secrets = w.s.apps.secrets().unwrap();
    let plain = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    go(&w, app, plain).await;
    let first = only_row(&secrets, w.team.id, app).await;
    assert_eq!(first.next_rotation_at, None);
    let value = |s: &StartSecrets| env_value(s, "SESSION_KEY").unwrap().to_owned();
    let v1 = value(
        &w.start_env(app, plain, crate::runtime::Environment::Live)
            .await,
    );
    // `rotate` added: scheduled from the last generation, same value.
    let monthly = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 30d\n";
    go(&w, app, monthly).await;
    let r = only_row(&secrets, w.team.id, app).await;
    let base = r.set_at.unwrap();
    assert_eq!(r.rotate_days, Some(30));
    assert_eq!(r.next_rotation_at, Some(base + time::Duration::days(30)));
    assert_eq!(r.version, first.version, "no new value");
    // The same `rotate` again keeps the date.
    go(&w, app, monthly).await;
    assert_eq!(
        only_row(&secrets, w.team.id, app).await.next_rotation_at,
        r.next_rotation_at
    );
    // A shorter `rotate` moves it.
    let weekly = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 7d\n";
    go(&w, app, weekly).await;
    assert_eq!(
        only_row(&secrets, w.team.id, app).await.next_rotation_at,
        Some(base + time::Duration::days(7))
    );
    // `rotate` removed: no schedule.
    go(&w, app, plain).await;
    let r = only_row(&secrets, w.team.id, app).await;
    assert_eq!((r.rotate_days, r.next_rotation_at), (None, None));
    assert_eq!(
        value(
            &w.start_env(app, plain, crate::runtime::Environment::Live)
                .await
        ),
        v1
    );
    // A new generator: recorded at the publish, the value stays; the next rotation makes a
    // value of the new length.
    let before = only_row(&secrets, w.team.id, app).await;
    let revision = secrets.store.revision(w.team.id, app).await.unwrap();
    let longer = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-64-bytes\n";
    go(&w, app, longer).await;
    let r = only_row(&secrets, w.team.id, app).await;
    assert_eq!(r.generator.as_deref(), Some("random-64-bytes"));
    assert_eq!(r.version, before.version, "no new value at the publish");
    assert_eq!(
        secrets.store.revision(w.team.id, app).await.unwrap(),
        revision,
        "no restart of the live instances"
    );
    assert_eq!(
        value(
            &w.start_env(app, longer, crate::runtime::Environment::Live)
                .await
        ),
        v1
    );
    w.s.apps
        .rotate_app_secret(&w.m(), app, "SESSION_KEY")
        .await
        .unwrap();
    let v2 = value(
        &w.start_env(app, longer, crate::runtime::Environment::Live)
            .await,
    );
    assert_eq!(v2.len(), 128);
    assert_ne!(v2, v1);
}

/// Fails every live change: a publish that fails after its secrets were checked.
struct RefuseRelease;

#[async_trait]
impl crate::apps::deployments::LiveReleaseHook for RefuseRelease {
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

/// Second review of W-4, A: a publish that changes the generator and `rotate` of a generated
/// secret and then fails leaves the live value, its version, its options and the app's secret
/// revision as they were.
#[tokio::test]
async fn a_failed_publish_changes_no_secret() {
    let w = world().await;
    let app = w.app("Failed").await;
    let secrets = w.s.apps.secrets().unwrap();
    let plain = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    go(&w, app, plain).await;
    let live = |m: &'static str| {
        let w = &w;
        async move {
            let s = w.start_env(app, m, crate::runtime::Environment::Live).await;
            env_value(&s, "SESSION_KEY").unwrap().to_owned()
        }
    };
    let v1 = live(plain).await;
    let before = only_row(&secrets, w.team.id, app).await;
    let revision = secrets.store.revision(w.team.id, app).await.unwrap();
    let changed = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-64-bytes\n    rotate: 30d\n    overlap: 24h\n";
    let p = w.deploy(app, changed).await.unwrap();
    w.s.apps.add_live_hook(Arc::new(RefuseRelease));
    assert!(w.publish(&w.m(), app, p).await.is_err());
    let after = only_row(&secrets, w.team.id, app).await;
    assert_eq!(after.version, before.version, "no new live value");
    assert_eq!(after.max_version, before.max_version);
    assert_eq!(
        (
            after.generator.as_deref(),
            after.rotate_days,
            after.overlap_hours,
            after.next_rotation_at
        ),
        (Some("random-16-bytes"), None, None, None),
        "the options of the failed manifest are not applied"
    );
    assert_eq!(
        secrets.store.revision(w.team.id, app).await.unwrap(),
        revision
    );
    assert_eq!(live(plain).await, v1);
}

/// Kimi re-check r1 of W-4, finding 2: a live value that a publish makes before the switch (it
/// was missing) follows the release that is live now, so a publish that then fails leaves the
/// live release with a value of its own generator.
#[tokio::test]
async fn a_failed_publish_makes_a_missing_value_for_the_live_release() {
    let w = world().await;
    let app = w.app("Missing").await;
    let secrets = w.s.apps.secrets().unwrap();
    let plain = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    go(&w, app, plain).await;
    w.s.apps
        .delete_app_secret(&w.m(), app, "SESSION_KEY")
        .await
        .unwrap();
    let changed = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-64-bytes\n    rotate: 30d\n";
    let p = w.deploy(app, changed).await.unwrap();
    w.s.apps.add_live_hook(Arc::new(RefuseRelease));
    assert!(w.publish(&w.m(), app, p).await.is_err());
    let row = only_row(&secrets, w.team.id, app).await;
    assert_eq!(
        (
            row.generator.as_deref(),
            row.rotate_days,
            row.next_rotation_at
        ),
        (Some("random-16-bytes"), None, None)
    );
    let s = w
        .start_env(app, plain, crate::runtime::Environment::Live)
        .await;
    assert_eq!(
        env_value(&s, "SESSION_KEY").unwrap().len(),
        32,
        "a value of the live release's generator"
    );
}

/// Second review of W-4, B: the rows of an app are limited. The preview flag alone of an
/// unknown name makes no row; an agent's previews that declare new generated names stop at
/// `MAX_SECRET_NAMES`, and a person's deleteAppSecret frees a place.
#[tokio::test]
async fn stored_secret_names_have_a_limit_per_app() {
    let w = world().await;
    let app = w.app("Names").await;
    let secrets = w.s.apps.secrets().unwrap();
    let e = w
        .set(
            &w.m(),
            app,
            "NEVER_DECLARED",
            serde_json::json!({ "preview": true }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 404);
    assert!(secrets.store.rows(w.team.id, app).await.unwrap().is_empty());
    let agent = w.agent(Role::Edit).await;
    let manifest = |batch: usize, n: usize| {
        let mut m = String::from("runtime: static\nsecrets:\n");
        for i in 0..n {
            m.push_str(&format!(
                "  TOKEN_{batch}_{i}:\n    generate: random-16-bytes\n"
            ));
        }
        m
    };
    let per = 50;
    let mut previews = Vec::new();
    for batch in 0..MAX_SECRET_NAMES / per {
        previews.push(
            w.deploy_as(&agent, app, &manifest(batch, per))
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        secrets.store.rows(w.team.id, app).await.unwrap().len(),
        MAX_SECRET_NAMES
    );
    let e = w
        .deploy_as(&agent, app, &manifest(99, 1))
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::QuotaExceeded);
    // A person entering a new name is refused too.
    let e = w
        .set(
            &w.m(),
            app,
            "PERSON_KEY",
            serde_json::json!({ "value": "v" }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::QuotaExceeded);
    // deleteAppSecret frees a place: the row goes.
    w.s.apps
        .delete_app_secret(&w.m(), app, "TOKEN_0_0")
        .await
        .unwrap();
    assert_eq!(
        secrets.store.rows(w.team.id, app).await.unwrap().len(),
        MAX_SECRET_NAMES - 1
    );
    w.set(
        &w.m(),
        app,
        "PERSON_KEY",
        serde_json::json!({ "value": "v" }),
    )
    .await
    .unwrap();
    // The flag alone of a stored name, and of a name an open preview declares (its row was
    // deleted), is allowed.
    w.set(
        &w.m(),
        app,
        "PERSON_KEY",
        serde_json::json!({ "preview": true }),
    )
    .await
    .unwrap();
    w.s.apps
        .delete_app_secret(&w.m(), app, "TOKEN_0_1")
        .await
        .unwrap();
    w.set(
        &w.m(),
        app,
        "TOKEN_0_1",
        serde_json::json!({ "preview": true }),
    )
    .await
    .unwrap();
    // Kimi re-check r1, finding 3: when previews end, the rows that only they declared go
    // (the sweeper); a row with a live value stays. The prune raises the revision, so an
    // instance that held a pruned value restarts.
    let revision = secrets.store.revision(w.team.id, app).await.unwrap();
    for id in &previews {
        w.s.apps
            .store()
            .set_deployment_state(w.team.id, *id, DeploymentState::Expired)
            .await
            .unwrap();
    }
    w.s.apps.sweep_previews().await.unwrap();
    assert_eq!(
        secrets.store.rows(w.team.id, app).await.unwrap().len(),
        MAX_SECRET_NAMES,
        "the sweeper drops rows only for an app whose preview it ended"
    );
    expired_copy(&w, app, previews[0]).await;
    assert!(w.s.apps.sweep_previews().await.unwrap() >= 1);
    let rows = secrets.store.rows(w.team.id, app).await.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["PERSON_KEY"]
    );
    assert!(secrets.store.revision(w.team.id, app).await.unwrap() > revision);
    // The places are free again.
    for batch in 10..10 + MAX_SECRET_NAMES / per - 1 {
        w.deploy_as(&agent, app, &manifest(batch, per))
            .await
            .unwrap();
    }
    assert_eq!(
        secrets.store.rows(w.team.id, app).await.unwrap().len(),
        MAX_SECRET_NAMES - per + 1
    );
}

/// A store whose `at`-th `Options` write (1-based) fails.
struct FailOptionsAt {
    inner: Arc<dyn SecretStore>,
    at: usize,
    seen: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl SecretStore for FailOptionsAt {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        self.inner.rows(tenant, app).await
    }
    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        self.inner.values(tenant, app).await
    }
    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        if matches!(w.change, Change::Options)
            && self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.at
        {
            return Err(Error::Internal("the options write fails once".into()));
        }
        self.inner.write(ctx, app, w).await
    }
    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        self.inner.revision(tenant, app).await
    }
    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        self.inner.values_revision(tenant, app).await
    }
    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        self.inner.floor(tenant, app).await
    }
    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        self.inner.due(now, limit).await
    }
    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.inner.delete_app(tenant, app).await
    }
}

/// Kimi re-check r1 of W-4, round 4: a publish whose options cannot be written does not go
/// live, so a new `rotate` is never lost; the next publish schedules it.
#[tokio::test]
async fn a_publish_goes_live_only_with_its_options() {
    let w = world().await;
    let app = w.app("Options fail").await;
    let plain = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    go(&w, app, plain).await;
    let inner = w.s.apps.secrets().unwrap().store().clone();
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(FailOptionsAt {
            inner: inner.clone(),
            at: 1,
            seen: std::sync::atomic::AtomicUsize::new(0),
        }),
        w.s.tenant_keys.clone(),
    ));
    let weekly = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 7d\n";
    let p = w.deploy(app, weekly).await.unwrap();
    let live_before =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    assert!(w.publish(&w.m(), app, p).await.is_err());
    let live_after =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        live_after.live_deployment_id, live_before.live_deployment_id,
        "the release did not go live"
    );
    let row = inner.rows(w.team.id, app).await.unwrap().remove(0);
    assert_eq!((row.rotate_days, row.next_rotation_at), (None, None));
    w.publish(&w.m(), app, p).await.unwrap();
    let row = inner.rows(w.team.id, app).await.unwrap().remove(0);
    assert_eq!(row.rotate_days, Some(7));
    assert!(row.next_rotation_at.is_some());
}

/// Kimi re-check r1 of W-4, round 5: a publish that removes `rotate` and then fails, and
/// whose old options cannot be put back, leaves the live secret scheduled; the sweeper then
/// rotates it with the live manifest's options.
#[tokio::test]
async fn a_failed_publish_never_leaves_the_live_secret_unscheduled() {
    let w = world().await;
    let app = w.app("Unscheduled").await;
    let monthly = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 30d\n";
    go(&w, app, monthly).await;
    let inner = w.s.apps.secrets().unwrap().store().clone();
    let before = inner.rows(w.team.id, app).await.unwrap().remove(0);
    let at = before.next_rotation_at.unwrap();
    // The options of the new manifest are written; putting the old ones back fails.
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(FailOptionsAt {
            inner: inner.clone(),
            at: 2,
            seen: std::sync::atomic::AtomicUsize::new(0),
        }),
        w.s.tenant_keys.clone(),
    ));
    let plain = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    let p = w.deploy(app, plain).await.unwrap();
    w.s.apps.add_live_hook(Arc::new(RefuseRelease));
    assert!(w.publish(&w.m(), app, p).await.is_err());
    let row = inner.rows(w.team.id, app).await.unwrap().remove(0);
    assert_eq!(row.next_rotation_at, Some(at), "still scheduled");
    // When it is due, the sweeper rotates it with the live options.
    let mut due = Write::new(
        Declared {
            name: "SESSION_KEY".into(),
            kind: SecretKind::Generated,
            generator: None,
            rotate_days: None,
            overlap_hours: None,
        },
        Change::Postpone(crate::now() - time::Duration::minutes(1)),
        None,
    );
    due.if_due = Some(at);
    inner.write(&w.m(), app, due).await.unwrap();
    assert_eq!(w.s.apps.rotate_due_secrets().await.unwrap(), 1);
    let row = inner.rows(w.team.id, app).await.unwrap().remove(0);
    assert_eq!(row.rotate_days, Some(30));
    assert!(row.next_rotation_at.unwrap() > crate::now() + time::Duration::days(29));
    assert_eq!(row.version, Some(before.version.unwrap() + 1));
}

/// A store that, right after the first live value of a generated `SESSION_KEY`, deletes it and
/// stores an entered value of the name: a person's deleteAppSecret and setAppSecret between a
/// publish's first check and its switch.
struct ReplaceAfterGenerate {
    inner: Arc<dyn SecretStore>,
    person: Context,
    done: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl SecretStore for ReplaceAfterGenerate {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        self.inner.rows(tenant, app).await
    }
    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        self.inner.values(tenant, app).await
    }
    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        let generated_live = w.declared.kind == SecretKind::Generated
            && matches!(
                w.change,
                Change::Value {
                    environment: Environment::Live,
                    ..
                }
            );
        let row = self.inner.write(ctx, app, w.clone()).await?;
        if generated_live && !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.inner
                .write(
                    &self.person,
                    app,
                    Write::new(w.declared, Change::Remove, None),
                )
                .await?;
            let version = self.inner.floor(ctx.tenant, app).await? + 1;
            self.inner
                .write(
                    &self.person,
                    app,
                    Write::new(
                        Declared::entered("SESSION_KEY"),
                        Change::Value {
                            environment: Environment::Live,
                            sealed: vec![1; 40],
                            version,
                            previous_until: None,
                            rotated: false,
                            next_rotation_at: None,
                        },
                        None,
                    ),
                )
                .await?;
        }
        Ok(row)
    }
    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        self.inner.revision(tenant, app).await
    }
    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        self.inner.values_revision(tenant, app).await
    }
    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        self.inner.floor(tenant, app).await
    }
    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        self.inner.due(now, limit).await
    }
    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.inner.delete_app(tenant, app).await
    }
}

/// Kimi re-check r1 of W-4, round 6: a generated secret that a person replaces by an entered
/// one after a publish's first check stops the publish (the check runs again under the live
/// switch), instead of going live without its value.
#[tokio::test]
async fn a_publish_checks_the_secrets_again_under_the_switch() {
    let w = world().await;
    let app = w.app("Replaced").await;
    go(&w, app, "runtime: static\n").await;
    let manifest = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 7d\n";
    let p = w.deploy(app, manifest).await.unwrap();
    let inner = w.s.apps.secrets().unwrap().store().clone();
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(ReplaceAfterGenerate {
            inner: inner.clone(),
            person: w.m(),
            done: std::sync::atomic::AtomicBool::new(false),
        }),
        w.s.tenant_keys.clone(),
    ));
    let live_before =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    let e = w.publish(&w.m(), app, p).await.unwrap_err();
    assert_eq!(code(&e), (409, Some("deleteAppSecret".into())));
    let live_after =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        live_after.live_deployment_id,
        live_before.live_deployment_id
    );
}

/// Kimi re-check r1 of W-4, round 6: setAppSecret and deleteAppSecret wait for the live
/// switch.
#[tokio::test]
async fn secret_writes_wait_for_the_live_switch() {
    let w = world().await;
    let app = w.app("Writes").await;
    go(&w, app, "runtime: static\n").await;
    let switch = w.s.apps.lock_live_switch(w.team.id, app).await.unwrap();
    let (s, c) = (w.s.clone(), w.m());
    let set = tokio::spawn(async move {
        let input = SetSecretInput::parse(serde_json::json!({ "value": "v" })).unwrap();
        s.apps.set_app_secret(&c, app, "STRIPE_KEY", input).await
    });
    let (s, c) = (w.s.clone(), w.m());
    let delete = tokio::spawn(async move { s.apps.delete_app_secret(&c, app, "OTHER_KEY").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!set.is_finished() && !delete.is_finished());
    drop(switch);
    set.await.unwrap().unwrap();
    assert_eq!(delete.await.unwrap().unwrap_err().http_status(), 404);
}

/// Kimi re-check r1 of W-4, third round, finding 1: the names of previews that failed (the
/// sweeper never ends them) do not hold the places for good: a person's new name and the
/// next preview drop them first.
#[tokio::test]
async fn failed_previews_do_not_hold_the_places() {
    let w = world().await;
    let app = w.app("Failed previews").await;
    let secrets = w.s.apps.secrets().unwrap();
    let agent = w.agent(Role::Edit).await;
    let manifest = |batch: usize| {
        let mut m = String::from("runtime: static\nsecrets:\n");
        for i in 0..50 {
            m.push_str(&format!(
                "  TOKEN_{batch}_{i}:\n    generate: random-16-bytes\n"
            ));
        }
        m
    };
    let mut previews = Vec::new();
    for batch in 0..MAX_SECRET_NAMES / 50 {
        previews.push(w.deploy_as(&agent, app, &manifest(batch)).await.unwrap());
    }
    for id in &previews {
        w.s.apps
            .store()
            .set_deployment_state(w.team.id, *id, DeploymentState::Failed)
            .await
            .unwrap();
    }
    assert_eq!(
        secrets.store.rows(w.team.id, app).await.unwrap().len(),
        MAX_SECRET_NAMES
    );
    let revision = secrets.store.revision(w.team.id, app).await.unwrap();
    w.set(
        &w.m(),
        app,
        "PERSON_KEY",
        serde_json::json!({ "value": "v" }),
    )
    .await
    .unwrap();
    let rows = secrets.store.rows(w.team.id, app).await.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["PERSON_KEY"]
    );
    assert!(secrets.store.revision(w.team.id, app).await.unwrap() > revision);
    // The next preview drops the names of the failed ones too.
    let next = w.deploy_as(&agent, app, &manifest(7)).await.unwrap();
    w.s.apps
        .store()
        .set_deployment_state(w.team.id, next, DeploymentState::Failed)
        .await
        .unwrap();
    w.deploy_as(&agent, app, &manifest(8)).await.unwrap();
    let rows = secrets.store.rows(w.team.id, app).await.unwrap();
    assert_eq!(rows.len(), 51);
    assert!(rows.iter().all(|r| !r.name.starts_with("TOKEN_7_")));
}

/// Inserts a ready copy of preview `of` whose expiry passed (the sweeper ends it).
async fn expired_copy(w: &World, app: NodeId, of: Uuid) -> Uuid {
    let d =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, of)
            .await
            .unwrap()
            .unwrap();
    w.s.apps
        .store()
        .insert_deployment(
            &w.m(),
            crate::apps::store::NewDeployment {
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
                migrations: serde_json::json!([]),
                published_from: None,
                new_chunks: Vec::new(),
                expires_at: Some(crate::now() - time::Duration::seconds(1)),
            },
        )
        .await
        .unwrap()
        .id
}

/// Kimi re-check r1 of W-4, second round, finding 1: the cleanup reads every open preview,
/// also one behind more than `PREVIEWS_READ` newer ended previews, and keeps its secrets.
#[tokio::test]
async fn the_cleanup_keeps_the_secrets_of_an_old_open_preview() {
    let w = world().await;
    let app = w.app("Old preview").await;
    let secrets = w.s.apps.secrets().unwrap();
    let old = w
        .deploy(
            app,
            "runtime: static\nsecrets:\n  OLD_TOKEN:\n    generate: random-16-bytes\n",
        )
        .await
        .unwrap();
    let other = w
        .deploy(
            app,
            "runtime: static\nsecrets:\n  GONE_TOKEN:\n    generate: random-16-bytes\n",
        )
        .await
        .unwrap();
    w.s.apps
        .store()
        .set_deployment_state(w.team.id, other, DeploymentState::Expired)
        .await
        .unwrap();
    // More than PREVIEWS_READ newer previews, all ended by the sweeper.
    for _ in 0..=PREVIEWS_READ {
        expired_copy(&w, app, other).await;
    }
    assert!(w.s.apps.sweep_previews().await.unwrap() > PREVIEWS_READ as usize);
    let names: Vec<String> = secrets
        .store
        .rows(w.team.id, app)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(
        names,
        ["OLD_TOKEN"],
        "the open preview {old} keeps its secret"
    );
}

/// Inserts a copy of preview `of` in `state` with `expires_at`.
async fn preview_copy(
    w: &World,
    app: NodeId,
    of: Uuid,
    state: DeploymentState,
    expires_at: Option<time::OffsetDateTime>,
) -> Uuid {
    let d =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, of)
            .await
            .unwrap()
            .unwrap();
    w.s.apps
        .store()
        .insert_deployment(
            &w.m(),
            crate::apps::store::NewDeployment {
                image_digest: None,
                id: Uuid::now_v7(),
                app_node_id: app,
                environment: Environment::Preview,
                state,
                short_id: crate::apps::slugs::short_id(),
                label: None,
                draft: None,
                source: d.source.clone(),
                archive: d.archive.clone(),
                manifest: d.manifest.clone(),
                stages: d.stages.clone(),
                migrations: serde_json::json!([]),
                published_from: None,
                new_chunks: Vec::new(),
                expires_at,
            },
        )
        .await
        .unwrap()
        .id
}

/// The stored secret rows of an app.
async fn secrets_rows(w: &World, app: NodeId) -> Vec<SecretRow> {
    w.s.apps
        .secrets()
        .unwrap()
        .store
        .rows(w.team.id, app)
        .await
        .unwrap()
}

/// Card SEC-2 (backlog P-158, Kimi review of `fix/secrets-uploadbar`): `listAppSecrets` and
/// the check of a write read every open preview, also one behind more than `PREVIEWS_READ`
/// newer ended (expired, failed, superseded) previews and more than `PREVIEWS_READ` newer
/// open ones.
#[tokio::test]
async fn the_list_names_the_secrets_of_an_old_open_preview() {
    let w = world().await;
    let app = w.app("Many previews").await;
    let old = w
        .deploy(app, "runtime: static\nsecrets: [OLD_KEY]\n")
        .await
        .unwrap();
    let newer = w
        .deploy(app, "runtime: static\nsecrets: [NEW_KEY]\n")
        .await
        .unwrap();
    let past = Some(crate::now() - time::Duration::seconds(1));
    let ended = [
        (DeploymentState::Ready, past),
        (DeploymentState::Failed, None),
        (DeploymentState::Superseded, None),
        (DeploymentState::Expired, None),
    ];
    for i in 0..=PREVIEWS_READ as usize {
        let (state, expires_at) = ended[i % ended.len()];
        preview_copy(&w, app, newer, state, expires_at).await;
    }
    let names = |list: Vec<AppSecretView>| -> Vec<String> {
        list.into_iter().map(|v| v.name).collect::<Vec<_>>()
    };
    assert_eq!(
        names(w.s.apps.list_app_secrets(&w.m(), app).await.unwrap()),
        ["NEW_KEY", "OLD_KEY"],
        "the open preview {old} behind ended ones is listed"
    );
    for _ in 0..=PREVIEWS_READ {
        preview_copy(&w, app, newer, DeploymentState::Ready, None).await;
    }
    assert_eq!(
        names(w.s.apps.list_app_secrets(&w.m(), app).await.unwrap()),
        ["NEW_KEY", "OLD_KEY"],
        "the open preview {old} behind open ones is listed"
    );
    // The preview flag alone of a name with no row needs its declaration: only the old
    // preview has it.
    assert!(
        secrets_rows(&w, app).await.is_empty(),
        "no stored row names OLD_KEY yet"
    );
    w.set(
        &w.m(),
        app,
        "OLD_KEY",
        serde_json::json!({ "preview": true }),
    )
    .await
    .unwrap();
    let list = w.s.apps.list_app_secrets(&w.m(), app).await.unwrap();
    assert!(list.iter().any(|v| v.name == "OLD_KEY" && v.preview));
    // A name no open preview declares stays unknown.
    let e = w
        .set(
            &w.m(),
            app,
            "NO_KEY",
            serde_json::json!({ "preview": true }),
        )
        .await
        .unwrap_err();
    assert_eq!(e.http_status(), 404);
}

/// Kimi re-check r1 of W-4, second round, finding 3: a rotation waits for the live switch,
/// so it never reads a declaration while a publish switches and applies new options.
#[tokio::test]
async fn a_rotation_waits_for_the_live_switch() {
    let w = world().await;
    let app = w.app("Switch").await;
    let plain = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    go(&w, app, plain).await;
    let switch = w.s.apps.lock_live_switch(w.team.id, app).await.unwrap();
    let (s, c) = (w.s.clone(), w.m());
    let rotation =
        tokio::spawn(async move { s.apps.rotate_app_secret(&c, app, "SESSION_KEY").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!rotation.is_finished(), "the rotation waits for the switch");
    drop(switch);
    rotation.await.unwrap().unwrap();
    assert_eq!(w.secret_entries(app).await[0].data["action"], "rotated");
}

/// Kimi re-check r1 of W-4, third round: a rotation applies the options of the live manifest,
/// also when the row kept older ones (the options of a release could not be written after
/// its switch), so the live `rotate` is never lost.
#[tokio::test]
async fn a_rotation_applies_the_live_options() {
    let w = world().await;
    let app = w.app("Options").await;
    let secrets = w.s.apps.secrets().unwrap();
    let weekly = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-64-bytes\n    rotate: 7d\n";
    go(&w, app, weekly).await;
    // The row as if the options of the release had not been written.
    let old = Declared {
        name: "SESSION_KEY".into(),
        kind: SecretKind::Generated,
        generator: Some("random-16-bytes".into()),
        rotate_days: Some(30),
        overlap_hours: None,
    };
    secrets
        .store
        .write(&w.m(), app, Write::new(old, Change::Options, None))
        .await
        .unwrap();
    w.s.apps
        .rotate_app_secret(&w.m(), app, "SESSION_KEY")
        .await
        .unwrap();
    let row = only_row(&secrets, w.team.id, app).await;
    assert_eq!(
        (row.generator.as_deref(), row.rotate_days),
        (Some("random-64-bytes"), Some(7))
    );
    let next = row.next_rotation_at.unwrap();
    assert!(next < crate::now() + time::Duration::days(8));
}

async fn only_row(secrets: &AppSecrets, t: TenantId, app: NodeId) -> SecretRow {
    secrets.store.rows(t, app).await.unwrap().remove(0)
}

async fn go(w: &World, app: NodeId, manifest: &str) {
    let p = w.deploy(app, manifest).await.unwrap();
    w.publish(&w.m(), app, p).await.unwrap();
}

/// A store that fails every read of one app: a stuck item of the rotation sweep.
struct StuckApp {
    inner: Arc<dyn SecretStore>,
    stuck: NodeId,
}

#[async_trait]
impl SecretStore for StuckApp {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        if app == self.stuck {
            return Err(Error::Internal("stuck".into()));
        }
        self.inner.rows(tenant, app).await
    }
    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        if app == self.stuck {
            return Err(Error::Internal("stuck".into()));
        }
        self.inner.values(tenant, app).await
    }
    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        self.inner.write(ctx, app, w).await
    }
    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        self.inner.revision(tenant, app).await
    }
    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        self.inner.values_revision(tenant, app).await
    }
    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        self.inner.floor(tenant, app).await
    }
    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        self.inner.due(now, limit).await
    }
    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.inner.delete_app(tenant, app).await
    }
}

/// A due row: a live value whose next rotation passed `ago`.
async fn make_due(
    secrets: &AppSecrets,
    c: &Context,
    app: NodeId,
    rotate: Option<i32>,
    ago: time::Duration,
) {
    let d = Declared {
        name: "SESSION_KEY".into(),
        kind: SecretKind::Generated,
        generator: Some("random-16-bytes".into()),
        rotate_days: rotate,
        overlap_hours: None,
    };
    let rows = secrets.store.rows(c.tenant, app).await.unwrap();
    let version = next_version(&*secrets.store, c.tenant, app, &rows, "SESSION_KEY")
        .await
        .unwrap();
    let sealer = secrets.sealer(c.tenant, app).await.unwrap();
    let mut w = Write::new(
        d,
        Change::Value {
            environment: Environment::Live,
            version,
            sealed: sealer
                .seal("SESSION_KEY", Environment::Live, version, "00ff")
                .unwrap(),
            previous_until: None,
            rotated: false,
            next_rotation_at: Some(crate::now() - ago),
        },
        None,
    );
    w.also_preview = None;
    secrets.store.write(c, app, w).await.unwrap();
}

/// Review of W-4, finding 4: a secret that fails ahead of a due secret of another tenant does
/// not stop the round; it backs off, and the other one rotates.
#[tokio::test]
async fn a_stuck_rotation_does_not_stop_other_tenants() {
    let w = world().await;
    let app = w.app("Rotate").await;
    let manifest = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n    rotate: 30d\n";
    let p = w.deploy(app, manifest).await.unwrap();
    w.publish(&w.m(), app, p).await.unwrap();
    let inner = w.s.apps.secrets().unwrap().store().clone();
    // The stuck one: another tenant, older (first in the batch), every read fails.
    let other = TenantId::new();
    let stuck = NodeId::new();
    let plain = AppSecrets::new(inner.clone(), w.s.tenant_keys.clone());
    make_due(
        &plain,
        &ctx(other, UserId::new()),
        stuck,
        Some(30),
        time::Duration::days(2),
    )
    .await;
    make_due(&plain, &w.m(), app, Some(30), time::Duration::days(1)).await;
    let due = inner.due(crate::now(), 10).await.unwrap();
    assert_eq!(due[0].1, stuck, "the stuck item comes first");
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(StuckApp {
            inner: inner.clone(),
            stuck,
        }),
        w.s.tenant_keys.clone(),
    ));
    assert_eq!(w.s.apps.rotate_due_secrets().await.unwrap(), 1);
    assert_eq!(w.secret_entries(app).await[0].data["action"], "rotated");
    // The stuck item backs off instead of staying first in every round.
    let held = inner.rows(other, stuck).await.unwrap().remove(0);
    let next = held.next_rotation_at.unwrap();
    assert!(next > crate::now() + ROTATION_RETRY - time::Duration::minutes(1));
    assert_eq!(held.version, Some(1), "no value change");
    assert_eq!(w.s.apps.rotate_due_secrets().await.unwrap(), 0);
}

/// Review of W-4, finding 5: an app keeps at most `MAX_ENTERED_VALUES` entered values; a
/// deleted value frees its place, and a new value of a set secret takes none.
#[tokio::test]
async fn entered_values_have_a_limit_per_app() {
    let w = world().await;
    let app = w.app("Many").await;
    for i in 0..MAX_ENTERED_VALUES {
        w.set(
            &w.m(),
            app,
            &format!("KEY_{i}"),
            serde_json::json!({ "value": "v" }),
        )
        .await
        .unwrap();
    }
    let e = w
        .set(&w.m(), app, "ONE_MORE", serde_json::json!({ "value": "v" }))
        .await
        .unwrap_err();
    assert_eq!(e.to_api().code, ErrorCode::QuotaExceeded);
    // A new value of a secret that has one takes no new place.
    w.set(&w.m(), app, "KEY_0", serde_json::json!({ "value": "w" }))
        .await
        .unwrap();
    w.s.apps
        .delete_app_secret(&w.m(), app, "KEY_1")
        .await
        .unwrap();
    w.set(&w.m(), app, "ONE_MORE", serde_json::json!({ "value": "v" }))
        .await
        .unwrap();
    // Another app has its own places.
    let other = w.app("Other").await;
    w.set(&w.m(), other, "KEY_0", serde_json::json!({ "value": "v" }))
        .await
        .unwrap();
}

/// A store that deletes the values of the app at chosen reads of `values`: a deleteAppSecret
/// between the generation and the read of a start.
struct DeletingStore {
    inner: Arc<dyn SecretStore>,
    ctx: Context,
    calls: std::sync::atomic::AtomicUsize,
    /// Delete at this call of `values` (1-based), or at every call when `None`.
    at: Option<usize>,
}

#[async_trait]
impl SecretStore for DeletingStore {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        self.inner.rows(tenant, app).await
    }
    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let vs = self.inner.values(tenant, app).await?;
        let read_of_start = self.at.map_or(n.is_multiple_of(2), |at| n == at);
        if read_of_start && !vs.is_empty() {
            let d = Declared {
                name: "SESSION_KEY".into(),
                kind: SecretKind::Generated,
                generator: Some("random-16-bytes".into()),
                rotate_days: None,
                overlap_hours: None,
            };
            self.inner
                .write(&self.ctx, app, Write::new(d, Change::Remove, None))
                .await?;
            return self.inner.values(tenant, app).await;
        }
        Ok(vs)
    }
    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        self.inner.write(ctx, app, w).await
    }
    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        self.inner.revision(tenant, app).await
    }
    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        self.inner.values_revision(tenant, app).await
    }
    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        self.inner.floor(tenant, app).await
    }
    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        self.inner.due(now, limit).await
    }
    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.inner.delete_app(tenant, app).await
    }
}

/// Kimi review of W-4, finding 2: a generated value deleted between the generation and the
/// read of a start is made again; a start never goes ahead without it.
#[tokio::test]
async fn a_start_never_goes_without_a_generated_value() {
    let w = world().await;
    let app = w.app("Race").await;
    let manifest = "runtime: static\nsecrets:\n  SESSION_KEY:\n    generate: random-16-bytes\n";
    let first = w
        .start_env(app, manifest, crate::runtime::Environment::Live)
        .await;
    let v1 = env_value(&first, "SESSION_KEY").unwrap().to_owned();
    let inner = w.s.apps.secrets().unwrap().store().clone();
    let m = crate::apps::deployments::yaml::parse(manifest).unwrap();
    // Deleted once, at the start's read (call 2: the generation's check is call 1).
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(DeletingStore {
            inner: inner.clone(),
            ctx: w.m(),
            calls: Default::default(),
            at: Some(2),
        }),
        w.s.tenant_keys.clone(),
    ));
    let again =
        w.s.apps
            .secret_env_for_start(w.team.id, app, &m, crate::runtime::Environment::Live)
            .await
            .unwrap();
    let v2 = env_value(&again, "SESSION_KEY").expect("the start has the value");
    assert_ne!(v2, v1, "made again after the deletion");
    // Deleted at every read of the start: the start fails, never goes without it.
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(DeletingStore {
            inner,
            ctx: w.m(),
            calls: Default::default(),
            at: None,
        }),
        w.s.tenant_keys.clone(),
    ));
    let e =
        w.s.apps
            .secret_env_for_start(w.team.id, app, &m, crate::runtime::Environment::Live)
            .await
            .err()
            .expect("refused");
    assert_eq!(code(&e), (409, Some("secret_changed".into())));
}

/// The opened values of an app, as the gateway route takes them, and the matcher of a batch.
async fn redaction(w: &World, app: NodeId) -> (Arc<Vec<SecretValue>>, SecretMatcher) {
    let values =
        w.s.apps
            .secret_values_for_redaction(w.team.id, app)
            .await
            .unwrap();
    let matcher = SecretMatcher::new(values.iter().map(|s| s.expose()));
    (values, matcher)
}

/// Backlog T-177: a new value is hidden from the next batch on, whichever server took it; without
/// a change the values are kept; they go with the secret and with the app.
#[tokio::test]
async fn a_new_secret_is_hidden_at_once_inside_the_cache_window() {
    let w = world().await;
    let app = w.app("FreshSecret").await;
    let secrets = w.s.apps.secrets().unwrap();
    let kept = || secrets.redaction().contains_key(&(w.team.id, app));
    let (v0, _) = redaction(&w, app).await;
    assert!(v0.is_empty());
    let (again, _) = redaction(&w, app).await;
    assert!(Arc::ptr_eq(&v0, &again), "the values are opened once");

    let first = "fresh-secret-value-alpha-1234";
    let set = SetSecretInput {
        value: Some(SecretValue::new(first)),
        preview: None,
    };
    w.s.apps
        .set_app_secret(&w.o(), app, "API_KEY", set)
        .await
        .unwrap();
    assert!(!kept(), "a write drops the kept values");
    assert!(redaction(&w, app).await.1.contains(first));

    // A write on another server: only the revision tells.
    let second = "other-replica-secret-beta-5678";
    let sealer = secrets.sealer(w.team.id, app).await.unwrap();
    let sealed = sealer
        .seal("SECOND_KEY", Environment::Live, 1, second)
        .unwrap();
    let change = Change::Value {
        environment: Environment::Live,
        sealed,
        version: 1,
        previous_until: None,
        rotated: false,
        next_rotation_at: None,
    };
    secrets
        .store()
        .write(
            &w.o(),
            app,
            Write::new(Declared::entered("SECOND_KEY"), change, None),
        )
        .await
        .unwrap();
    assert!(kept());
    let (_, m2) = redaction(&w, app).await;
    assert!(m2.contains(first) && m2.contains(second));

    // A preview value that another server took changes no revision of the running app, but it is
    // hidden at once too.
    let preview = "preview-secret-gamma-9012";
    let sealed = sealer
        .seal("SECOND_KEY", Environment::Preview, 2, preview)
        .unwrap();
    let change = Change::Value {
        environment: Environment::Preview,
        sealed,
        version: 2,
        previous_until: None,
        rotated: false,
        next_rotation_at: None,
    };
    let write = Write::new(Declared::entered("SECOND_KEY"), change, None);
    secrets.store().write(&w.o(), app, write).await.unwrap();
    let (_, m3) = redaction(&w, app).await;
    assert!(m3.contains(second) && m3.contains(preview));

    w.s.apps
        .delete_app_secret(&w.o(), app, "API_KEY")
        .await
        .unwrap();
    assert!(!kept(), "a deleted secret is not kept");
    redaction(&w, app).await;
    assert!(kept());
    let purge = SecretPurge(secrets.clone());
    crate::apps::provider::PurgeHook::app_purged(&purge, w.team.id, app)
        .await
        .unwrap();
    assert!(!kept(), "a purged app's values are not kept");
}

/// The opened values end after their time without another batch.
#[tokio::test]
async fn opened_values_end_after_their_time_without_another_batch() {
    let w = world().await;
    let app = w.app("Quiet").await;
    let secrets = w.s.apps.secrets().unwrap();
    redaction(&w, app).await;
    assert_eq!(secrets.redaction().len(), 1);
    tokio::time::sleep(REDACTION_CACHE_TTL + Duration::from_millis(500)).await;
    assert!(secrets.redaction().is_empty());
}

/// A `SecretStore` wrapper that blocks `values()` for one slow app until released (T-177).
struct SlowAppStore {
    inner: Arc<dyn SecretStore>,
    slow: (TenantId, NodeId),
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl SecretStore for SlowAppStore {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        self.inner.rows(tenant, app).await
    }
    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        if (tenant, app) == self.slow {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.values(tenant, app).await
    }
    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        self.inner.write(ctx, app, w).await
    }
    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        self.inner.revision(tenant, app).await
    }
    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        self.inner.values_revision(tenant, app).await
    }
    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        self.inner.floor(tenant, app).await
    }
    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        self.inner.due(now, limit).await
    }
    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.inner.delete_app(tenant, app).await
    }
}

/// Backlog T-177: one app's slow secret load does not block or refuse other tenants' batches.
#[tokio::test]
async fn one_slow_app_secret_load_does_not_block_other_tenants() {
    let w = world().await;
    let slow_app = w.app("SlowApp").await;
    let other_tenant = TenantId::new();
    let other_app = NodeId::new();
    let inner = w.s.apps.secrets().unwrap().store().clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    w.s.apps.set_secrets(AppSecrets::new(
        Arc::new(SlowAppStore {
            inner,
            slow: (w.team.id, slow_app),
            entered: entered.clone(),
            release: release.clone(),
        }),
        w.s.tenant_keys.clone(),
    ));

    let apps = w.s.apps.clone();
    let slow_tenant = w.team.id;
    let slow_task = tokio::spawn(async move {
        apps.secret_values_for_redaction(slow_tenant, slow_app)
            .await
            .unwrap()
    });
    entered.notified().await;

    // While slow_app is stuck inside values(), another tenant's load must complete at once.
    let fast = tokio::time::timeout(
        Duration::from_millis(500),
        w.s.apps
            .secret_values_for_redaction(other_tenant, other_app),
    )
    .await
    .expect("another tenant's secret load must not wait on a slow app")
    .unwrap();
    assert!(fast.is_empty());

    release.notify_one();
    slow_task.await.unwrap();
}
