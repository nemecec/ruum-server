//! End-to-end gateway tests for custom domains (card W-5):
//! - a `pending_certificate` custom domain moves to `active` on its first request through the
//!   gateway and records one `domain_certificates` usage event charged to the app;
//! - an `active` custom domain serves the app's live deployment with the same `use` check and
//!   per-origin `__Host-` session cookies as the default host, and never serves previews;
//! - removing the custom domain stops the gateway from answering it within the cache bound, with
//!   no word of the change (review of W-5, change 2; with the feed it is sooner, card GW-FEED).

use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use ruum_api::{ApiConfig, AppState};
use ruum_core::Services;
use ruum_core::actor::{Actor, Context};
use ruum_core::apps::domains::resolver::MemoryDomainResolver;
use ruum_core::apps::domains::{AddAppDomain, DnsRecordKind, DomainState};
use ruum_core::apps::settings::{Access, SettingsInput};
use ruum_core::apps::store::{
    ApprovalChange, Archive, DeploymentSource, DeploymentState, Environment, NewDeployment,
    Release, ReleaseKind,
};
use ruum_core::apps::{AppParts, CreateApp};
use ruum_core::identity::VerifiedLogin;
use ruum_core::nodes::OnConflict;
use ruum_core::usage::{Charged, MemoryUsageSink, Meter};
use ruum_gateway::core_api::HttpCore;
use ruum_gateway::domains::{CustomDomainCache, StoreCustomDomainLookup};
use ruum_gateway::host::MemoryHostLookup;
use ruum_gateway::static_files::NoSiteFiles;
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::{Config, Gateway};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use uuid::Uuid;

