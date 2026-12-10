//! Unit tests of partner API keys (card B-3a): key format and entropy, `.gitleaks.toml` rule
//! matching, idempotency secret withholding, service rules and permissions, live manifest checks
//! and throttling of `last_used_at`.

use super::*;
use crate::Services;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::apps::CreateApp;
use crate::apps::store::{Archive, DeploymentSource, DeploymentState, Environment, NewDeployment};
use crate::authz::{ObjectRef, Relationship, RelationshipUpdate, Scope, SubjectRef};
use crate::ids::PrincipalId;
use crate::nodes::OnConflict;
use crate::privacy::{HmacPseudonymizer, PseudonymKey};
use serde_json::json;
use std::collections::HashSet;

const GITLEAKS_TOML: &str = include_str!("../../../../../.gitleaks.toml");

/// Extracts the regex string of rule `ruum-app-api-key` from `.gitleaks.toml`.
fn gitleaks_appkey_regex() -> &'static str {
    let section = GITLEAKS_TOML
        .split("[[rules]]")
        .find(|s| s.contains("id = \"ruum-app-api-key\""))
        .expect("ruum-app-api-key rule must exist in .gitleaks.toml");
    let line = section
        .lines()
        .find(|l| l.trim_start().starts_with("regex = "))
        .expect("regex line in ruum-app-api-key rule");
    line.split("'''")
        .nth(1)
        .expect("triple-single-quoted regex in .gitleaks.toml")
}

#[test]
fn generated_keys_have_256_random_bits_and_match_gitleaks_rule() {
    let pattern = gitleaks_appkey_regex();
    assert!(
        pattern.contains("ruum_appkey_"),
        "unexpected gitleaks regex: {pattern}"
    );
    let schema = json!({ "type": "string", "pattern": pattern });
    let validator = jsonschema::validator_for(&schema).expect("gitleaks regex compiles");
    let prefix_schema = json!({ "type": "string", "pattern": "^ruum_appkey_[A-Za-z0-9]{6}$" });
    let prefix_validator =
        jsonschema::validator_for(&prefix_schema).expect("prefix check regex compiles");

    let mut seen = HashSet::new();
    for _ in 0..100 {
        let g = generate_partner_key();
        // 32 random bytes = 256 random bits -> 52 base32 chars (>= 128 bits, >= 26 base32 chars).
        let tail = g
            .secret
            .strip_prefix(PARTNER_KEY_PREFIX)
            .expect("secret starts with ruum_appkey_");
        assert_eq!(tail.len(), 52);
        assert!(
            tail.bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)),
            "base32 alphabet only"
        );
        assert!(seen.insert(g.secret.clone()), "keys are unique");
        assert_eq!(g.key_hash, crate::identity::secret::sha256(&g.secret));

        // Real key matches the exact .gitleaks.toml rule (also embedded in a line).
        assert!(
            validator.is_valid(&Value::String(g.secret.clone())),
            "gitleaks rule must match real key"
        );
        assert!(
            validator.is_valid(&Value::String(format!(
                "Authorization: Bearer {}",
                g.secret
            ))),
            "gitleaks rule must match real key in an Authorization header"
        );

        // Display prefix satisfies the Postgres CHECK constraint and does NOT trip gitleaks.
        assert!(
            prefix_validator.is_valid(&Value::String(g.prefix.clone())),
            "display prefix must match DB check: {}",
            g.prefix
        );
        assert!(
            !validator.is_valid(&Value::String(g.prefix.clone())),
            "display prefix must not trip gitleaks: {}",
            g.prefix
        );

        // Idempotency store refuses to keep the full secret, but allows the display prefix.
        let body = format!(r#"{{"secret":"{}"}}"#, g.secret);
        assert!(crate::identity::idempotency::body_holds_secret(
            body.as_bytes()
        ));
        let listed = format!(r#"{{"prefix":"{}"}}"#, g.prefix);
        assert!(!crate::identity::idempotency::body_holds_secret(
            listed.as_bytes()
        ));

        // Telemetry scrubber hides the full key.
        let p = HmacPseudonymizer::new(PseudonymKey::from_bytes([7u8; 32]));
        let (scrubbed, counts) =
            crate::telemetry::scrub::scrub(&format!("Bearer {}", g.secret), &p);
        assert!(counts.hidden >= 1);
        assert!(!scrubbed.contains(tail), "telemetry scrubber must hide key");
    }
}

