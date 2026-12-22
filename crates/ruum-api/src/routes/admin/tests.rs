//! The admin console over HTTP (card ADMIN-1): who gets in, and the audit entry of a change.

use crate::routes::auth::tests::{Res, call, login_cookie};
use crate::{ApiConfig, AppState, router};
use axum::http::{Method, StatusCode};
use ruum_core::Services;
use ruum_core::admin::PlatformAdmins;
use ruum_core::agents::{AgentScope, NewAgent};
use ruum_core::authz::Role;
use ruum_core::identity::VerifiedLogin;
use ruum_core::identity::memory::MemoryOidcClient;
use ruum_core::{Actor, Context, TenantId, UserId};
use serde_json::{Value, json};
use std::sync::Arc;

const ADMIN_SUB: &str = "neeme-google";

struct World {
    app: axum::Router,
    oidc: Arc<MemoryOidcClient>,
    state: AppState,
}

/// An in-memory server whose only platform admin is the identity `ADMIN_SUB` of the fake
/// provider.
fn world() -> World {
    let mut s = Services::in_memory();
    let oidc = Arc::new(MemoryOidcClient::default());
    s.oidc = oidc.clone();
    let admins =
        PlatformAdmins::parse(Some(&format!("{}#{ADMIN_SUB}", MemoryOidcClient::ISSUER))).unwrap();
    let state = AppState::new(
        s,
        ApiConfig {
            platform_admins: Arc::new(admins),
            ..ApiConfig::default()
        },
    );
    World {
        app: router(state.clone()),
        oidc,
        state,
    }
}

fn cookie_of(res: &Res, name: &str) -> String {
    res.headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|c| c.strip_prefix(&format!("{name}=")))
        .map(|c| c.split(';').next().unwrap().to_string())
        .unwrap_or_default()
}

/// A person's browser after a sign-in with `subject` and `email`.
struct Browser {
    cookie: String,
    csrf: String,
}

impl Browser {
    fn headers(&self) -> [(&str, &str); 2] {
        [("cookie", &self.cookie), ("ruum-csrf", &self.csrf)]
    }
}

async fn sign_in(w: &World, subject: &str, email: &str) -> Browser {
    sign_in_named(w, subject, email, subject).await
}

async fn sign_in_named(w: &World, subject: &str, email: &str, name: &str) -> Browser {
    let start = call(&w.app, Method::GET, "/v1/auth/login", &[], None).await;
    assert_eq!(start.status, StatusCode::FOUND);
    let location = start.headers["location"].to_str().unwrap().to_string();
    let state = url::Url::parse(&location)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let code = format!("code-{subject}-{}", uuid::Uuid::now_v7().simple());
    w.oidc.add_login(
        &code,
        VerifiedLogin {
            issuer: MemoryOidcClient::ISSUER.into(),
            subject: subject.into(),
            email: Some(email.into()),
            email_verified: true,
            name: Some(name.into()),
            id_token: None,
        },
    );
    let res = call(
        &w.app,
        Method::GET,
        &format!("/v1/auth/callback?code={code}&state={state}"),
        &[("cookie", &login_cookie(&start))],
        None,
    )
    .await;
    assert_eq!(res.status, StatusCode::FOUND, "{:?}", res.body);
    let session = cookie_of(&res, "ruum_session");
    let csrf = cookie_of(&res, "ruum_csrf");
    Browser {
        cookie: format!("ruum_session={session}; ruum_csrf={csrf}"),
        csrf,
    }
}

async fn me(w: &World, b: &Browser) -> (UserId, TenantId) {
    let r = call(&w.app, Method::GET, "/v1/me", &b.headers(), None).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let user: uuid::Uuid = r.body["user"]["id"].as_str().unwrap().parse().unwrap();
    let home: uuid::Uuid = r.body["user"]["home_tenant_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    (UserId(user), TenantId(home))
}

fn approve(reason: &str) -> Value {
    json!({ "public_apps": true, "reason": reason })
}

fn assert_refused(r: &Res) {
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:?}", r.body);
    assert_eq!(r.body["error"]["code"], "permission_denied");
    assert_eq!(r.body["error"]["hint"], "platform_admin_required");
}

