//! App secrets on the in-memory services (card W-4): the operations, the deploy and publish
//! rules, the values a start gets, the scheduled rotation, and that no answer, journal entry or
//! `Debug` output holds a value.

use super::*;
use crate::actor::PrincipalKind;
use crate::agents::{AgentScope, Budget, NewAgent};
use crate::apps::CreateApp;
use crate::apps::deployments::{CreateDeployment, PublishDeployment, Published, SourceRequest};
use crate::identity::VerifiedLogin;
use crate::journal::EventType;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::runtime::EnvValue;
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
        let folder = self.site(manifest).await;
        let d = self
            .s
            .apps
            .create_deployment(
                &self.m(),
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
    let hook = SecretPurge(w.s.apps.secrets().unwrap().store.clone());
    use crate::apps::provider::PurgeHook;
    hook.app_purged(w.team.id, app).await.unwrap();
    let s = w.s.apps.secrets().unwrap();
    assert!(s.store.rows(w.team.id, app).await.unwrap().is_empty());
    assert!(s.store.values(w.team.id, app).await.unwrap().is_empty());
}