async fn spawn_test_upstream() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(|req: Request<Body>| async move {
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let user = req
            .headers()
            .get("ruum-user")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        format!("ok host={host} has_user={}", !user.is_empty())
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn custom_domain_activates_serves_and_stops_on_removal() {
    let mut services = Services::in_memory();
    let usage = Arc::new(MemoryUsageSink::new());
    let mut parts = AppParts::memory(None);
    parts.usage = usage.clone();
    parts.config.apps_domain = "ruumapps.localhost".into();
    parts.config.custom_domains =
        ruum_core::apps::domains::CustomDomainsConfig::for_apps_domain("ruumapps.localhost");
    parts.config.custom_domains.enabled = true;
    ruum_core::apps::install(&mut services, parts).unwrap();
    let resolver = Arc::new(MemoryDomainResolver::new());
    services.apps.set_domain_resolver(resolver.clone());

    let owner = services
        .identity
        .upsert_from_login(&VerifiedLogin {
            issuer: "https://issuer.example".into(),
            subject: "w5-gw-owner".into(),
            email: Some("w5-gw-owner@example.test".into()),
            email_verified: true,
            name: None,
            id_token: None,
        })
        .await
        .unwrap();
    let team = services
        .tenants
        .create_team(&Actor::user(owner.id), "meadow".into())
        .await
        .unwrap();
    services
        .apps
        .set_tenant_approval(
            team.id,
            ApprovalChange {
                public_apps: Some(true),
                custom_domains: Some(true),
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    let ctx = Context {
        tenant: team.id,
        actor: Actor::user(owner.id),
        scope: None,
        idempotency_key: None,
    };
    let app = services
        .apps
        .create(
            &ctx,
            CreateApp {
                parent_id: team.root_node_id,
                name: "plants".into(),
                settings: Some(SettingsInput {
                    access: Some(Access::Public),
                    ..SettingsInput::default()
                }),
                on_conflict: OnConflict::Fail,
                reuse_retired_address: false,
            },
        )
        .await
        .unwrap()
        .value;

    let live_id = Uuid::now_v7();
    services
        .apps
        .store()
        .release(
            &ctx,
            NewDeployment {
                id: live_id,
                app_node_id: app.node.id,
                environment: Environment::Live,
                state: DeploymentState::Live,
                short_id: ruum_core::apps::slugs::short_id(),
                label: Some("v1".into()),
                draft: None,
                source: DeploymentSource {
                    kind: "file".into(),
                    node_id: None,
                    version_id: None,
                    files: None,
                },
                archive: Archive {
                    content_hash: [3u8; 32],
                    size: 10,
                    chunks: vec![1, 2, 3],
                },
                manifest: Some(serde_json::json!({ "runtime": "static" })),
                stages: serde_json::json!([]),
                migrations: serde_json::json!([]),
                published_from: None,
                expires_at: None,
                image_digest: None,
                new_chunks: Vec::new(),
            },
            Release {
                kind: ReleaseKind::Publish,
                expected_live: None,
                restored_from: None,
                rollback_of: None,
                approval_id: None,
                migrations_applied: 0,
                rollback: None,
            },
        )
        .await
        .unwrap();

    // Start the internal listener of the core.
    let state = AppState::new(services.clone(), ApiConfig::default());
    let internal_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal_addr = internal_l.local_addr().unwrap();
    let internal_router = ruum_api::internal::router(
        state.clone(),
        ruum_api::internal::TlsAskConfig::for_content_url("https://content.ruumapps.localhost", 20)
            .with_apps_domain("ruumapps.localhost")
            .with_custom_domains(true),
    );
    tokio::spawn(async move {
        let _ = axum::serve(internal_l, internal_router).await;
    });

    let upstream = spawn_test_upstream().await;
    let core = HttpCore::new(&format!("http://{internal_addr}")).unwrap();
    // A short cache bound, so the test can wait past it (production: `HOST_TTL`, 3 s).
    let cache_ttl = Duration::from_millis(300);
    let lookup = Arc::new(StoreCustomDomainLookup::new(
        services.apps.domains().clone(),
    ));
    let mut gateway = Gateway::new(
        Config {
            apps_domain: "ruumapps.localhost".into(),
            platform_url: "https://ruum.localhost".into(),
            ui_origin: "https://ruum.localhost".into(),
        },
        Arc::new(MemoryHostLookup::default()),
        Arc::new(core),
        UserTokenSigner::generate("https://ruum.localhost"),
        Arc::new(NoSiteFiles),
    )
    .with_custom_domains(lookup.clone());
    gateway.domains = CustomDomainCache::with_ttl(lookup, cache_ttl);
    let gw = Arc::new(gateway);
    gw.upstreams.set(live_id, &upstream);

    let send_get = |host: &str, path: &str| {
        let gw = gw.clone();
        let host = host.to_string();
        let path = path.to_string();
        async move {
            let req = Request::builder()
                .method(Method::GET)
                .uri(path)
                .header(header::HOST, HeaderValue::from_str(&host).unwrap())
                .body(Body::empty())
                .unwrap();
            let resp = ruum_gateway::handle(State(gw), req).await;
            let status = resp.status();
            let body = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };

    // 1. Add custom domain -> pending_dns -> gateway refuses (404).
    let added = services
        .apps
        .add_app_domain(
            &ctx,
            app.node.id,
            AddAppDomain {
                host: "plants.example.ee".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(added.state, DomainState::PendingDns);
    let (status, _) = send_get("plants.example.ee", "/").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "pending_dns must not serve");

    // 2. Verify DNS -> pending_certificate -> first request activates & serves 200 & meters 1 cert!
    let txt = added
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Txt)
        .unwrap();
    let cname = added
        .dns_records
        .iter()
        .find(|r| r.kind == DnsRecordKind::Cname)
        .unwrap();
    resolver.set_txt(&txt.name, vec![txt.value.clone()]);
    resolver.set_cname(&cname.name, vec![cname.value.clone()]);
    services
        .apps
        .verify_domains_at(
            ruum_core::now(),
            time::Duration::ZERO,
            time::Duration::hours(24),
        )
        .await
        .unwrap();
    // Skip the wait for the cached refusal of step 1 (a test shortcut, not a production path).
    gw.domains.invalidate_host("plants.example.ee");
    gw.core.invalidate_domain_miss("plants.example.ee");

    let (status, body) = send_get("plants.example.ee", "/").await;
    assert_eq!(status, StatusCode::OK, "activated on first request: {body}");
    assert!(body.contains("host=plants.example.ee"), "{body}");
    assert!(body.contains("has_user=true"), "{body}");
    assert_eq!(
        usage.total(
            team.id,
            app.node.id,
            Charged::App,
            Meter::DomainCertificates
        ),
        1,
        "one certificate usage event recorded"
    );

    // 3. Switch to platform auth: anonymous visitor gets redirected to /.ruum/v1/auth/start,
    //    and /.ruum/v1/auth/start redirects to platform login with app_host=plants.example.ee
    //    and sets __Host-ruum_auth cookie (bound to this origin, no Domain attribute).
    let _ = services
        .apps
        .update_settings(
            &ctx,
            app.node.id,
            SettingsInput {
                access: Some(Access::Platform),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();
    gw.core.invalidate_live_app(team.id, app.node.id);
    let req = Request::builder()
        .method(Method::GET)
        .uri("/.ruum/v1/auth/start?return_to=/home")
        .header(header::HOST, "plants.example.ee")
        .body(Body::empty())
        .unwrap();
    let resp = ruum_gateway::handle(State(gw.clone()), req).await;
    assert_eq!(resp.status(), StatusCode::FOUND);
    let loc = resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(loc.contains("app_host=plants.example.ee"), "{loc}");
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.starts_with("__Host-ruum_auth="), "{cookie}");
    assert!(!cookie.to_ascii_lowercase().contains("domain="), "{cookie}");

    // 4. Remove the custom domain: with no invalidation call, the gateway refuses the host once
    //    the cache bound has passed (no feed of changes in this test; the card asks for "within
    //    the cache bound").
    let (status, _) = send_get("plants.example.ee", "/").await;
    assert_ne!(status, StatusCode::NOT_FOUND, "served before the removal");
    services
        .apps
        .remove_app_domain(&ctx, app.node.id, added.id)
        .await
        .unwrap();
    tokio::time::sleep(cache_ttl + Duration::from_millis(100)).await;
    let (status, _) = send_get("plants.example.ee", "/").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a removed domain must 404 once the cache bound has passed"
    );
}
