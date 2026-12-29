//! The T-6 world of the gateway (card G-1a; `crates/ruum-testkit/src/gateway/`, plan seam 4): it
//! starts `ruum-gateway` in process against the in-memory core and runs every T-6 case.
//!
//! - The core: `ruum-api` with in-memory services. Its public router (the platform side of the
//!   sign-in, `GET /v1/me`) and its internal router (the gateway's internal API) listen on
//!   127.0.0.1, so the gateway and the world talk to them over HTTP, as in production.
//! - The gateway: [`ruum_gateway::Gateway`] on its own 127.0.0.1 listener, with the in-memory
//!   host lookup (the world records each host as the SQL function would answer it; the function
//!   itself has its own Postgres tests in `tests/host_lookup_pg.rs`), the in-memory static sites
//!   and the core's internal API.
//! - Seeding goes through the core's stores: team tenants with exact slugs, people with a platform
//!   account (guests, without any right on an app), apps through `createApp`, deployments through
//!   the store, grants as tuples of the graph, app roles through B-2's `addAppRoleGrant` and
//!   `removeAppRoleGrant` (every seeded deployment declares the roles `member` and `approver`),
//!   agents through the agent store.
//! - The world tells the gateway when a host changes (a new live deployment, a reused host), as
//!   the journal feed does in production.
//! - Card G-1b: sandbox deployments (`seed_node_deployment`) run in the memory driver behind the
//!   core's `SandboxDirectory`; each running instance answers on its own port as the case's echo
//!   app ([`support`]).

mod support;

use support::*;

use ruum_testkit::gateway::{self, Access, AgentAudience, Env, GatewayWorld, Req};
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