/// A user that the identity area knows (the tenants area refuses unknown users).
async fn known_user(s: &Services, name: &str) -> UserId {
    let run = Uuid::now_v7().simple().to_string();
    s.identity
        .upsert_from_login(&crate::identity::VerifiedLogin {
            issuer: "https://test.ruum.localhost".into(),
            subject: format!("{name}-{run}"),
            email: Some(format!("{name}-{run}@example.test")),
            email_verified: true,
            name: Some(name.into()),
            id_token: None,
        })
        .await
        .unwrap()
        .id
}

#[test]
fn debug_output_never_shows_the_secret() {
    let g = generate_partner_key();
    let tail = &g.secret[PARTNER_KEY_PREFIX.len()..];
    assert!(!format!("{g:?}").contains(tail));
    let created = AppApiKeyCreated {
        key: AppApiKeyView {
            id: Uuid::now_v7(),
            name: "k".into(),
            prefix: g.prefix.clone(),
            api: "orders".into(),
            scopes: vec!["orders.read".into()],
            rate_limit_per_minute: 60,
            expires_at: crate::now(),
            last_used_at: None,
            created_by: Actor::user(UserId::new()),
            created_at: crate::now(),
            revoked_at: None,
        },
        secret: g.secret.clone(),
    };
    assert!(!format!("{created:?}").contains(tail));
}

struct TestWorld {
    s: Services,
    tenant: TenantId,
    owner: UserId,
    viewer: UserId,
    editor: UserId,
    stranger: UserId,
    app: NodeId,
}

impl TestWorld {
    async fn new(manifest: Value) -> Self {
        let s = Services::in_memory();
        let owner = known_user(&s, "owner").await;
        let viewer = known_user(&s, "viewer").await;
        let editor = known_user(&s, "editor").await;
        let stranger = known_user(&s, "stranger").await;
        let team = s
            .tenants
            .create_team(&Actor::user(owner), "Acme".into())
            .await
            .unwrap();
        let tenant = team.id;
        let owner_ctx = Self::ctx_for(tenant, Actor::user(owner), None);
        for u in [viewer, editor] {
            s.tenants
                .add_guest_from_email_grant(tenant, u, json!({}))
                .await
                .unwrap();
        }
        let app = s
            .apps
            .create(
                &owner_ctx,
                CreateApp {
                    parent_id: team.root_node_id,
                    name: "Shop".into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                    reuse_retired_address: false,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        s.authz
            .write(vec![
                RelationshipUpdate::Touch(Relationship {
                    object: ObjectRef::node(app),
                    relation: Role::View.relation().into(),
                    subject: SubjectRef::user(viewer),
                }),
                RelationshipUpdate::Touch(Relationship {
                    object: ObjectRef::node(app),
                    relation: Role::Edit.relation().into(),
                    subject: SubjectRef::user(editor),
                }),
            ])
            .await
            .unwrap();
        let w = Self {
            s,
            tenant,
            owner,
            viewer,
            editor,
            stranger,
            app,
        };
        w.set_live_manifest(manifest).await;
        w
    }

    fn ctx_for(tenant: TenantId, actor: Actor, scope: Option<Scope>) -> Context {
        Context {
            tenant,
            actor,
            scope,
            idempotency_key: None,
        }
    }

    fn user_ctx(&self, u: UserId) -> Context {
        Self::ctx_for(self.tenant, Actor::user(u), None)
    }

    fn agent_ctx(&self, max_role: Role) -> Context {
        Self::ctx_for(
            self.tenant,
            Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: PrincipalId(Uuid::now_v7()),
                },
                on_behalf_of: Some(self.owner),
            },
            Some(Scope {
                subtree: None,
                max_role,
                expires_at: None,
            }),
        )
    }

    fn share_link_ctx(&self) -> Context {
        Self::ctx_for(
            self.tenant,
            Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::ShareLink,
                    id: PrincipalId(Uuid::now_v7()),
                },
                on_behalf_of: None,
            },
            None,
        )
    }

    async fn set_live_manifest(&self, manifest: Value) {
        let dep_id = Uuid::now_v7();
        let archive = format!("{dep_id} archive");
        self.s
            .apps
            .store()
            .insert_deployment(
                &self.user_ctx(self.owner),
                NewDeployment {
                    id: dep_id,
                    app_node_id: self.app,
                    environment: Environment::Live,
                    state: DeploymentState::Live,
                    short_id: crate::apps::slugs::short_id(),
                    label: None,
                    draft: None,
                    source: DeploymentSource {
                        kind: "folder".into(),
                        node_id: None,
                        version_id: None,
                        files: Some(Vec::new()),
                    },
                    archive: Archive {
                        content_hash: *blake3::hash(archive.as_bytes()).as_bytes(),
                        size: archive.len() as i64,
                        chunks: Vec::new(),
                    },
                    manifest: Some(manifest),
                    stages: json!([]),
                    migrations: json!([]),
                    published_from: None,
                    new_chunks: Vec::new(),
                    expires_at: None,
                    image_digest: None,
                },
            )
            .await
            .unwrap();
    }
}