/// The three refused calls of a caller who is not a platform admin.
async fn assert_not_admin(w: &World, headers: &[(&str, &str)], tenant: TenantId) {
    let r = call(&w.app, Method::GET, "/v1/platform/tenants", headers, None).await;
    assert_refused(&r);
    let r = call(
        &w.app,
        Method::GET,
        &format!("/v1/platform/tenants/{}", tenant.0),
        headers,
        None,
    )
    .await;
    assert_refused(&r);
    // Refused before the body is read: a bad body says nothing to a non-admin.
    for body in [
        approve("mine"),
        json!({ "nope": 1 }),
        json!({ "public_apps": true, "reason": "x".repeat(3 * 1024 * 1024) }),
    ] {
        let r = call(
            &w.app,
            Method::PATCH,
            &format!("/v1/platform/tenants/{}/app-approval", tenant.0),
            headers,
            Some(body),
        )
        .await;
        assert_refused(&r);
    }
    // Card PLAN-ADMIN: the plan change too, with a good and a bad body.
    let before = w.state.services.tenants.find(tenant).await.unwrap().plan;
    let other = if before == ruum_core::tenants::Plan::Team {
        "free"
    } else {
        "team"
    };
    // A body over any limit gets the same 403: it is not read before the admin check (Kimi
    // review of PLAN-ADMIN, finding 1).
    for body in [
        json!({ "plan": other, "reason": "mine" }),
        json!({ "plan": "nope" }),
        json!({ "plan": other, "reason": "x".repeat(3 * 1024 * 1024) }),
    ] {
        let r = call(
            &w.app,
            Method::PUT,
            &format!("/v1/platform/tenants/{}/plan", tenant.0),
            headers,
            Some(body),
        )
        .await;
        assert_refused(&r);
    }
    assert_eq!(
        w.state.services.tenants.find(tenant).await.unwrap().plan,
        before
    );
}

async fn approval_of(w: &World, tenant: TenantId) -> bool {
    w.state
        .services
        .apps
        .store()
        .tenant_settings(tenant)
        .await
        .unwrap()
        .is_some_and(|t| t.public_apps_approved)
}

#[tokio::test]
async fn without_sign_in_the_console_is_401() {
    let w = world();
    for uri in ["/v1/platform/access", "/v1/platform/tenants"] {
        let r = call(&w.app, Method::GET, uri, &[], None).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(r.body["error"]["code"], "unauthenticated");
    }
}

#[tokio::test]
async fn a_normal_user_and_a_tenant_owner_get_403() {
    let w = world();
    let mari = sign_in(&w, "mari", "mari@example.test").await;
    let (_, home) = me(&w, &mari).await;
    // Mari owns a team space too; owning it does not let her approve it.
    let team = call(
        &w.app,
        Method::POST,
        "/v1/tenants",
        &mari.headers(),
        Some(json!({ "name": "Garden Club" })),
    )
    .await;
    assert_eq!(team.status, StatusCode::CREATED);
    let team = TenantId(team.body["id"].as_str().unwrap().parse().unwrap());
    for t in [home, team] {
        assert_not_admin(&w, &mari.headers(), t).await;
        assert!(!approval_of(&w, t).await);
    }
    let r = call(
        &w.app,
        Method::GET,
        "/v1/platform/access",
        &mari.headers(),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["platform_admin"], false);
    assert_eq!(
        r.body["sign_in_identity"],
        format!("{}#mari", MemoryOidcClient::ISSUER)
    );
}