/// Every T-6 case with the G-1a world: none fails, none reports planned (the world is there),
/// and a case is pending only when `PENDING` lists it for a later card (the world itself
/// answers pending for no step: B-2's app roles are merged, P-68).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t6_gateway_cases_pass_with_the_g1a_world() {
    let cases = gateway::gateway_cases();
    let rows = gateway::run_gateway_cases(&cases, Some(make())).await;
    let (text, ok) = gateway::render("gateway (G-1a world, in-memory core)", &rows);
    println!("{text}");
    assert!(ok, "{text}");
    for (name, o) in &rows {
        assert!(
            !matches!(o, gateway::Outcome::Planned(_)),
            "{name} is planned with the G-1a world: {o:?}"
        );
        assert!(
            !matches!(o, gateway::Outcome::Pending(_)) || gateway::pending_reason(name).is_some(),
            "{name} is pending with the G-1a world, but PENDING does not list it: {o:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The state of the code flow (card G-1a "Acceptance tests": expired, replayed, another host, a
// return_to off the origin) and the platform side of the app audience.
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_works_once_and_returns_to_its_path() {
    let w = World::new().await.unwrap();
    let (_, _, u, host) = app_scene(&w).await;
    let (target, nonce) = code_for(&w, &u, &host).await;
    let cookie = format!("__Host-ruum_auth={nonce}");
    let first = w.gateway_get(&host, &target, Some(&cookie)).await.unwrap();
    assert_eq!(first.status, 302);
    assert_eq!(first.header("location"), Some("/docs?a=1"));
    assert!(has_session(&first));
    let again = w.gateway_get(&host, &target, Some(&cookie)).await.unwrap();
    assert_eq!(again.status, 400, "a replayed code");
    assert!(!has_session(&again));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_needs_its_host_and_the_browsers_nonce() {
    let w = World::new().await.unwrap();
    let (t, _, u, host) = app_scene(&w).await;
    let b = w.seed_app(&t, "orchard", Access::Platform).await.unwrap();
    let bd = w
        .seed_deployment(
            &b,
            Env::Live,
            &gateway::files(&[("index.html", b"b")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&b, &bd).await.unwrap();
    let other = format!("orchard.acme.{APPS_DOMAIN}");
    // Another host.
    let (target, nonce) = code_for(&w, &u, &host).await;
    let r = w
        .gateway_get(&other, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    assert_eq!(r.status, 400, "a state of another host");
    assert!(!has_session(&r));
    // Without the browser's nonce, or with another one.
    let (target, _) = code_for(&w, &u, &host).await;
    for cookie in [
        None,
        Some("__Host-ruum_auth=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
    ] {
        let r = w.gateway_get(&host, &target, cookie).await.unwrap();
        assert_eq!(r.status, 400, "{cookie:?}");
        assert!(!has_session(&r));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_state_is_refused() {
    let w = World::new().await.unwrap();
    let (_, _, u, host) = app_scene(&w).await;
    let (target, nonce) = code_for(&w, &u, &host).await;
    let url = url::Url::parse(&format!("https://{host}{target}")).unwrap();
    let code = url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.to_string())
        .unwrap();
    let state = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.to_string())
        .unwrap();
    // The same claims, sealed with a time in the past.
    let claims = {
        use base64::Engine as _;
        let p = state.split('.').nth(1).unwrap();
        let v: serde_json::Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(p)
                .unwrap(),
        )
        .unwrap();
        v["v"].clone()
    };
    let expired = w.gw.tokens.seal(&claims, -5).unwrap();
    let target = format!("/.ruum/v1/auth/callback?code={code}&state={expired}");
    let r = w
        .gateway_get(&host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    assert_eq!(r.status, 400);
    assert!(!has_session(&r));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_platform_side_checks_the_app_and_the_session() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let secret = w
        .platform_session(World::user_id(&u).unwrap())
        .await
        .unwrap();
    let start = w
        .gateway_get(&host, "/.ruum/v1/auth/start", None)
        .await
        .unwrap();
    let login = url::Url::parse(start.header("location").unwrap()).unwrap();
    let params: HashMap<String, String> = login.query_pairs().into_owned().collect();
    let send = |q: Vec<(&str, String)>, session: bool| {
        let mut url = login.clone();
        url.query_pairs_mut().clear().extend_pairs(q);
        let mut req = w.http.get(url);
        if session {
            req = req.header("cookie", format!("ruum_session={secret}"));
        }
        req.send()
    };
    let base = |k: &str| (k.to_string(), params[k].clone());
    // Each wrong value gets the same 400.
    let unknown = Uuid::now_v7().to_string();
    for (what, q) in [
        (
            "another tenant",
            vec![("app_tenant", unknown.clone()), ("app_id", a.id.clone())],
        ),
        (
            "another app",
            vec![("app_tenant", t.id.clone()), ("app_id", unknown.clone())],
        ),
    ] {
        let mut all: Vec<(&str, String)> = q;
        for k in ["app_deployment", "app_state"] {
            all.push((k, base(k).1));
        }
        let r = send(all, true).await.unwrap();
        assert_eq!(r.status().as_u16(), 400, "{what}");
        assert!(r.headers().get("location").is_none(), "{what}");
    }
    let mut bad_state: Vec<(&str, String)> = ["app_tenant", "app_id", "app_deployment"]
        .iter()
        .map(|k| (*k, params[*k].clone()))
        .collect();
    bad_state.push(("app_state", "not a state".into()));
    assert_eq!(send(bad_state, true).await.unwrap().status().as_u16(), 400);
    // Without a platform session: the normal sign-in first, never the app's callback.
    let all: Vec<(&str, String)> = ["app_tenant", "app_id", "app_deployment", "app_state"]
        .iter()
        .map(|k| (*k, params[*k].clone()))
        .collect();
    let r = send(all, false).await.unwrap();
    assert_eq!(r.status().as_u16(), 302);
    let loc = r.headers()["location"].to_str().unwrap().to_string();
    assert!(!loc.contains(".ruum/v1/auth/callback"), "{loc}");
    assert!(!loc.contains("code="), "{loc}");
}

/// The request path only selects an entry of the deployment's own site index: it never names a
/// deployment, an index or a file object (plan seam 1; card G-1a "Static files").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_path_never_chooses_the_object() {
    let w = World::new().await.unwrap();
    let (_, a, u, host) = app_scene(&w).await;
    let other = w
        .seed_deployment(
            &a,
            Env::Preview,
            &gateway::files(&[("secret.txt", b"T6-SECRET-OF-ANOTHER-DEPLOYMENT")]),
            None,
        )
        .await
        .unwrap();
    let (target, nonce) = code_for(&w, &u, &host).await;
    let cb = w
        .gateway_get(&host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    let session = format!(
        "__Host-ruum_app={}",
        cookie_value(&cb, "__Host-ruum_app").unwrap()
    );
    let ok = w
        .gateway_get(&host, "/index.html", Some(&session))
        .await
        .unwrap();
    assert_eq!(ok.status, 200);
    let hash = blake3::hash(b"T6-SECRET-OF-ANOTHER-DEPLOYMENT")
        .to_hex()
        .to_string();
    for target in [
        format!("/{}/secret.txt", other.id),
        format!("/sites/{}.json", other.id),
        format!("/files/{hash}"),
        format!("/{hash}"),
        "/secret.txt".to_string(),
    ] {
        let r = w.gateway_get(&host, &target, Some(&session)).await.unwrap();
        assert_eq!(r.status, 404, "{target}");
        assert!(!r.text().contains("T6-SECRET"), "{target}");
    }
}

/// Two `Authorization` headers get `400` and reach nothing: an app's own `Basic` value in front
/// cannot carry a platform token past the check to the app (review-g1a 2; decision 0006-10,
/// `gateway.openapi.yaml` "The check of every request" 3). One header of the app's own scheme
/// still passes, and one platform token alone gets `401`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_authorization_header_never_passes() {
    let w = World::new().await.unwrap();
    let (_, a, u, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();
    let (target, nonce) = code_for(&w, &u, &host).await;
    let cb = w
        .gateway_get(&host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    let session = format!(
        "__Host-ruum_app={}",
        cookie_value(&cb, "__Host-ruum_app").unwrap()
    );
    let api = w.agent_token(&u, AgentAudience::Api).await.unwrap();
    let platform = format!("Bearer {}", api.expose());
    let addr = w.gateway;
    let send = |values: Vec<String>| {
        let mut req = Req::get(&host, "/").header("Cookie", &session);
        for v in &values {
            req = req.header("Authorization", v);
        }
        async move { gateway::http::send(addr, &req, Duration::from_secs(20)).await }
    };
    let basic = "Basic YXBwOnQ2b3du".to_string();
    // One value of the app's own scheme: forwarded with the session.
    let r = send(vec![basic.clone()]).await.unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(echo.hits(), 1);
    // One platform token alone: 401.
    let r = send(vec![platform.clone()]).await.unwrap();
    assert_eq!(r.status, 401);
    // Two values, in either order: 400, and the app sees nothing.
    for (what, values) in [
        ("basic first", vec![basic.clone(), platform.clone()]),
        ("token first", vec![platform.clone(), basic.clone()]),
        ("two of the app's own", vec![basic.clone(), basic.clone()]),
    ] {
        let r = send(values).await.unwrap();
        assert_eq!(r.status, 400, "{what}");
        assert!(!r.text().contains(api.expose()), "{what}");
    }
    assert_eq!(
        echo.hits(),
        1,
        "a request with two Authorization headers reached the app"
    );
    assert!(
        echo.seen()
            .iter()
            .all(|s| s.headers.iter().all(|(_, v)| !v.contains(api.expose()))),
        "the platform token reached the app"
    );
}

// ---------------------------------------------------------------------------------------------
// Public projects (card V-1a, T-199).
// ---------------------------------------------------------------------------------------------

/// Signs `user` in on `host` and returns the app session cookie, or `None` when the sign-in
/// does not end with a session (the platform refused, or the callback set none).
/// The actor and the `roles` claim of the user token that the gateway sends upstream for one
/// request of `host` (card PUBROLE-1).
async fn roles_for(
    w: &World,
    h: &str,
    app_uuid: &str,
    cookie: Option<&str>,
) -> (String, Vec<String>) {
    let r = w.gateway_get(h, "/", cookie).await.unwrap();
    assert_eq!(r.status, 200, "request to {h} failed: {}", r.status);
    let echoed = gateway::echoed("public_role check", &r).unwrap();
    let hdrs = gateway::echoed_header(&echoed, "ruum-user");
    assert_eq!(hdrs.len(), 1);
    use ruum_testkit::gateway::token::{Expect, verify_user_token};
    let claims = verify_user_token(
        &hdrs[0],
        &w.gw.tokens.jwks(),
        &Expect::live(ISSUER, app_uuid),
    )
    .expect("Ruum-User token must verify");
    let roles: Vec<String> = claims["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    (claims["actor"].as_str().unwrap().to_string(), roles)
}

async fn try_sign_in(w: &World, user: &gateway::User, host: &str) -> Option<String> {
    let start = w
        .gateway_get(host, "/.ruum/v1/auth/start", None)
        .await
        .unwrap();
    let nonce = cookie_value(&start, "__Host-ruum_auth")?;
    let login = start.header("location")?.to_string();
    let back = w.platform_authorize(user, &login).await.ok()?;
    let back = url::Url::parse(&back).ok()?;
    if back.path() != "/.ruum/v1/auth/callback" {
        return None;
    }
    let target = format!("{}?{}", back.path(), back.query().unwrap_or(""));
    let cb = w
        .gateway_get(host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    cookie_value(&cb, "__Host-ruum_app")
        .filter(|v| !v.is_empty())
        .map(|v| format!("__Host-ruum_app={v}"))
}

/// Moves the app into a new project folder of its tenant and publishes it there with audience
/// `signed_in`. Returns the project folder.
async fn publish_signed_in(
    w: &World,
    ctx: &ruum_core::Context,
    app_id: ruum_core::NodeId,
) -> ruum_core::NodeId {
    use ruum_core::publication::{Audience, ItemKind, PublicationItem, UpdatePublicationRequest};

    let services = &w.state.services;
    let tid = ctx.tenant;
    let root = services.tenants.find(tid).await.unwrap().root_node_id;
    let project = services
        .nodes
        .create(
            ctx,
            ruum_core::nodes::NewNode {
                parent_id: root,
                name: format!("Project {}", Uuid::now_v7().simple()),
                kind: ruum_core::nodes::NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: ruum_core::nodes::OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    services
        .nodes
        .move_node(
            ctx,
            app_id,
            ruum_core::nodes::MoveRequest {
                parent_id: project,
                name: None,
                on_conflict: ruum_core::nodes::OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
    services
        .publications
        .update(
            ctx,
            project,
            UpdatePublicationRequest {
                audience: Audience::SignedIn,
                items: vec![PublicationItem {
                    node_id: app_id,
                    kind: ItemKind::App,
                    public_schema: None,
                }],
            },
            None,
        )
        .await
        .unwrap();
    project
}

/// Polls the app on `host` with `cookie` until the answer is (`want_page`) or is not the page,
/// within the gateway's revocation bound.
async fn until_page(w: &World, host: &str, cookie: &str, want_page: bool, what: &str) {
    let bound = gateway::cases_access::REVOKE_BOUND;
    let since = std::time::Instant::now();
    loop {
        let r = w
            .gateway_get(host, "/index.html", Some(cookie))
            .await
            .unwrap();
        let page = r.status == 200 && r.text().contains("T6-PUBLISHED");
        if page == want_page {
            if !want_page {
                assert!(!r.text().contains("T6-PUBLISHED"), "{what}");
            }
            return;
        }
        assert!(
            since.elapsed() < bound,
            "{what}: not reached within {bound:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A `signed_in` publication admits signed-in outsiders through `use` alone (the app keeps
/// `access: platform`). When the platform withdraws the tenant's public-apps approval, an
/// outsider's existing session is refused within the cache bound and a new outsider gets no
/// access either (Kimi's independent pass of V-1a, finding 1; T-199).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_approval_closes_a_signed_in_publication_at_the_gateway() {
    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"T6-PUBLISHED")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    // Outsiders: people of another tenant, with no right in acme.
    let other = w.seed_tenant("globex").await.unwrap();
    let early = w.seed_user(&other, "ines").await.unwrap();
    let late = w.seed_user(&other, "olev").await.unwrap();

    // The app goes into a project folder, published with audience signed_in.
    let tid = World::tenant_id(&t).unwrap();
    let ctx = w.owner_ctx(tid).unwrap();
    let services = &w.state.services;
    let app_id = World::node_id(&a.id).unwrap();
    publish_signed_in(&w, &ctx, app_id).await;

    // Before the revocation an outsider signs in and uses the app.
    let session = try_sign_in(&w, &early, &host)
        .await
        .expect("an outsider signs in to a signed_in publication");
    let ok = w
        .gateway_get(&host, "/index.html", Some(&session))
        .await
        .unwrap();
    assert_eq!(ok.status, 200);
    assert!(ok.text().contains("T6-PUBLISHED"));

    w.set_public_approval(&t, false).await.unwrap();

    // The existing session is refused within the cache bound.
    let bound = gateway::cases_access::REVOKE_BOUND;
    let since = std::time::Instant::now();
    loop {
        let r = w
            .gateway_get(&host, "/index.html", Some(&session))
            .await
            .unwrap();
        if !r.text().contains("T6-PUBLISHED") {
            assert_ne!(r.status, 200, "a refusal, not a page");
            break;
        }
        assert!(
            since.elapsed() < bound,
            "the outsider's session kept the app past {bound:?} after the approval was withdrawn"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // A new outsider gets no access: no session, or a session that is refused.
    if let Some(late_session) = try_sign_in(&w, &late, &host).await {
        let r = w
            .gateway_get(&host, "/index.html", Some(&late_session))
            .await
            .unwrap();
        assert_ne!(r.status, 200, "a new outsider after the revocation");
        assert!(!r.text().contains("T6-PUBLISHED"));
    }
    // No outsider has `use` any more.
    for u in [&early, &late] {
        let uid = World::user_id(u).unwrap();
        assert!(
            !services
                .authz
                .check(
                    &ruum_core::authz::SubjectRef::user(uid),
                    "use",
                    &ruum_core::authz::ObjectRef::node(app_id),
                    None,
                )
                .await
                .unwrap()
        );
    }
}

/// The tuple deletion of a revocation can be late: it goes through the outbox, which waits while
/// SpiceDB is down or an older row of the tenant is stuck. The core does not wait for it: with
/// the approval off, a `user:*` grant that is still in the graph admits only members of the
/// tenant (Kimi's independent review of V-1a round 2, finding 1). The test puts the tuple back
/// after the revocation, as a deletion that has not been applied yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revocation_refuses_outsiders_while_the_tuple_deletion_is_pending() {
    use ruum_core::authz::{RelationshipUpdate, SubjectRef, tuples};

    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"T6-PUBLISHED")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let other = w.seed_tenant("globex").await.unwrap();
    let early = w.seed_user(&other, "ines").await.unwrap();
    let late = w.seed_user(&other, "olev").await.unwrap();
    let tid = World::tenant_id(&t).unwrap();
    let ctx = w.owner_ctx(tid).unwrap();
    // A member of acme, who sees the app through the team tree.
    let mari = w.seed_user(&t, "mari").await.unwrap();
    w.state
        .services
        .tenants
        .set_member_role(
            &ctx,
            World::user_id(&mari).unwrap(),
            ruum_core::tenants::MemberRole::Member,
        )
        .await
        .unwrap();

    let services = &w.state.services;
    let app_id = World::node_id(&a.id).unwrap();
    publish_signed_in(&w, &ctx, app_id).await;
    let session = try_sign_in(&w, &early, &host)
        .await
        .expect("an outsider signs in to a signed_in publication");
    let ok = w
        .gateway_get(&host, "/index.html", Some(&session))
        .await
        .unwrap();
    assert_eq!(ok.status, 200);

    w.set_public_approval(&t, false).await.unwrap();
    // The deletion is not applied yet: `user:*` is still in the graph.
    services
        .authz
        .write(vec![RelationshipUpdate::Touch(tuples::public_viewer(
            app_id,
            SubjectRef::any_user(),
        ))])
        .await
        .unwrap();

    let bound = gateway::cases_access::REVOKE_BOUND;
    let since = std::time::Instant::now();
    loop {
        let r = w
            .gateway_get(&host, "/index.html", Some(&session))
            .await
            .unwrap();
        if !r.text().contains("T6-PUBLISHED") {
            assert_ne!(r.status, 200, "a refusal, not a page");
            break;
        }
        assert!(
            since.elapsed() < bound,
            "the outsider's session kept the app past {bound:?} with the stale tuple"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if let Some(late_session) = try_sign_in(&w, &late, &host).await {
        let r = w
            .gateway_get(&host, "/index.html", Some(&late_session))
            .await
            .unwrap();
        assert_ne!(r.status, 200, "a new outsider with the stale tuple");
        assert!(!r.text().contains("T6-PUBLISHED"));
    }
    // A member of the tenant still uses the app.
    let member_session = try_sign_in(&w, &mari, &host)
        .await
        .expect("a member signs in");
    let r = w
        .gateway_get(&host, "/index.html", Some(&member_session))
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(r.text().contains("T6-PUBLISHED"));

    // The approval comes back while the deletion still waits: the closed publication stays
    // closed, so the stale tuple still admits no outsider (Kimi's re-check, finding 1).
    w.set_public_approval(&t, true).await.unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    until_page(&w, &host, &session, false, "re-approved, stale tuple").await;
    if let Some(late_session) = try_sign_in(&w, &late, &host).await {
        until_page(
            &w,
            &host,
            &late_session,
            false,
            "re-approved, a new outsider",
        )
        .await;
    }

    // Published again, the outsider is back; an unpublish whose deletion waits closes it too.
    let project = publish_signed_in(&w, &ctx, app_id).await;
    until_page(&w, &host, &session, true, "published again").await;
    services
        .publications
        .update(
            &ctx,
            project,
            ruum_core::publication::UpdatePublicationRequest {
                audience: ruum_core::publication::Audience::Private,
                items: vec![],
            },
            None,
        )
        .await
        .unwrap();
    services
        .authz
        .write(vec![RelationshipUpdate::Touch(tuples::public_viewer(
            app_id,
            SubjectRef::any_user(),
        ))])
        .await
        .unwrap();
    until_page(&w, &host, &session, false, "unpublished, stale tuple").await;
    until_page(
        &w,
        &host,
        &member_session,
        true,
        "the member after the unpublish",
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// Partner API keys at the gateway edge (card B-3a).
// ---------------------------------------------------------------------------------------------

/// A valid partner API key reaches the live app with `Authorization` stripped, a verified
/// `Ruum-User` token (`actor: partner`, `sub: partner:<key-id>`, `name`, `api`, `scopes`, no
/// roles), no visit cookie, `last_used_at` updated, and per-key rate limiting (`429` with
/// `Retry-After`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partner_key_works_strips_auth_rate_limits_and_updates_last_used() {
    use ruum_core::apps::apis::CreateAppApiKey;
    use ruum_testkit::gateway::token::{Expect, verify_user_token};

    let w = World::new().await.unwrap();
    let (t, a, _, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();

    let (k1_id, k1) = w
        .create_partner_key_with(
            &a,
            CreateAppApiKey {
                name: "ERP sync".into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 2,
                expires_in_days: 30,
            },
        )
        .await
        .unwrap();
    let (_, k2) = w
        .create_partner_key_with(
            &a,
            CreateAppApiKey {
                name: "BI export".into(),
                api: "orders".into(),
                scopes: vec!["orders.write".into()],
                rate_limit_per_minute: 2,
                expires_in_days: 30,
            },
        )
        .await
        .unwrap();

    let send = |secret: &str, path: &str| {
        let req = Req::get(&host, path).header("Authorization", &format!("Bearer {secret}"));
        let addr = w.gateway;
        async move {
            gateway::http::send(addr, &req, Duration::from_secs(20))
                .await
                .unwrap()
        }
    };

    let r1 = send(k1.expose(), "/api/orders").await;
    let v1 = gateway::echoed("partner request 1", &r1).unwrap();
    assert!(
        gateway::echoed_header(&v1, "authorization").is_empty(),
        "Authorization must be stripped before forwarding"
    );
    assert!(
        r1.set_cookies().is_empty(),
        "partner requests must not receive a cookie"
    );
    let user_hdrs = gateway::echoed_header(&v1, "ruum-user");
    assert_eq!(user_hdrs.len(), 1);
    let claims = verify_user_token(
        &user_hdrs[0],
        &w.gw.tokens.jwks(),
        &Expect::live(ISSUER, &a.id),
    )
    .expect("partner Ruum-User token must verify");
    assert_eq!(claims["actor"], "partner");
    assert_eq!(claims["sub"], format!("partner:{k1_id}"));
    assert_eq!(claims["name"], "ERP sync");
    assert_eq!(claims["api"], "orders");
    assert_eq!(claims["scopes"], serde_json::json!(["orders.read"]));
    assert_eq!(claims["roles"], serde_json::json!([]));

    // last_used_at was recorded.
    let tid = World::tenant_id(&t).unwrap();
    let row = w
        .state
        .services
        .apps
        .api_keys()
        .get(tid, k1_id)
        .await
        .unwrap()
        .expect("key row");
    assert!(row.last_used_at.is_some(), "last_used_at should be set");

    // Second request with key 1 hits the limit of 2/min; third is rate-limited (429 + Retry-After).
    let r2 = send(k1.expose(), "/api/orders").await;
    assert_eq!(r2.status, 200);
    let r3 = send(k1.expose(), "/api/orders").await;
    assert_eq!(r3.status, 429);
    let retry_after = r3
        .header("retry-after")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    assert!(
        retry_after >= 1,
        "429 must include a positive Retry-After header"
    );
    assert_eq!(
        echo.hits(),
        2,
        "rate-limited request must not reach the app"
    );

    // A second key on the same app has its own rate limit and still succeeds.
    let r4 = send(k2.expose(), "/api/orders").await;
    assert_eq!(r4.status, 200);
    assert_eq!(echo.hits(), 3);
}

/// Revoking a partner key stops it immediately on the journal event AND within `REVOKE_BOUND`
/// (5 s) by cache expiry alone without manual invalidation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_partner_key_stops_working_on_the_test_hook_and_within_the_ttl() {
    use ruum_core::apps::apis::CreateAppApiKey;
    use ruum_core::journal::EventType;

    let w = World::new().await.unwrap();
    let (t, a, _, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();

    let make_key = |name: &str| {
        w.create_partner_key_with(
            &a,
            CreateAppApiKey {
                name: name.into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            },
        )
    };
    let (k1_id, k1) = make_key("immediate").await.unwrap();
    let (k2_id, k2) = make_key("ttl-bound").await.unwrap();

    let call = |secret: &str| {
        let req =
            Req::get(&host, "/api/orders").header("Authorization", &format!("Bearer {secret}"));
        let addr = w.gateway;
        async move {
            gateway::http::send(addr, &req, Duration::from_secs(20))
                .await
                .unwrap()
        }
    };

    // Warm the gateway cache for both keys.
    assert_eq!(call(k1.expose()).await.status, 200);
    assert_eq!(call(k2.expose()).await.status, 200);
    assert_eq!(echo.hits(), 2);

    // 1. Immediate invalidation on `app.api_key_revoked`.
    w.revoke_partner_key(&a, k1_id).await.unwrap();
    let tid = World::tenant_id(&t).unwrap();
    let app_id = World::node_id(&a.id).unwrap();
    w.gw.on_journal_event(
        tid,
        app_id,
        EventType::AppApiKeyRevoked,
        &serde_json::json!({ "credential_id": k1_id }),
    );
    let r = call(k1.expose()).await;
    assert_eq!(r.status, 401, "revoked key must stop immediately on event");
    assert_eq!(echo.hits(), 2);

    // 2. Worst-case cache expiry without push invalidation: bounded by REVOKE_BOUND (5 s).
    w.revoke_partner_key(&a, k2_id).await.unwrap();
    let start = std::time::Instant::now();
    let bound = gateway::cases_access::REVOKE_BOUND;
    let mut refused = false;
    while start.elapsed() <= bound {
        let r = call(k2.expose()).await;
        if r.status == 401 {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        refused,
        "revoked partner key kept working past REVOKE_BOUND ({bound:?})"
    );
}

/// Expired keys, preview hosts, another app in the same tenant, and another tenant's app are all
/// refused and never reach the upstream app; cross-tenant refusal is indistinguishable from an
/// unknown key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_or_preview_or_cross_app_or_cross_tenant_partner_key_is_refused() {
    let w = World::new().await.unwrap();
    let (t_a, app_a, _, host_a) = app_scene(&w).await;
    let live_a = w
        .seed_deployment(
            &app_a,
            Env::Live,
            &gateway::files(&[("index.html", b"a")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_a, &live_a).await.unwrap();
    let echo_a = gateway::Echo::start().await;
    w.set_upstream(&live_a, &echo_a.url).await.unwrap();

    // Preview of app A.
    let preview_a = w
        .seed_deployment(
            &app_a,
            Env::Preview,
            &gateway::files(&[("index.html", b"p")]),
            None,
        )
        .await
        .unwrap();
    let echo_preview = gateway::Echo::start().await;
    w.set_upstream(&preview_a, &echo_preview.url).await.unwrap();
    let preview_host = format!("{}--garden.acme.{APPS_DOMAIN}", preview_a.short_id);

    // Second app in tenant A.
    let app_a2 = w.seed_app(&t_a, "orchard", Access::Platform).await.unwrap();
    let live_a2 = w
        .seed_deployment(
            &app_a2,
            Env::Live,
            &gateway::files(&[("index.html", b"a2")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_a2, &live_a2).await.unwrap();
    let echo_a2 = gateway::Echo::start().await;
    w.set_upstream(&live_a2, &echo_a2.url).await.unwrap();
    let host_a2 = format!("orchard.acme.{APPS_DOMAIN}");

    // Tenant B with its own live app.
    let t_b = w.seed_tenant("beta").await.unwrap();
    let app_b = w.seed_app(&t_b, "garden", Access::Platform).await.unwrap();
    let live_b = w
        .seed_deployment(
            &app_b,
            Env::Live,
            &gateway::files(&[("index.html", b"b")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_b, &live_b).await.unwrap();
    let echo_b = gateway::Echo::start().await;
    w.set_upstream(&live_b, &echo_b.url).await.unwrap();
    let host_b = format!("garden.beta.{APPS_DOMAIN}");

    let valid_a = w.partner_key(&app_a, "orders").await.unwrap();
    let (_, expired_a) = w
        .seed_expired_partner_key(&app_a, "orders", vec!["orders.read".into()])
        .await
        .unwrap();
    let unknown = ruum_core::apps::apis::generate_partner_key().secret;

    let call = |host: &str, secret: &str| {
        let req =
            Req::get(host, "/api/orders").header("Authorization", &format!("Bearer {secret}"));
        let addr = w.gateway;
        async move {
            gateway::http::send(addr, &req, Duration::from_secs(20))
                .await
                .unwrap()
        }
    };

    // Expired key on live app A -> 401.
    let r = call(&host_a, expired_a.expose()).await;
    assert_eq!(r.status, 401, "expired key must be refused");
    assert_eq!(echo_a.hits(), 0);

    // Valid key on preview of app A -> 403.
    let r = call(&preview_host, valid_a.expose()).await;
    assert_eq!(r.status, 403, "partner key on a preview must be refused");
    assert_eq!(echo_preview.hits(), 0);

    // Valid key of app A on app A2 -> 401.
    let r = call(&host_a2, valid_a.expose()).await;
    assert_eq!(r.status, 401, "partner key on another app must be refused");
    assert_eq!(echo_a2.hits(), 0);

    // Tenant A's key on tenant B's app == unknown key on tenant B's app.
    let cross = call(&host_b, valid_a.expose()).await;
    let nope = call(&host_b, &unknown).await;
    assert_eq!(cross.status, 401);
    assert_eq!(cross.status, nope.status);
    assert_eq!(
        cross.body, nope.body,
        "cross-tenant key must be indistinguishable from an unknown key"
    );
    assert_eq!(echo_b.hits(), 0);

    // A value that cannot be a partner key gets the unknown-key page with no lookup at all
    // (review of B-3a, required change 3).
    let unknown_on_a = call(&host_a, &unknown).await;
    assert_eq!(unknown_on_a.status, 401);
    let lookups_before = w.partner_keys.lookups();
    let real = valid_a.expose();
    let long = format!("ruum_appkey_{}", "a".repeat(4000));
    let upper = format!(
        "ruum_appkey_{}",
        real["ruum_appkey_".len()..].to_ascii_uppercase()
    );
    let short = real[..real.len() - 1].to_string();
    let pad = format!("{short}=");
    let slash = format!("{short}/");
    for malformed in [
        "ruum_appkey_".to_string(),
        "ruum_appkey_abc".to_string(),
        long,
        upper,
        short.clone(),
        format!("{real}a"),
        pad,
        slash,
    ] {
        let r = call(&host_a, &malformed).await;
        assert_eq!(r.status, 401, "{malformed:.40}");
        assert_eq!(r.body, unknown_on_a.body, "{malformed:.40}");
    }
    assert_eq!(
        w.partner_keys.lookups(),
        lookups_before,
        "a malformed partner key must not reach the lookup"
    );
    assert_eq!(echo_a.hits(), 0);
}

/// When a new live manifest drops `partners` from an API's audience, existing partner keys for
/// that API stop working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partner_key_stops_working_when_the_live_manifest_drops_partners() {
    let w = World::new().await.unwrap();
    let (_, a, _, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();

    let key = w.partner_key(&a, "orders").await.unwrap();
    let call = || {
        let req = Req::get(&host, "/api/orders")
            .header("Authorization", &format!("Bearer {}", key.expose()));
        let addr = w.gateway;
        async move {
            gateway::http::send(addr, &req, Duration::from_secs(20))
                .await
                .unwrap()
        }
    };

    assert_eq!(call().await.status, 200);
    assert_eq!(echo.hits(), 1);

    // Publish a new live manifest where `orders` is only open to users (no `partners`).
    w.seed_live_with_manifest(
        &a,
        serde_json::json!({
            "static": { "root": "." },
            "apis": {
                "orders": {
                    "visibility": "external",
                    "protocol": "http",
                    "spec": "openapi/orders.yaml",
                    "scopes": ["orders.read"],
                    "audience": ["users"]
                }
            }
        }),
        &echo.url,
    )
    .await
    .unwrap();

    let r = call().await;
    assert_eq!(
        r.status, 403,
        "key must be refused once the live manifest removes partners from audience"
    );
    assert_eq!(echo.hits(), 1);
}

/// B-3a's guard on W-5's path (T-196): a partner key is refused (`403`) on an `active` custom
/// domain of its own app, and never reaches the app there; the same key works on the app's
/// apps-domain host.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partner_key_is_refused_on_a_custom_domain() {
    use ruum_core::actor::{Actor, Context};
    use ruum_core::apps::apis::CreateAppApiKey;
    use ruum_core::apps::domains::{
        CheckUpdate, InsertOutcome, NewDomain, PENDING_EXPIRY_DAYS, generate_txt_token,
    };

    let w = World::with(Opts {
        custom_domains: true,
        ..Opts::default()
    })
    .await
    .unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();
    let (_, key) = w
        .create_partner_key_with(
            &a,
            CreateAppApiKey {
                name: "ERP sync".into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            },
        )
        .await
        .unwrap();

    // An active custom domain of the app, seeded in the core's domain store (the DNS proof and
    // the activation have their own tests in ruum-core and tests/custom_domains.rs).
    let custom = "shop.example.test";
    let tenant = World::tenant_id(&t).unwrap();
    let app = World::node_id(&a.id).unwrap();
    let domains = w.state.services.apps.domains().clone();
    let now = ruum_core::now();
    let (txt_token, txt_token_hash) = generate_txt_token();
    let ctx = Context {
        tenant,
        actor: Actor::user(World::user_id(&u).unwrap()),
        scope: None,
        idempotency_key: None,
    };
    let InsertOutcome::Inserted(row) = domains
        .insert(
            &ctx,
            NewDomain {
                id: Uuid::now_v7(),
                app_node_id: app,
                host: custom.into(),
                txt_token_hash,
                txt_token,
                pending_expires_at: now + time::Duration::days(PENDING_EXPIRY_DAYS),
                created_at: now,
            },
        )
        .await
        .unwrap()
    else {
        panic!("the custom domain insert");
    };
    domains
        .record_check(tenant, row.id, CheckUpdate::PendingVerified { now })
        .await
        .unwrap();
    assert!(
        domains
            .activate_pending(custom, now)
            .await
            .unwrap()
            .is_some()
    );

    let send = |to: &str, auth: Option<&str>| {
        let mut req = Req::get(to, "/api/orders");
        if let Some(secret) = auth {
            req = req.header("Authorization", &format!("Bearer {secret}"));
        }
        let addr = w.gateway;
        async move {
            gateway::http::send(addr, &req, Duration::from_secs(20))
                .await
                .unwrap()
        }
    };
    // The custom host serves the app (so the refusal below is the partner key guard).
    let served = send(custom, None).await;
    assert_ne!(served.status, 404, "the custom domain is served");
    let hits = echo.hits();

    let refused = send(custom, Some(key.expose())).await;
    assert_eq!(refused.status, 403, "a partner key on a custom domain");
    assert_eq!(
        echo.hits(),
        hits,
        "the refused request never reaches the app"
    );

    let ok = send(&host, Some(key.expose())).await;
    assert_eq!(ok.status, 200, "the same key on the apps-domain host");
    assert_eq!(echo.hits(), hits + 1);
}

/// A static live site has no code that could enforce the key's `api` and `scopes`: a partner key
/// is refused there (`403`) and never gets a file (Kimi review of B-3a, finding 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partner_key_is_refused_by_a_static_site() {
    use ruum_core::apps::apis::CreateAppApiKey;

    let w = World::new().await.unwrap();
    let (_, a, _, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("private.txt", b"static secret page")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &live).await.unwrap();
    // No fixed upstream: the gateway serves the static site itself, as in production.
    let (_, key) = w
        .create_partner_key_with(
            &a,
            CreateAppApiKey {
                name: "static".into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            },
        )
        .await
        .unwrap();
    let req = Req::get(&host, "/private.txt")
        .header("Authorization", &format!("Bearer {}", key.expose()));
    let r = gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .unwrap();
    assert_eq!(r.status, 403);
    assert!(!r.text().contains("static secret page"));
}

// ---------------------------------------------------------------------------------------------
// Public role of a public app (card PUBROLE-1, decision 0010).
// ---------------------------------------------------------------------------------------------

/// On an `access: public` app with platform approval:
/// - Without `public_role`: anonymous visitors and signed-in outsiders (users of another tenant)
///   get empty `roles` (`[]`), NEVER the app's `default` role; members keep their normal roles
///   (default or explicit).
/// - With `public_role` set via `updateAppSettings`: anonymous visitors and signed-in outsiders
///   get exactly `[public_role]`, while members keep their normal roles.
/// - Clearing `public_role` back to `null` drops it back to `[]`.
/// - Tenant isolation: tenant A's `public_role` never leaks to tenant B's public app, and tenant
///   B's user visiting tenant A's public app gets only tenant A's `public_role` (or `[]`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_role_claims_for_anonymous_outsider_and_member_visitors() {
    use ruum_core::apps::settings::SettingsInput;
    use ruum_core::journal::EventType;
    use ruum_testkit::gateway::Relation;

    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let manifest = serde_json::json!({
        "runtime": "static",
        "roles": {
            "member": { "description": "Member", "default": true },
            "approver": { "description": "Approver" },
            "visitor": { "description": "Public visitor" },
        }
    });
    let d = w.seed_live_manifest(&a, manifest).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&d, &echo.url).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");

    let tid = World::tenant_id(&t).unwrap();
    let app_id = World::node_id(&a.id).unwrap();
    let ctx = w.owner_ctx(tid).unwrap();

    // Seed a member of tenant A (gets `default` role `member`), a second member with explicit
    // `approver` role, and an outsider in tenant B (globex).
    let mari = w.seed_user(&t, "mari").await.unwrap();
    let kati = w.seed_user(&t, "kati").await.unwrap();
    for u in [&mari, &kati] {
        w.state
            .services
            .tenants
            .set_member_role(
                &ctx,
                World::user_id(u).unwrap(),
                ruum_core::tenants::MemberRole::Member,
            )
            .await
            .unwrap();
    }
    w.grant(&kati, &a, &Relation::Role("approver".into()))
        .await
        .unwrap();

    let other = w.seed_tenant("globex").await.unwrap();
    w.set_public_approval(&other, true).await.unwrap();
    let outsider = w.seed_user(&other, "outsider").await.unwrap();

    // Also seed a second public app in tenant B (no `public_role`) to verify cross-tenant
    // isolation at the gateway.
    let b = w.seed_app(&other, "meadow", Access::Public).await.unwrap();
    let bd = w
        .seed_deployment(
            &b,
            Env::Live,
            &gateway::files(&[("index.html", b"meadow")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&b, &bd).await.unwrap();
    let echo_b = gateway::Echo::start().await;
    w.set_upstream(&bd, &echo_b.url).await.unwrap();
    let host_b = format!("meadow.globex.{APPS_DOMAIN}");

    let mari_cookie = try_sign_in(&w, &mari, &host)
        .await
        .expect("member signs in");
    let kati_cookie = try_sign_in(&w, &kati, &host)
        .await
        .expect("approver signs in");
    let outsider_cookie = try_sign_in(&w, &outsider, &host)
        .await
        .expect("outsider signs in on public app");

    // 1. Default (`public_role: None`): anonymous and outsider get `[]`, members keep normal roles.
    let (actor, roles) = roles_for(&w, &host, &a.id, None).await;
    assert_eq!(actor, "anonymous");
    assert!(roles.is_empty(), "anonymous with no public_role: {roles:?}");

    let (actor, roles) = roles_for(&w, &host, &a.id, Some(&outsider_cookie)).await;
    assert_eq!(actor, "user");
    assert!(roles.is_empty(), "outsider with no public_role: {roles:?}");

    let (_, roles) = roles_for(&w, &host, &a.id, Some(&mari_cookie)).await;
    assert_eq!(roles, ["member"]);
    let (_, roles) = roles_for(&w, &host, &a.id, Some(&kati_cookie)).await;
    assert_eq!(roles, ["approver"]);

    // 2. Set `public_role: "visitor"` and notify the gateway.
    w.state
        .services
        .apps
        .update_settings(
            &ctx,
            app_id,
            SettingsInput {
                public_role: Some(Some("visitor".into())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    w.gw.on_journal_event(
        tid,
        app_id,
        EventType::AppSettingsChanged,
        &serde_json::json!({}),
    );

    let (actor, roles) = roles_for(&w, &host, &a.id, None).await;
    assert_eq!(actor, "anonymous");
    assert_eq!(roles, ["visitor"]);

    let (actor, roles) = roles_for(&w, &host, &a.id, Some(&outsider_cookie)).await;
    assert_eq!(actor, "user");
    assert_eq!(roles, ["visitor"]);

    // Members still keep their normal roles (never replaced by `visitor`).
    let (_, roles) = roles_for(&w, &host, &a.id, Some(&mari_cookie)).await;
    assert_eq!(roles, ["member"]);
    let (_, roles) = roles_for(&w, &host, &a.id, Some(&kati_cookie)).await;
    assert_eq!(roles, ["approver"]);

    // Tenant B's public app is completely unaffected by tenant A's `public_role`.
    let (_, roles_b) = roles_for(&w, &host_b, &b.id, None).await;
    assert!(
        roles_b.is_empty(),
        "tenant A's public_role must never leak to tenant B's app: {roles_b:?}"
    );

    // 3. Clear `public_role` back to `null` -> anonymous and outsider return to `[]`.
    w.state
        .services
        .apps
        .update_settings(
            &ctx,
            app_id,
            SettingsInput {
                public_role: Some(None),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    w.gw.on_journal_event(
        tid,
        app_id,
        EventType::AppSettingsChanged,
        &serde_json::json!({}),
    );

    let (_, roles) = roles_for(&w, &host, &a.id, None).await;
    assert!(roles.is_empty());
    let (_, roles) = roles_for(&w, &host, &a.id, Some(&outsider_cookie)).await;
    assert!(roles.is_empty());
    let (_, roles) = roles_for(&w, &host, &a.id, Some(&mari_cookie)).await;
    assert_eq!(roles, ["member"]);
}

/// Card W-3c, review of round 2 (finding 1): a `signed_in` publication gives every account
/// `use` on the app through `user:*`. The real core answers `allowed` for such an outsider but
/// `admitted` only for members of the workspace, so the gateway counts the outsiders' accounts
/// together as one visitor for the automatic rollback, and each member as one visitor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_in_outsiders_count_as_one_visitor_for_the_automatic_rollback() {
    use ruum_core::identity::app_sign_in::AppBinding;
    use ruum_core::identity::app_sign_in::wire::SessionRequest;

    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"T6-PUBLISHED")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let tid = World::tenant_id(&t).unwrap();
    let ctx = w.owner_ctx(tid).unwrap();
    let app_id = World::node_id(&a.id).unwrap();
    publish_signed_in(&w, &ctx, app_id).await;

    // Two members of acme, and three outsiders (people of another tenant).
    let mut people = Vec::new();
    for name in ["mari", "kati"] {
        let u = w.seed_user(&t, name).await.unwrap();
        w.state
            .services
            .tenants
            .set_member_role(
                &ctx,
                World::user_id(&u).unwrap(),
                ruum_core::tenants::MemberRole::Member,
            )
            .await
            .unwrap();
        people.push((u, true));
    }
    let other = w.seed_tenant("globex").await.unwrap();
    for name in ["ines", "olev", "peeter"] {
        people.push((w.seed_user(&other, name).await.unwrap(), false));
    }

    for (u, member) in &people {
        let cookie = try_sign_in(&w, u, &host)
            .await
            .expect("a signed-in person opens a signed_in publication");
        // The core's own answer for the session.
        let session = cookie.strip_prefix("__Host-ruum_app=").unwrap();
        let info =
            w.gw.core
                .inner()
                .session(&SessionRequest {
                    binding: AppBinding::live(tid, app_id),
                    session: session.into(),
                })
                .await
                .unwrap()
                .expect("a live session");
        assert!(info.allowed, "{}: use through the publication", u.id);
        assert_eq!(
            info.admitted, *member,
            "{}: admitted only as a member",
            u.id
        );
        let r = w
            .gateway_get(&host, "/index.html", Some(&cookie))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
    }

    // The gateway's counts: two members, and the outsiders together as one visitor.
    let samples: Vec<_> =
        w.gw.metrics
            .snapshot()
            .into_iter()
            .filter(|s| s.deployment_id.to_string() == d.id)
            .collect();
    assert_eq!(samples.len(), 1, "{samples:?}");
    assert_eq!(samples[0].sources, 2, "{samples:?}");
    assert!(samples[0].anonymous, "{samples:?}");
}

/// Card B-3b: external app-to-app API calls through `ruum-gateway` using short-lived `app_binding`
/// tokens. Verifies: happy path with `Ruum-User` (`actor: app`, `sub`, `api`, `scopes`,
/// `Authorization` stripped, no visit cookie), telemetry attributed to calling app, wrong target
/// app (`401`), cross-tenant (`401`), `app_workload` token refused (`401`), expired binding token
/// refused (`401`), preview host refused (`403`), and immediate refusal (`403`) after binding
/// revocation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_binding_token_calls_external_api_and_enforces_revocation_expiry_and_isolation() {
    use ruum_core::apps::runtime_api::RuntimeApiService;
    use ruum_core::apps::runtime_api::wire::{BindingTokenAnswer, BindingTokenQuery, Caller};
    use ruum_core::apps::runtime_tokens::{BindingTokenClaims, Workload};
    use ruum_core::apps::store::{BindingKind, NewBinding, RevokeReason};
    use ruum_core::identity::app_sign_in::AppEnv;
    use ruum_core::telemetry::LogOrigin;
    use ruum_core::telemetry::query::LogQuery;
    use ruum_core::telemetry::{ATTR_ACTOR, ATTR_API, ATTR_CALLER_APP, StoredValue};
    use ruum_testkit::gateway::token::{Expect, verify_user_token};

    let w = World::new().await.unwrap();
    let acme = w.seed_tenant("acme").await.unwrap();
    let globex = w.seed_tenant("globex").await.unwrap();
    let acme_tid = World::tenant_id(&acme).unwrap();
    let acme_ctx = w.owner_ctx(acme_tid).unwrap();

    // Called app `shop` in acme (gateway test deployments already declare external HTTP API
    // `orders` with scopes `["orders.read", "orders.write"]`).
    let shop = w.seed_app(&acme, "shop", Access::Platform).await.unwrap();
    let shop_id = World::node_id(&shop.id).unwrap();
    let shop_live = w
        .seed_deployment(
            &shop,
            Env::Live,
            &gateway::files(&[("index.html", b"shop")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&shop, &shop_live).await.unwrap();
    let shop_preview = w
        .seed_deployment(
            &shop,
            Env::Preview,
            &gateway::files(&[("index.html", b"shop preview")]),
            Some("ab12cd34"),
        )
        .await
        .unwrap();
    let echo_shop = gateway::Echo::start().await;
    w.set_upstream(&shop_live, &echo_shop.url).await.unwrap();
    w.set_upstream(&shop_preview, &echo_shop.url).await.unwrap();

    // Another app `billing` in acme (wrong target app) and `shop` in globex (cross-tenant).
    let billing = w
        .seed_app(&acme, "billing", Access::Platform)
        .await
        .unwrap();
    let billing_live = w
        .seed_deployment(
            &billing,
            Env::Live,
            &gateway::files(&[("index.html", b"b")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&billing, &billing_live).await.unwrap();
    let echo_billing = gateway::Echo::start().await;
    w.set_upstream(&billing_live, &echo_billing.url)
        .await
        .unwrap();

    let globex_shop = w.seed_app(&globex, "shop", Access::Platform).await.unwrap();
    let globex_live = w
        .seed_deployment(
            &globex_shop,
            Env::Live,
            &gateway::files(&[("index.html", b"g")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&globex_shop, &globex_live).await.unwrap();
    let echo_globex = gateway::Echo::start().await;
    w.set_upstream(&globex_live, &echo_globex.url)
        .await
        .unwrap();

    // Calling app `caller` in acme with an active API binding to `shop.orders` (`orders.read`).
    let caller_app = w.seed_app(&acme, "caller", Access::Platform).await.unwrap();
    let caller_id = World::node_id(&caller_app.id).unwrap();
    let caller_live = w
        .seed_deployment(
            &caller_app,
            Env::Live,
            &gateway::files(&[("index.html", b"caller")]),
            None,
        )
        .await
        .unwrap();
    let caller_live_uuid = Uuid::parse_str(&caller_live.id).unwrap();
    w.set_live(&caller_app, &caller_live).await.unwrap();

    let binding_rows = w
        .state
        .services
        .apps
        .store()
        .grant_bindings(
            &acme_ctx,
            &*w.state.services.authz,
            vec![NewBinding {
                id: Uuid::now_v7(),
                app_node_id: caller_id,
                deployment_id: caller_live_uuid,
                principal_id: caller_id.0,
                name: "shop".into(),
                kind: BindingKind::Api,
                target_node_id: shop_id,
                role: None,
                api: Some("orders".into()),
                scopes: vec!["orders.read".into()],
                on_behalf_of_user: false,
            }],
        )
        .await
        .unwrap();
    let binding_id = binding_rows[0].id;

    // Mint a short-lived `app_binding` token through RuntimeApiService.
    let rt_svc = RuntimeApiService::new(&w.state.services);
    let caller = Caller {
        tenant_id: acme_tid,
        app_id: caller_id,
        principal: caller_id.0,
        deployment_id: caller_live_uuid,
        environment: AppEnv::Live,
    };
    let issued = rt_svc
        .issue_binding_token(&BindingTokenQuery {
            caller: caller.clone(),
            binding: "shop".into(),
            scopes: Some(vec!["orders.read".into()]),
            delegation: None,
        })
        .await
        .unwrap();
    let BindingTokenAnswer::Issued { access_token, .. } = issued else {
        panic!("expected Issued, got {issued:?}");
    };

    // Wrong scope requested at issuance -> Denied.
    let denied = rt_svc
        .issue_binding_token(&BindingTokenQuery {
            caller: caller.clone(),
            binding: "shop".into(),
            scopes: Some(vec!["orders.write".into()]),
            delegation: None,
        })
        .await
        .unwrap();
    assert_eq!(denied, BindingTokenAnswer::Denied);

    let shop_host = format!("shop.acme.{APPS_DOMAIN}");
    let shop_preview_host = format!("{}--shop.acme.{APPS_DOMAIN}", shop_preview.short_id);
    let billing_host = format!("billing.acme.{APPS_DOMAIN}");
    let globex_host = format!("shop.globex.{APPS_DOMAIN}");

    let send_bearer = |host: String, tok: String| {
        let addr = w.gateway;
        async move {
            let req =
                Req::get(&host, "/api/orders").header("Authorization", &format!("Bearer {tok}"));
            gateway::http::send(addr, &req, Duration::from_secs(20))
                .await
                .unwrap()
        }
    };

    // 1. Happy path: reaches shop with stripped Authorization, no cookie, valid Ruum-User.
    let ok = send_bearer(shop_host.clone(), access_token.clone()).await;
    assert_eq!(ok.status, 200, "{}", ok.text());
    assert!(
        ok.headers_all("set-cookie")
            .iter()
            .all(|c| !c.contains("__Host-ruum")),
        "app binding calls should not set a cookie"
    );
    let seen = echo_shop.seen();
    let last = seen.last().expect("shop got the request");
    assert!(last.header_all("authorization").is_empty());
    let ru = last.header_all("ruum-user");
    assert_eq!(ru.len(), 1);
    let claims = verify_user_token(ru[0], &w.gw.tokens.jwks(), &Expect::live(ISSUER, &shop.id))
        .expect("Ruum-User must verify for shop");
    assert_eq!(claims["actor"], "app");
    assert_eq!(claims["sub"], format!("app:{}", caller_id.0));
    assert_eq!(claims["api"], "orders");
    assert_eq!(claims["scopes"], serde_json::json!(["orders.read"]));

    // Called app's telemetry records the call as the calling app.
    let logs = w
        .state
        .services
        .telemetry
        .search_logs(&w.state.services, &acme_ctx, shop_id, LogQuery::default())
        .await
        .unwrap();
    assert!(
        logs.items.iter().any(|l| {
            l.origin == LogOrigin::Platform
                && l.fields.get(ATTR_ACTOR)
                    == Some(&StoredValue::Text(format!("app:{}", caller_id.0)))
                && l.fields.get(ATTR_CALLER_APP)
                    == Some(&StoredValue::Text(caller_id.0.to_string()))
                && l.fields.get(ATTR_API) == Some(&StoredValue::Text("orders".into()))
        }),
        "expected gateway app-binding call in shop telemetry: {:?}",
        logs.items
    );

    // 2. Wrong target app (same tenant) -> 401.
    let wrong_app = send_bearer(billing_host, access_token.clone()).await;
    assert_eq!(wrong_app.status, 401);
    assert_eq!(echo_billing.hits(), 0);

    // 3. Cross-tenant -> 401.
    let cross_tenant = send_bearer(globex_host, access_token.clone()).await;
    assert_eq!(cross_tenant.status, 401);
    assert_eq!(echo_globex.hits(), 0);

    // 4. Preview host -> 403.
    let hits_before_refusals = echo_shop.hits();
    let preview_r = send_bearer(shop_preview_host, access_token.clone()).await;
    assert_eq!(preview_r.status, 403);
    assert_eq!(echo_shop.hits(), hits_before_refusals);

    // 5. Raw `app_workload` token presented to gateway -> 401.
    let wt = w
        .workload_tokens
        .issue(&ruum_core::runtime::WorkloadIdentity {
            tenant: acme_tid,
            app: caller_id,
            deployment: caller_live_uuid,
            environment: ruum_core::runtime::Environment::Live,
        })
        .unwrap();
    let wt_r = send_bearer(shop_host.clone(), wt.expose().to_string()).await;
    assert_eq!(wt_r.status, 401);
    assert_eq!(echo_shop.hits(), hits_before_refusals);

    // 6. Expired `app_binding` token -> 401.
    let mut exp_claims = BindingTokenClaims::new(
        ISSUER,
        &Workload {
            tenant: acme_tid,
            app: caller_id,
            principal: caller_id.0,
            deployment: caller_live_uuid,
            environment: AppEnv::Live,
        },
        shop_id,
        binding_id,
        "orders".into(),
        vec!["orders.read".into()],
        None,
        None,
        Vec::new(),
    );
    exp_claims.iat -= 120;
    exp_claims.nbf -= 120;
    exp_claims.exp -= 120;
    let exp_tok = w.workload_tokens.sign_binding_token(&exp_claims).unwrap();
    let exp_r = send_bearer(shop_host.clone(), exp_tok.expose().to_string()).await;
    assert_eq!(exp_r.status, 401);
    assert_eq!(echo_shop.hits(), hits_before_refusals);
    // The core refuses it by itself too, not only the gateway. For a call that is open it passes
    // (card LR-3).
    for recheck in [false, true] {
        use ruum_core::identity::app_sign_in::wire::AppBindingAnswer;
        let answer = rt_svc
            .verify_gateway_binding_token(acme_tid, shop_id, exp_tok.expose(), recheck)
            .await
            .unwrap();
        match answer {
            AppBindingAnswer::Unauthorized => assert!(!recheck),
            AppBindingAnswer::Allowed(_) => assert!(recheck, "an ended token began a call"),
            other => panic!("{other:?}"),
        }
    }

    // 7. Deleting the SpiceDB `app_api_scope#consumer` tuple immediately rejects the token (403),
    // even while the binding row is still active; restoring it allows calls again.
    w.state
        .services
        .authz
        .write(vec![ruum_core::authz::RelationshipUpdate::Delete(
            ruum_core::apps::bindings::api_scope_consumer_tuple(
                shop_id,
                "orders",
                "orders.read",
                caller_id.0,
            ),
        )])
        .await
        .unwrap();
    let no_tuple = send_bearer(shop_host.clone(), access_token.clone()).await;
    assert_eq!(no_tuple.status, 403);
    assert_eq!(echo_shop.hits(), hits_before_refusals);

    w.state
        .services
        .authz
        .write(vec![ruum_core::authz::RelationshipUpdate::Touch(
            ruum_core::apps::bindings::api_scope_consumer_tuple(
                shop_id,
                "orders",
                "orders.read",
                caller_id.0,
            ),
        )])
        .await
        .unwrap();

    // 8. Revoking the binding immediately rejects the still-unexpired token (403).
    w.state
        .services
        .apps
        .store()
        .revoke_bindings(
            &acme_ctx,
            &*w.state.services.authz,
            &[binding_id],
            RevokeReason::Dropped,
        )
        .await
        .unwrap();
    let after_revoke = send_bearer(shop_host, access_token).await;
    assert_eq!(after_revoke.status, 403);
    assert_eq!(echo_shop.hits(), hits_before_refusals);
}

/// A called app `shop` and a calling app `caller` in `acme`, both live, with the active API
/// binding `shop` of `caller` to `shop.orders` (`orders.read`, acting for users). Card B-3b.
struct BindingScene {
    acme: gateway::Tenant,
    tid: ruum_core::TenantId,
    shop: ruum_core::NodeId,
    caller: ruum_core::NodeId,
    caller_live: Uuid,
    binding: Uuid,
    host: String,
    echo: gateway::Echo,
}

async fn binding_scene(w: &World) -> BindingScene {
    use ruum_core::apps::store::{BindingKind, NewBinding};
    let acme = w.seed_tenant("acme").await.unwrap();
    let tid = World::tenant_id(&acme).unwrap();
    let ctx = w.owner_ctx(tid).unwrap();
    let shop = w.seed_app(&acme, "shop", Access::Platform).await.unwrap();
    let shop_live = w
        .seed_deployment(
            &shop,
            Env::Live,
            &gateway::files(&[("index.html", b"shop")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&shop, &shop_live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&shop_live, &echo.url).await.unwrap();
    let caller = w.seed_app(&acme, "caller", Access::Platform).await.unwrap();
    let caller_live = w
        .seed_deployment(
            &caller,
            Env::Live,
            &gateway::files(&[("index.html", b"caller")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&caller, &caller_live).await.unwrap();
    let shop_id = World::node_id(&shop.id).unwrap();
    let caller_id = World::node_id(&caller.id).unwrap();
    let caller_live = Uuid::parse_str(&caller_live.id).unwrap();
    let rows = w
        .state
        .services
        .apps
        .store()
        .grant_bindings(
            &ctx,
            &*w.state.services.authz,
            vec![NewBinding {
                id: Uuid::now_v7(),
                app_node_id: caller_id,
                deployment_id: caller_live,
                principal_id: caller_id.0,
                name: "shop".into(),
                kind: BindingKind::Api,
                target_node_id: shop_id,
                role: None,
                api: Some("orders".into()),
                scopes: vec!["orders.read".into()],
                on_behalf_of_user: true,
            }],
        )
        .await
        .unwrap();
    BindingScene {
        acme,
        tid,
        shop: shop_id,
        caller: caller_id,
        caller_live,
        binding: rows[0].id,
        host: format!("shop.acme.{APPS_DOMAIN}"),
        echo,
    }
}

async fn send_bearer(w: &World, host: &str, token: &str) -> gateway::Resp {
    let req = Req::get(host, "/api/orders").header("Authorization", &format!("Bearer {token}"));
    gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .unwrap()
}

/// Review of B-3b, required change 4 (Kimi finding 7): a validly signed `app_binding` token
/// that carries an agent is refused at the app gateway (`403`), although the agent is the
/// owner's own (scope up to manage) and the owner may use `shop`. The same token without the
/// agent passes (the control). Such a token is forged here: `issueBindingToken` never mints one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_binding_token_that_carries_an_agent_is_refused() {
    use ruum_core::agents::{AgentScope, NewAgent};
    use ruum_core::apps::runtime_api::{seal, sealing_key};
    use ruum_core::apps::runtime_tokens::{BindingTokenClaims, Workload};
    use ruum_core::authz::Role;
    use ruum_core::identity::app_sign_in::AppEnv;

    let w = World::new().await.unwrap();
    let s = binding_scene(&w).await;
    let ctx = w.owner_ctx(s.tid).unwrap();
    let owner = ruum_core::UserId(ctx.actor.actor.id.0);
    let agent = w
        .state
        .services
        .agents
        .register(
            &ctx,
            NewAgent {
                name: "b3b agent".into(),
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
    let key = w
        .state
        .services
        .tenant_keys
        .tenant_key(s.tid)
        .await
        .unwrap();
    let sealed_user = seal(&sealing_key(key.as_bytes(), s.caller, "user"), owner.0);
    let sealed_agent = seal(&sealing_key(key.as_bytes(), s.caller, "agent"), agent.id.0);
    let token = |agent: Option<Uuid>| {
        let claims = BindingTokenClaims::new(
            ISSUER,
            &Workload {
                tenant: s.tid,
                app: s.caller,
                principal: s.caller.0,
                deployment: s.caller_live,
                environment: AppEnv::Live,
            },
            s.shop,
            s.binding,
            "orders".into(),
            vec!["orders.read".into()],
            Some(sealed_user),
            agent,
            Vec::new(),
        );
        w.workload_tokens
            .sign_binding_token(&claims)
            .unwrap()
            .expose()
            .to_string()
    };
    let ok = send_bearer(&w, &s.host, &token(None)).await;
    assert_eq!(ok.status, 200, "the owner's own token: {}", ok.text());
    let hits = s.echo.hits();
    let r = send_bearer(&w, &s.host, &token(Some(sealed_agent))).await;
    assert_eq!(r.status, 403, "a token with an agent: {}", r.text());
    assert_eq!(s.echo.hits(), hits, "shop got a call with an agent");
    let _ = &s.acme;
}

/// Review of B-3b, required change 2: the core counts the `app_binding` checks of each calling
/// principal; over the rate the app gateway answers `429` with `Retry-After` and the called app
/// gets nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_binding_checks_are_rate_limited() {
    use ruum_core::apps::runtime_api::RuntimeApiService;
    use ruum_core::apps::runtime_api::wire::{BindingTokenAnswer, BindingTokenQuery, Caller};
    use ruum_core::identity::app_sign_in::AppEnv;

    let w = World::new().await.unwrap();
    let s = binding_scene(&w).await;
    let issued = RuntimeApiService::new(&w.state.services)
        .issue_binding_token(&BindingTokenQuery {
            caller: Caller {
                tenant_id: s.tid,
                app_id: s.caller,
                principal: s.caller.0,
                deployment_id: s.caller_live,
                environment: AppEnv::Live,
            },
            binding: "shop".into(),
            scopes: None,
            delegation: None,
        })
        .await
        .unwrap();
    let BindingTokenAnswer::Issued { access_token, .. } = issued else {
        panic!("expected Issued, got {issued:?}");
    };
    // The issue counted once; two more checks pass, the next is over.
    w.state.services.app_calls.set_limit(3);
    for i in 0..2 {
        let r = send_bearer(&w, &s.host, &access_token).await;
        assert_eq!(r.status, 200, "call {i}: {}", r.text());
    }
    let hits = s.echo.hits();
    let r = send_bearer(&w, &s.host, &access_token).await;
    assert_eq!(r.status, 429, "over the rate: {}", r.text());
    let retry: Vec<u64> = r
        .headers_all("retry-after")
        .iter()
        .filter_map(|v| v.parse().ok())
        .collect();
    assert!(
        retry.len() == 1 && (1..=60).contains(&retry[0]),
        "Retry-After: {retry:?}"
    );
    assert_eq!(s.echo.hits(), hits, "a call over the rate reached shop");
    // A WebSocket recheck neither counts against the rate nor writes a telemetry row.
    let rows = || async {
        w.state
            .services
            .telemetry
            .store()
            .read(s.tid, &ruum_core::telemetry::TelemetryFilter::app(s.shop))
            .await
            .unwrap()
            .logs
            .len()
    };
    let before = rows().await;
    let svc = RuntimeApiService::new(&w.state.services);
    for _ in 0..3 {
        let a = svc
            .verify_gateway_binding_token(s.tid, s.shop, &access_token, true)
            .await
            .unwrap();
        assert!(
            matches!(
                a,
                ruum_core::identity::app_sign_in::wire::AppBindingAnswer::Allowed(_)
            ),
            "a recheck over the rate: {a:?}"
        );
    }
    assert_eq!(rows().await, before, "a recheck wrote telemetry");
}