fn partner_manifest() -> Value {
    json!({
        "runtime": "node22",
        "start": "node server.js",
        "apis": {
            "orders": {
                "visibility": "external",
                "protocol": "http",
                "spec": "openapi/orders.yaml",
                "scopes": ["orders.read", "orders.write"],
                "preview_scopes": ["orders.read"],
                "audience": ["users", "partners"]
            },
            "users_only": {
                "visibility": "external",
                "protocol": "http",
                "spec": "openapi/u.yaml",
                "scopes": ["u.read"]
            },
            "internal_api": {
                "visibility": "internal",
                "protocol": "http",
                "spec": "openapi/i.yaml",
                "scopes": ["i.read"]
            },
            "events_api": {
                "visibility": "external",
                "protocol": "events",
                "spec": "asyncapi/e.yaml",
                "scopes": ["e.read"],
                "audience": ["partners"]
            }
        }
    })
}

fn req(api: &str, scopes: &[&str]) -> CreateAppApiKey {
    CreateAppApiKey {
        name: "garden centre".into(),
        api: api.into(),
        scopes: scopes.iter().map(|s| (*s).into()).collect(),
        rate_limit_per_minute: 60,
        expires_in_days: 90,
    }
}

#[tokio::test]
async fn create_list_revoke_permissions_and_agent_rules() {
    let w = TestWorld::new(partner_manifest()).await;

    // Agent cannot create, even with manage scope on owner's behalf.
    let err =
        w.s.apps
            .create_app_api_key(
                &w.agent_ctx(Role::Manage),
                w.app,
                req("orders", &["orders.read"]),
            )
            .await
            .unwrap_err();
    assert_eq!(err.to_api().code, ErrorCode::UserRequired);

    // Share link cannot create, list, or revoke.
    let err =
        w.s.apps
            .create_app_api_key(&w.share_link_ctx(), w.app, req("orders", &["orders.read"]))
            .await
            .unwrap_err();
    assert_eq!(err.to_api().code, ErrorCode::UserRequired);

    // Viewer and editor get 403; stranger gets 404.
    for u in [w.viewer, w.editor] {
        let e =
            w.s.apps
                .create_app_api_key(&w.user_ctx(u), w.app, req("orders", &["orders.read"]))
                .await
                .unwrap_err();
        assert_eq!(e.http_status(), 403);
    }
    let e =
        w.s.apps
            .create_app_api_key(
                &w.user_ctx(w.stranger),
                w.app,
                req("orders", &["orders.read"]),
            )
            .await
            .unwrap_err();
    assert_eq!(e.http_status(), 404);

    // Owner creates a key.
    let created =
        w.s.apps
            .create_app_api_key(&w.user_ctx(w.owner), w.app, req("orders", &["orders.read"]))
            .await
            .unwrap()
            .value;
    assert!(created.secret.starts_with(PARTNER_KEY_PREFIX));
    assert_eq!(created.key.api, "orders");
    assert_eq!(created.key.scopes, vec!["orders.read"]);
    assert_eq!(created.key.rate_limit_per_minute, 60);
    assert!(created.key.revoked_at.is_none());

    // Agent with manage scope CAN list and revoke; agent with edit cannot.
    let err =
        w.s.apps
            .list_app_api_keys(&w.agent_ctx(Role::Edit), w.app, PageRequest::default())
            .await
            .unwrap_err();
    assert_eq!(err.http_status(), 403);

    let listed =
        w.s.apps
            .list_app_api_keys(&w.agent_ctx(Role::Manage), w.app, PageRequest::default())
            .await
            .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].id, created.key.id);

    let err =
        w.s.apps
            .revoke_app_api_key(&w.agent_ctx(Role::Edit), w.app, created.key.id)
            .await
            .unwrap_err();
    assert_eq!(err.http_status(), 403);

    w.s.apps
        .revoke_app_api_key(&w.agent_ctx(Role::Manage), w.app, created.key.id)
        .await
        .unwrap();
    let listed =
        w.s.apps
            .list_app_api_keys(&w.user_ctx(w.owner), w.app, PageRequest::default())
            .await
            .unwrap();
    assert!(listed.items[0].revoked_at.is_some());
}