#[tokio::test]
async fn an_agent_gets_403_also_when_its_user_is_an_admin() {
    let w = world();
    let neeme = sign_in(&w, ADMIN_SUB, "neeme@example.test").await;
    let (user, home) = me(&w, &neeme).await;
    let ctx = Context {
        tenant: home,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    };
    let agents = &w.state.services.agents;
    let agent = agents
        .register(
            &ctx,
            NewAgent {
                name: "Claude".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Manage,
                    expires_at: None,
                    budget: Default::default(),
                },
            },
        )
        .await
        .unwrap();
    let (_, key) = agents.create_key(&ctx, agent.id, None, None).await.unwrap();
    let token = agents.exchange_key(&key).await.unwrap().access_token;
    let bearer = format!("Bearer {token}");
    let headers = [("authorization", bearer.as_str())];
    assert_not_admin(&w, &headers, home).await;
    let r = call(&w.app, Method::GET, "/v1/platform/access", &headers, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["platform_admin"], false);
    assert!(r.body["sign_in_identity"].is_null());
    assert!(!approval_of(&w, home).await);
}

#[tokio::test]
async fn another_identity_of_the_admin_account_is_not_an_admin() {
    let w = world();
    let google = sign_in(&w, ADMIN_SUB, "neeme@example.test").await;
    // The same verified email from another provider links to the same account (design 4.2).
    let microsoft = sign_in(&w, "neeme-microsoft", "neeme@example.test").await;
    assert_eq!(me(&w, &google).await, me(&w, &microsoft).await);
    let (_, home) = me(&w, &microsoft).await;
    assert_not_admin(&w, &microsoft.headers(), home).await;
    let r = call(
        &w.app,
        Method::GET,
        "/v1/platform/tenants",
        &google.headers(),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn the_admin_approves_with_a_reason_and_the_tenant_sees_the_entry() {
    let w = world();
    let neeme = sign_in(&w, ADMIN_SUB, "neeme@example.test").await;
    let (admin_user, _) = me(&w, &neeme).await;
    let mari = sign_in(&w, "mari", "mari@example.test").await;
    let (_, mari_home) = me(&w, &mari).await;

    let r = call(
        &w.app,
        Method::GET,
        "/v1/platform/access",
        &neeme.headers(),
        None,
    )
    .await;
    assert_eq!(r.body["platform_admin"], true);

    let list = call(
        &w.app,
        Method::GET,
        "/v1/platform/tenants?limit=200",
        &neeme.headers(),
        None,
    )
    .await;
    assert_eq!(list.status, StatusCode::OK, "{:?}", list.body);
    let row = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == mari_home.0.to_string())
        .expect("Mari's space is listed")
        .clone();
    assert_eq!(
        row["app_approval"],
        json!({ "public_apps": false, "custom_domains": false })
    );
    assert!(list.body["next_cursor"].is_null());

    // The CSRF check holds for the console too.
    let r = call(
        &w.app,
        Method::PATCH,
        &format!("/v1/platform/tenants/{}/app-approval", mari_home.0),
        &[("cookie", &neeme.cookie)],
        Some(approve("checked")),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(!approval_of(&w, mari_home).await);

    // A body without a reason, or with an unknown field: 422, nothing changes.
    for bad in [
        json!({ "public_apps": true }),
        json!({ "public_apps": true, "reason": "x", "plan": "pro" }),
    ] {
        let r = call(
            &w.app,
            Method::PATCH,
            &format!("/v1/platform/tenants/{}/app-approval", mari_home.0),
            &neeme.headers(),
            Some(bad),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", r.body);
    }
    assert!(!approval_of(&w, mari_home).await);
    let r = call(
        &w.app,
        Method::PATCH,
        &format!("/v1/platform/tenants/{}/app-approval", uuid::Uuid::now_v7()),
        &neeme.headers(),
        Some(approve("checked")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    let [cookie, csrf] = neeme.headers();
    let r = call(
        &w.app,
        Method::PATCH,
        &format!("/v1/platform/tenants/{}/app-approval", mari_home.0),
        &[cookie, csrf, ("user-agent", "AdminBrowser/1.0")],
        Some(approve("Landscape studio, checked the site")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["app_approval"]["public_apps"], true);
    assert_eq!(r.body["app_approval"]["custom_domains"], false);
    assert!(approval_of(&w, mari_home).await);

    // Mari's own API shows the approval, and her audit log has the entry.
    let t = call(
        &w.app,
        Method::GET,
        &format!("/v1/tenants/{}", mari_home.0),
        &mari.headers(),
        None,
    )
    .await;
    assert_eq!(t.body["app_approval"]["public_apps"], true);
    let audit = call(
        &w.app,
        Method::GET,
        &format!("/v1/tenants/{}/audit?action=platform.", mari_home.0),
        &mari.headers(),
        None,
    )
    .await;
    assert_eq!(audit.status, StatusCode::OK, "{:?}", audit.body);
    let items = audit.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    let e = &items[0];
    assert_eq!(e["action"], "platform.app_approval_changed");
    assert_eq!(e["actor"]["kind"], "user");
    assert_eq!(e["actor"]["id"], admin_user.0.to_string());
    assert_eq!(e["target_type"], "tenant");
    assert_eq!(e["target_id"], mari_home.0.to_string());
    assert_eq!(e["data"]["reason"], "Landscape studio, checked the site");
    assert_eq!(e["data"]["public_apps"], true);
    assert_eq!(e["data"]["before"]["public_apps"], false);
    // The entry holds no personal data of the admin beyond the actor: no client IP, no user
    // agent (one was sent), no sign-in identity.
    assert!(e.get("ip").is_none_or(|v| v.is_null()), "{e:?}");
    assert!(e.get("user_agent").is_none_or(|v| v.is_null()), "{e:?}");
    assert!(e["data"].get("by").is_none(), "{e:?}");
    assert!(!e.to_string().contains(ADMIN_SUB), "{e:?}");
    assert!(!e.to_string().contains("AdminBrowser"), "{e:?}");

    // Revoke.
    let r = call(
        &w.app,
        Method::PATCH,
        &format!("/v1/platform/tenants/{}/app-approval", mari_home.0),
        &neeme.headers(),
        Some(json!({ "public_apps": false, "reason": "abuse report" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!approval_of(&w, mari_home).await);
    let one = call(
        &w.app,
        Method::GET,
        &format!("/v1/platform/tenants/{}", mari_home.0),
        &neeme.headers(),
        None,
    )
    .await;
    assert_eq!(one.body["app_approval"]["public_apps"], false);
}

#[tokio::test]
async fn a_bad_cursor_is_400_and_pages_follow_each_other() {
    let w = world();
    let neeme = sign_in(&w, ADMIN_SUB, "neeme@example.test").await;
    for n in 0..3 {
        sign_in(&w, &format!("user{n}"), &format!("user{n}@example.test")).await;
    }
    let r = call(
        &w.app,
        Method::GET,
        "/v1/platform/tenants?cursor=nope",
        &neeme.headers(),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let first = call(
        &w.app,
        Method::GET,
        "/v1/platform/tenants?limit=2",
        &neeme.headers(),
        None,
    )
    .await;
    assert_eq!(first.body["items"].as_array().unwrap().len(), 2);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let rest = call(
        &w.app,
        Method::GET,
        &format!("/v1/platform/tenants?cursor={cursor}&limit=200"),
        &neeme.headers(),
        None,
    )
    .await;
    assert_eq!(rest.body["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn an_idempotency_key_never_replays_an_admin_answer_to_another_credential() {
    let w = world();
    let neeme = sign_in(&w, ADMIN_SUB, "neeme@example.test").await;
    let (user, home) = me(&w, &neeme).await;
    let uri = format!("/v1/platform/tenants/{}/app-approval", home.0);
    let body = approve("mine, checked");
    let key = "key-admin-1-replay";
    let mut headers = neeme.headers().to_vec();
    headers.push(("idempotency-key", key));
    let r = call(&w.app, Method::PATCH, &uri, &headers, Some(body.clone())).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    // The same user with a bearer token, the same key and body: refused, not replayed.
    let token =
        ruum_core::identity::issue_user_token(w.state.services.tokens.as_ref(), user, 300).unwrap();
    let bearer = format!("Bearer {token}");
    let r = call(
        &w.app,
        Method::PATCH,
        &uri,
        &[("authorization", bearer.as_str()), ("idempotency-key", key)],
        Some(body.clone()),
    )
    .await;
    assert_refused(&r);
    // And the user's other identity, with the same key.
    let microsoft = sign_in(&w, "neeme-microsoft", "neeme@example.test").await;
    let mut headers = microsoft.headers().to_vec();
    headers.push(("idempotency-key", key));
    let r = call(&w.app, Method::PATCH, &uri, &headers, Some(body)).await;
    assert_refused(&r);
}

fn row_of(list: &Res, tenant: TenantId) -> &Value {
    list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == tenant.0.to_string())
        .expect("the space is listed")
}

/// Card ADMIN-2 (backlog P-151): two personal spaces of people with the same name differ by the
/// owner's email, the space ID and the owner's user ID; and the spaces have the plain name.
#[tokio::test]
async fn two_personal_spaces_with_the_same_name_are_told_apart() {
    let w = world();
    let admin = sign_in(&w, ADMIN_SUB, "admin@example.test").await;
    let one = sign_in_named(&w, "neeme-1", "neeme@praks.example", "Neeme Praks").await;
    let two = sign_in_named(&w, "neeme-2", "neeme@work.example", "Neeme Praks").await;
    let (u1, t1) = me(&w, &one).await;
    let (u2, t2) = me(&w, &two).await;
    assert_ne!(t1, t2);

    let list = call(
        &w.app,
        Method::GET,
        "/v1/platform/tenants?limit=200",
        &admin.headers(),
        None,
    )
    .await;
    assert_eq!(list.status, StatusCode::OK, "{:?}", list.body);
    let (r1, r2) = (row_of(&list, t1), row_of(&list, t2));
    for (r, u, email) in [
        (r1, u1, "neeme@praks.example"),
        (r2, u2, "neeme@work.example"),
    ] {
        assert_eq!(r["name"], "Neeme Praks", "the plain name (P-152)");
        assert_eq!(r["kind"], "personal");
        assert_eq!(r["owner_count"], 1);
        assert_eq!(
            r["owners"],
            json!([{
                "user_id": u.0.to_string(),
                "display_name": "Neeme Praks",
                "email": email,
            }])
        );
        assert!(r.as_object().unwrap().contains_key("app_slug"));
    }
    assert_ne!(r1["owners"][0]["email"], r2["owners"][0]["email"]);

    // One space, and the answer of a change, carry the owners too.
    let r = call(
        &w.app,
        Method::GET,
        &format!("/v1/platform/tenants/{}", t1.0),
        &admin.headers(),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["owners"][0]["email"], "neeme@praks.example");
    let r = call(
        &w.app,
        Method::PATCH,
        &format!("/v1/platform/tenants/{}/app-approval", t2.0),
        &admin.headers(),
        Some(approve("known person")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["owners"][0]["email"], "neeme@work.example");
    assert_eq!(r.body["owner_count"], 1);
    assert!(
        r.body["app_slug"]
            .as_str()
            .is_some_and(|s| s.starts_with("ws-"))
    );
}

/// Card ADMIN-2: a team space lists its owners (the earliest first) and their number.
#[tokio::test]
async fn a_team_space_lists_its_owners() {
    let w = world();
    let admin = sign_in(&w, ADMIN_SUB, "admin@example.test").await;
    let mari = sign_in_named(&w, "mari", "mari@example.test", "Mari Tamm").await;
    let team = call(
        &w.app,
        Method::POST,
        "/v1/tenants",
        &mari.headers(),
        Some(json!({ "name": "Garden Club" })),
    )
    .await;
    assert_eq!(team.status, StatusCode::CREATED);
    let team = TenantId(team.body["id"].as_str().unwrap().parse().unwrap());
    let r = call(
        &w.app,
        Method::GET,
        &format!("/v1/platform/tenants/{}", team.0),
        &admin.headers(),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["kind"], "team");
    assert_eq!(r.body["owner_count"], 1);
    assert_eq!(r.body["owners"][0]["display_name"], "Mari Tamm");
    assert_eq!(r.body["owners"][0]["email"], "mari@example.test");
}

/// Card ADMIN-2: a normal user, a tenant owner and an agent never read another owner's email:
/// the console refuses them, and the answers of the main API they get do not hold it.
#[tokio::test]
async fn only_platform_admins_read_another_owners_email() {
    const SECRET_EMAIL: &str = "hidden-owner@example.test";
    let w = world();
    let hidden = sign_in_named(&w, "hidden", SECRET_EMAIL, "Hidden Owner").await;
    let (_, hidden_home) = me(&w, &hidden).await;
    // A normal user (with only a personal space).
    let mari = sign_in(&w, "mari", "mari@example.test").await;
    // A tenant owner (owns a team space too).
    let jaan = sign_in(&w, "jaan", "jaan@example.test").await;
    let (jaan_user, jaan_home) = me(&w, &jaan).await;
    let team = call(
        &w.app,
        Method::POST,
        "/v1/tenants",
        &jaan.headers(),
        Some(json!({ "name": "Jaan's team" })),
    )
    .await;
    assert_eq!(team.status, StatusCode::CREATED);
    // An agent of the tenant owner.
    let ctx = Context {
        tenant: jaan_home,
        actor: Actor::user(jaan_user),
        scope: None,
        idempotency_key: None,
    };
    let agents = &w.state.services.agents;
    let agent = agents
        .register(
            &ctx,
            NewAgent {
                name: "Helper".into(),
                description: None,
                scope: AgentScope {
                    subtree: None,
                    max_role: Role::Manage,
                    expires_at: None,
                    budget: Default::default(),
                },
            },
        )
        .await
        .unwrap();
    let (_, key) = agents.create_key(&ctx, agent.id, None, None).await.unwrap();
    let token = agents.exchange_key(&key).await.unwrap().access_token;
    let bearer = format!("Bearer {token}");

    let callers: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("normal user", mari.headers().to_vec()),
        ("tenant owner", jaan.headers().to_vec()),
        ("agent", vec![("authorization", bearer.as_str())]),
    ];
    for (who, headers) in &callers {
        assert_not_admin(&w, headers, hidden_home).await;
        for uri in [
            "/v1/platform/tenants".to_string(),
            "/v1/platform/tenants?limit=200".to_string(),
            format!("/v1/platform/tenants/{}", hidden_home.0),
            "/v1/platform/access".to_string(),
            "/v1/tenants".to_string(),
            format!("/v1/tenants/{}", hidden_home.0),
            format!("/v1/tenants/{}/members", hidden_home.0),
            "/v1/me".to_string(),
        ] {
            let r = call(&w.app, Method::GET, &uri, headers, None).await;
            assert!(
                !r.body.to_string().contains(SECRET_EMAIL),
                "{who} read the email through {uri}: {:?}",
                r.body
            );
        }
    }
}

async fn plan_of(w: &World, tenant: TenantId) -> String {
    serde_json::to_value(w.state.services.tenants.find(tenant).await.unwrap().plan)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

fn agent_named(name: &str) -> NewAgent {
    NewAgent {
        name: name.into(),
        description: None,
        scope: AgentScope {
            subtree: None,
            max_role: Role::Manage,
            expires_at: None,
            budget: Default::default(),
        },
    }
}

/// Card PLAN-ADMIN: the admin sets a plan with a reason; the limit applies at once, the space
/// sees the entry in its activity log, other spaces see nothing; a smaller plan is refused over
/// a limit and needs the confirmation of its lower limits.
#[tokio::test]
async fn the_admin_sets_a_plan_and_only_that_tenant_sees_the_entry() {
    let w = world();
    let neeme = sign_in(&w, ADMIN_SUB, "neeme@example.test").await;
    let (admin_user, _) = me(&w, &neeme).await;
    let mari = sign_in(&w, "mari", "mari@example.test").await;
    let (mari_user, mari_home) = me(&w, &mari).await;
    let jaan = sign_in(&w, "jaan", "jaan@example.test").await;
    let (_, jaan_home) = me(&w, &jaan).await;
    let uri = format!("/v1/platform/tenants/{}/plan", mari_home.0);
    assert_eq!(plan_of(&w, mari_home).await, "free");

    // Mari owns her space, but the plan is not hers to set.
    assert_not_admin(&w, &mari.headers(), mari_home).await;

    // The CSRF check holds.
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &[("cookie", &neeme.cookie)],
        Some(json!({ "plan": "personal", "reason": "x" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Bad bodies: 422 (400 for no JSON), nothing changes.
    for bad in [
        json!({ "plan": "personal" }),
        json!({ "plan": "pro", "reason": "x" }),
        json!({ "plan": "personal", "reason": "x", "public_apps": true }),
        json!({ "plan": "personal", "reason": "  " }),
        json!({ "reason": "x" }),
    ] {
        let r = call(
            &w.app,
            Method::PUT,
            &uri,
            &neeme.headers(),
            Some(bad.clone()),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {:?}",
            r.body
        );
    }
    // An admin's body over the console's limit: 413.
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "personal", "reason": "x".repeat(20 * 1024) })),
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{:?}", r.body);
    let r = call(
        &w.app,
        Method::PUT,
        &format!("/v1/platform/tenants/{}/plan", uuid::Uuid::now_v7()),
        &neeme.headers(),
        Some(json!({ "plan": "personal", "reason": "x" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(plan_of(&w, mari_home).await, "free");

    // Free allows two agents.
    let ctx = Context {
        tenant: mari_home,
        actor: Actor::user(mari_user),
        scope: None,
        idempotency_key: None,
    };
    let agents = &w.state.services.agents;
    let first = agents.register(&ctx, agent_named("one")).await.unwrap();
    agents.register(&ctx, agent_named("two")).await.unwrap();
    assert!(agents.register(&ctx, agent_named("three")).await.is_err());

    // Upgrade: only the version count per file gets lower (Free has none), so the change
    // needs the confirmation; then it applies at once.
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "personal", "reason": "Paying customer" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.body);
    assert_eq!(r.body["error"]["hint"], "plan_lower_limits");
    assert_eq!(
        r.body["error"]["details"]["lower"],
        json!([{ "limit": "version_count", "from": null, "to": 100 }])
    );
    assert_eq!(plan_of(&w, mari_home).await, "free");
    let confirmation = r.body["error"]["details"]["confirmation"].clone();
    assert!(confirmation.is_string(), "{:?}", r.body);
    // A made-up confirmation confirms nothing: the same refusal again.
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "personal", "reason": "Paying customer", "confirmation": "yes" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.body);
    assert_eq!(r.body["error"]["hint"], "plan_lower_limits");
    assert_eq!(r.body["error"]["details"]["confirmation"], confirmation);
    // The old boolean of the first draft of the contract is an unknown field.
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "personal", "reason": "Paying customer", "confirm_lower_limits": true })),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", r.body);
    assert_eq!(plan_of(&w, mari_home).await, "free");
    let [cookie, csrf] = neeme.headers();
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &[cookie, csrf, ("user-agent", "AdminBrowser/1.0")],
        Some(json!({ "plan": "personal", "reason": "Paying customer", "confirmation": confirmation })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["plan"], "personal");
    assert_eq!(r.body["id"], mari_home.0.to_string());
    agents.register(&ctx, agent_named("three")).await.unwrap();
    let limits = call(
        &w.app,
        Method::GET,
        &format!("/v1/tenants/{}/limits", mari_home.0),
        &mari.headers(),
        None,
    )
    .await;
    assert_eq!(limits.status, StatusCode::OK, "{:?}", limits.body);
    assert_eq!(limits.body["plan"], "personal");
    assert_eq!(limits.body["limits"]["agents"], 10);
    // `Usage.apps` (card I-8) is there for a space without apps too.
    let apps = &limits.body["usage"]["apps"];
    assert_eq!(apps["apps"], 0);
    assert_eq!(apps["storage_bytes"], 0);
    // The days that the privacy notice of an app names (card CONSENT-1).
    assert_eq!(limits.body["limits"]["apps"]["telemetry_days"], 14);
    assert_eq!(plan_of(&w, jaan_home).await, "free", "another space stays");

    // Mari's activity log has the entry; Jaan's has none.
    let audit = call(
        &w.app,
        Method::GET,
        &format!("/v1/tenants/{}/audit?action=platform.", mari_home.0),
        &mari.headers(),
        None,
    )
    .await;
    assert_eq!(audit.status, StatusCode::OK, "{:?}", audit.body);
    let items = audit.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    let e = &items[0];
    assert_eq!(e["action"], "platform.plan_changed");
    assert_eq!(e["actor"]["id"], admin_user.0.to_string());
    assert_eq!(e["target_id"], mari_home.0.to_string());
    assert_eq!(e["data"]["before"], "free");
    assert_eq!(e["data"]["after"], "personal");
    assert_eq!(e["data"]["reason"], "Paying customer");
    assert!(e.get("ip").is_none_or(|v| v.is_null()), "{e:?}");
    assert!(e.get("user_agent").is_none_or(|v| v.is_null()), "{e:?}");
    assert!(!e.to_string().contains(ADMIN_SUB), "{e:?}");
    assert!(!e.to_string().contains("AdminBrowser"), "{e:?}");
    let theirs = call(
        &w.app,
        Method::GET,
        &format!("/v1/tenants/{}/audit?action=platform.", jaan_home.0),
        &jaan.headers(),
        None,
    )
    .await;
    assert_eq!(theirs.status, StatusCode::OK);
    assert_eq!(theirs.body["items"], json!([]));
    // Mari cannot read Jaan's log, nor Jaan Mari's (the entry stays in its tenant).
    let cross = call(
        &w.app,
        Method::GET,
        &format!("/v1/tenants/{}/audit?action=platform.", mari_home.0),
        &jaan.headers(),
        None,
    )
    .await;
    assert!(
        !cross.body.to_string().contains("Paying customer"),
        "{:?}",
        cross.body
    );
    assert_ne!(cross.status, StatusCode::OK);

    // Back to free with three agents: refused, confirmed or not, with what is over.
    for confirm in [json!(null), json!("anything")] {
        let r = call(
            &w.app,
            Method::PUT,
            &uri,
            &neeme.headers(),
            Some(json!({ "plan": "free", "reason": "ended", "confirmation": confirm })),
        )
        .await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.body);
        assert_eq!(r.body["error"]["code"], "conflict");
        assert_eq!(r.body["error"]["hint"], "plan_over_limits");
        assert_eq!(
            r.body["error"]["details"]["over"],
            json!([{ "limit": "agents", "used": 3, "max": 2 }])
        );
    }
    assert_eq!(plan_of(&w, mari_home).await, "personal");
    // Two agents: the lower limits first, then the confirmed change.
    agents.set_disabled(&ctx, first.id, true).await.unwrap();
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "free", "reason": "ended" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{:?}", r.body);
    assert_eq!(r.body["error"]["hint"], "plan_lower_limits");
    let lower = r.body["error"]["details"]["lower"].as_array().unwrap();
    assert!(
        lower
            .iter()
            .any(|l| l["limit"] == "apps" && l["from"] == 10 && l["to"] == 3),
        "{lower:?}"
    );
    assert_eq!(plan_of(&w, mari_home).await, "personal");
    let confirmation = r.body["error"]["details"]["confirmation"].clone();
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "free", "reason": "ended", "confirmation": confirmation })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(plan_of(&w, mari_home).await, "free");
    // The same plan again is a safe retry: 200, no new entry.
    let r = call(
        &w.app,
        Method::PUT,
        &uri,
        &neeme.headers(),
        Some(json!({ "plan": "free", "reason": "ended" })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let audit = call(
        &w.app,
        Method::GET,
        &format!(
            "/v1/tenants/{}/audit?action=platform.plan_changed",
            mari_home.0
        ),
        &mari.headers(),
        None,
    )
    .await;
    let items = audit.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0]["data"]["after"], "free");
    assert!(
        items[0]["data"]["lower_limits"]
            .as_array()
            .is_some_and(|l| !l.is_empty())
    );
}