#[tokio::test]
async fn create_validates_live_manifest_api_scopes_rate_and_expiry() {
    let w = TestWorld::new(partner_manifest()).await;
    let owner = w.user_ctx(w.owner);

    for (what, bad_req) in [
        ("unknown api", req("missing", &["orders.read"])),
        ("audience without partners", req("users_only", &["u.read"])),
        ("internal api", req("internal_api", &["i.read"])),
        ("events api", req("events_api", &["e.read"])),
        ("unknown scope", req("orders", &["orders.delete"])),
        ("empty scopes", req("orders", &[])),
        (
            "rate limit 0",
            CreateAppApiKey {
                rate_limit_per_minute: 0,
                ..req("orders", &["orders.read"])
            },
        ),
        (
            "rate limit 6001",
            CreateAppApiKey {
                rate_limit_per_minute: 6001,
                ..req("orders", &["orders.read"])
            },
        ),
        (
            "expires 0 days",
            CreateAppApiKey {
                expires_in_days: 0,
                ..req("orders", &["orders.read"])
            },
        ),
        (
            "expires 366 days",
            CreateAppApiKey {
                expires_in_days: 366,
                ..req("orders", &["orders.read"])
            },
        ),
        (
            "empty name",
            CreateAppApiKey {
                name: "   ".into(),
                ..req("orders", &["orders.read"])
            },
        ),
    ] {
        let err =
            w.s.apps
                .create_app_api_key(&owner, w.app, bad_req)
                .await
                .unwrap_err();
        assert_eq!(err.http_status(), 422, "{what}: {err:?}");
    }

    // A refused value is never echoed: a real key sent as a scope or an API name must not come
    // back in the answer (Kimi review of B-3a, minor finding).
    let secret = generate_partner_key().secret;
    assert!(valid_scope_name(&secret));
    for (what, bad_req) in [
        ("key as unknown scope", req("orders", &[secret.as_str()])),
        (
            "key as invalid scope",
            req("orders", &[format!("{secret}X").as_str()]),
        ),
        ("key prefix as api", req(&secret[..32], &["orders.read"])),
    ] {
        let err =
            w.s.apps
                .create_app_api_key(&owner, w.app, bad_req)
                .await
                .unwrap_err();
        assert_eq!(err.http_status(), 422, "{what}");
        let shown = format!("{err} {err:?}");
        let tail = &secret[secret.len() - 20..];
        assert!(!shown.contains(tail), "{what}: the answer echoes the key");
        assert!(
            !shown.contains(&secret[..32]),
            "{what}: the answer echoes the key"
        );
    }
}

#[tokio::test]
async fn gateway_partner_key_follows_live_manifest_changes() {
    let w = TestWorld::new(partner_manifest()).await;
    let owner = w.user_ctx(w.owner);
    let created =
        w.s.apps
            .create_app_api_key(
                &owner,
                w.app,
                req("orders", &["orders.read", "orders.write"]),
            )
            .await
            .unwrap()
            .value;

    let (row, open, scopes) =
        w.s.apps
            .gateway_partner_key(w.tenant, w.app, created.key.id)
            .await
            .unwrap()
            .unwrap();
    assert!(open);
    assert_eq!(row.api, "orders");
    assert_eq!(scopes, vec!["orders.read", "orders.write"]);

    // Another app in the same tenant: answered like an unknown key (nothing about the key).
    let other =
        w.s.apps
            .gateway_partner_key(w.tenant, NodeId::new(), created.key.id)
            .await
            .unwrap();
    assert!(other.is_none());

    // New live manifest drops `orders.write`: only `orders.read` stays effective.
    w.set_live_manifest(json!({
        "runtime": "node22",
        "start": "node server.js",
        "apis": {
            "orders": {
                "visibility": "external",
                "protocol": "http",
                "spec": "openapi/orders.yaml",
                "scopes": ["orders.read"],
                "audience": ["partners"]
            }
        }
    }))
    .await;
    let (_, open, scopes) =
        w.s.apps
            .gateway_partner_key(w.tenant, w.app, created.key.id)
            .await
            .unwrap()
            .unwrap();
    assert!(open);
    assert_eq!(scopes, vec!["orders.read"]);

    // New live manifest removes `partners` from `audience`: refused.
    w.set_live_manifest(json!({
        "runtime": "node22",
        "start": "node server.js",
        "apis": {
            "orders": {
                "visibility": "external",
                "protocol": "http",
                "spec": "openapi/orders.yaml",
                "scopes": ["orders.read"],
                "audience": ["users"]
            }
        }
    }))
    .await;
    let (_, open, _) =
        w.s.apps
            .gateway_partner_key(w.tenant, w.app, created.key.id)
            .await
            .unwrap()
            .unwrap();
    assert!(!open);
}
