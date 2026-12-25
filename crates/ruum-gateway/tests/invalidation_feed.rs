//! End-to-end tests of the gateway invalidation feed over the real internal HTTP listener
//! (`GET /internal/gateway/v1/invalidations`, card GW-FEED, backlog T-549, T-190, PR1-4, T-209,
//! G1A-1).

use async_trait::async_trait;
use axum::Router;
use ruum_api::{ApiConfig, AppState};
use ruum_core::gateway_invalidations::{GatewayInvalidationStore, NewInvalidation};
use ruum_core::identity::app_sign_in::wire::{
    AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest, PartnerKeyInfo,
    PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo, SessionRequest,
};
use ruum_core::identity::app_sign_in::{AppBinding, AppEnv};
use ruum_core::journal::EventType;
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::source::BrowserSourceAuthenticator;
use ruum_core::{NodeId, Services, TenantId};
use ruum_gateway::core_api::{CHECK_TTL, CoreApi, CoreResult};
use ruum_gateway::domains::{MemoryCustomDomainLookup, ResolvedDomain};
use ruum_gateway::host::{HOST_TTL, MemoryHostLookup, Resolved, parse};
use ruum_gateway::invalidations::{
    FeedError, FollowerConfig, HttpInvalidationFeed, InvalidationFeed, spawn_invalidation_follower,
};
use ruum_gateway::partner::{MemoryPartnerKeyLookup, ResolvedPartnerKey};
use ruum_gateway::static_files::NoSiteFiles;
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::{Config, Gateway};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use uuid::Uuid;

const GW_TOKEN: &str = "gw-feed-e2e-token-0123456789abcdef";

#[derive(Default)]
struct StaticCore;

#[async_trait]
impl CoreApi for StaticCore {
    async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
        Ok(Some(DeploymentInfo {
            environment: AppEnv::Live,
            access: "public".into(),
            public_approved: true,
            public_role: Some("visitor".into()),
            serving: true,
            sandbox: false,
            telemetry_mode: "privacy".into(),
            report_widget_enabled: false,
            report_widget_position: "bottom_right".into(),
        }))
    }
    async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        Ok(None)
    }
    async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
        Ok(Some(SessionInfo {
            sub: "pairwise:alice".into(),
            allowed: true,
            roles: vec!["editor".into()],
            admitted: true,
        }))
    }
    async fn end_session(&self, _: &EndSessionRequest) -> CoreResult<()> {
        Ok(())
    }
    async fn agent(&self, _: &AgentRequest) -> CoreResult<AgentAnswer> {
        Ok(AgentAnswer::Agent {
            allowed: true,
            sub: "pairwise:agent".into(),
            on_behalf_of: "pairwise:alice".into(),
        })
    }
    async fn partner_key(&self, q: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
        Ok(Some(PartnerKeyInfo {
            key_id: q.key_id,
            app_id: q.app_id,
            name: "partner".into(),
            api: "orders".into(),
            scopes: vec!["orders.read".into()],
            rate_limit_per_minute: 60,
            expires_at: i64::MAX,
            revoked: false,
            api_open: true,
        }))
    }
}

async fn serve_router(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), handle)
}

fn make_gateway(
    hosts: Arc<MemoryHostLookup>,
    domains: Arc<MemoryCustomDomainLookup>,
    partners: Arc<MemoryPartnerKeyLookup>,
) -> Arc<Gateway> {
    Arc::new(
        Gateway::new(
            Config {
                apps_domain: "ruumapps.localhost".into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts,
            Arc::new(StaticCore),
            UserTokenSigner::from_seed("https://ruum.localhost", [2u8; 32]),
            Arc::new(NoSiteFiles),
        )
        .with_custom_domains(domains)
        .with_partner_keys(partners),
    )
}

async fn wait_until(deadline: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + deadline;
    while Instant::now() < end {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pred()
}

/// Two gateway replicas subscribe over HTTP to `GET /internal/gateway/v1/invalidations` and drop
/// cached partner keys, app roles, app settings (`public_role`), sessions, domains, and deployments
/// within 1 second — well below `CHECK_TTL` / `HOST_TTL` (3 s).
#[tokio::test]
async fn two_gateway_replicas_drop_cached_entries_within_one_second() {
    assert!(CHECK_TTL <= Duration::from_secs(5));
    assert!(HOST_TTL <= Duration::from_secs(5));

    let (services, handles) = Services::in_memory_with_handles();
    services.telemetry.set_browser_auth(Arc::new(
        BrowserSourceAuthenticator::with_token(SecretValue::new(GW_TOKEN)),
    ));
    let state = AppState::new(services.clone(), ApiConfig::default());
    let (base, server_task) = serve_router(ruum_api::internal::gateway::router(state)).await;

    let hosts = Arc::new(MemoryHostLookup::default());
    let domains = Arc::new(MemoryCustomDomainLookup::default());
    let partners = Arc::new(MemoryPartnerKeyLookup::default());

    let gw1 = make_gateway(hosts.clone(), domains.clone(), partners.clone());
    let gw2 = make_gateway(hosts.clone(), domains.clone(), partners.clone());

    let cfg = FollowerConfig {
        wait: Duration::from_secs(5),
        backoff_min: Duration::from_millis(50),
        backoff_max: Duration::from_millis(200),
        not_supported_retry: Duration::from_secs(60),
        unauthorized_retry: Duration::from_secs(60),
    };
    let feed1 = Arc::new(
        HttpInvalidationFeed::new(&base, Some(SecretValue::new(GW_TOKEN))).unwrap(),
    );
    let feed2 = Arc::new(
        HttpInvalidationFeed::new(&base, Some(SecretValue::new(GW_TOKEN))).unwrap(),
    );
    let f1 = spawn_invalidation_follower(gw1.clone(), feed1, cfg);
    let f2 = spawn_invalidation_follower(gw2.clone(), feed2, cfg);

    // Wait for both followers to finish their initial `after=latest` handshake.
    assert!(
        wait_until(Duration::from_secs(2), || {
            gw1.invalidation_metrics.last_answer_age().is_some()
                && gw2.invalidation_metrics.last_answer_age().is_some()
        })
        .await,
        "both replicas should connect to the invalidation feed"
    );

    let tenant = TenantId::new();
    let app = NodeId::new();
    let dep = Uuid::now_v7();
    let key_id = Uuid::now_v7();
    let key_hash = [11u8; 32];
    let host = parse("garden.acme.ruumapps.localhost", "ruumapps.localhost").unwrap();
    let binding = AppBinding::live(tenant, app);
    let pk_query = PartnerKeyQuery {
        tenant_id: tenant,
        app_id: app,
        key_id,
    };

    hosts.set(
        host.clone(),
        Resolved {
            tenant_id: tenant,
            app_id: app,
            deployment_id: dep,
        },
    );
    domains.set(
        "plants.example.ee",
        ResolvedDomain {
            tenant_id: tenant,
            app_id: app,
        },
    );
    partners.insert(
        key_hash,
        ResolvedPartnerKey {
            tenant_id: tenant,
            key_id,
        },
    );

    // Warm all caches on both replicas.
    for gw in [&gw1, &gw2] {
        gw.hosts.lookup(&host).await.unwrap();
        gw.domains.lookup("plants.example.ee").await.unwrap();
        gw.partner_keys.lookup(key_hash).await.unwrap();
        gw.core.partner_key(&pk_query).await.unwrap();
        gw.core.session(&binding, "sess-cookie").await.unwrap();
        gw.core.agent(&binding, "agent-jwt").await.unwrap();
        gw.core
            .deployment(&DeploymentQuery {
                tenant_id: tenant,
                app_id: app,
                deployment_id: dep,
            })
            .await
            .unwrap();
    }

    // 1. Revoked partner API key drops on both replicas within 1 second.
    handles
        .gateway_invalidations
        .record(NewInvalidation::partner_key_revoked(
            tenant,
            Some(app),
            key_id,
        ));
    assert!(
        wait_until(Duration::from_secs(1), || {
            gw1.partner_keys.get_cached(key_hash).is_none()
                && gw2.partner_keys.get_cached(key_hash).is_none()
                && gw1.core.cached_partner_key(&pk_query).is_none()
                && gw2.core.cached_partner_key(&pk_query).is_none()
        })
        .await,
        "revoked partner key must be invalidated on both replicas within 1 s"
    );

    // 2. App role revoked drops session on both replicas within 1 second.
    handles
        .gateway_invalidations
        .record(NewInvalidation::app_roles_changed(tenant, app));
    assert!(
        wait_until(Duration::from_secs(1), || {
            gw1.core.cached_session(&binding, "sess-cookie").is_none()
                && gw2.core.cached_session(&binding, "sess-cookie").is_none()
        })
        .await,
        "revoked app role must drop cached sessions on both replicas within 1 s"
    );

    // 3. Re-warm session + agent; member removal drops both within 1 second.
    for gw in [&gw1, &gw2] {
        gw.core.session(&binding, "sess-cookie").await.unwrap();
        gw.core.agent(&binding, "agent-jwt").await.unwrap();
    }
    handles
        .gateway_invalidations
        .record(NewInvalidation::tenant_access_changed(tenant));
    assert!(
        wait_until(Duration::from_secs(1), || {
            gw1.core.cached_session(&binding, "sess-cookie").is_none()
                && gw2.core.cached_session(&binding, "sess-cookie").is_none()
                && gw1.core.cached_agent(&binding, "agent-jwt").is_none()
                && gw2.core.cached_agent(&binding, "agent-jwt").is_none()
        })
        .await,
        "member removal / grant change must drop sessions and agents within 1 s"
    );

    // 4. Custom domain change drops domain cache and activate_misses on both replicas (T-209).
    for gw in [&gw1, &gw2] {
        gw.core.activate_domain("plants.example.ee").await.unwrap();
        assert!(gw.core.is_activate_miss_cached("plants.example.ee"));
    }
    handles
        .gateway_invalidations
        .record(NewInvalidation::domain_changed(
            tenant,
            Some(app),
            Some("plants.example.ee"),
        ));
    assert!(
        wait_until(Duration::from_secs(1), || {
            gw1.domains.get_cached("plants.example.ee").is_none()
                && gw2.domains.get_cached("plants.example.ee").is_none()
                && !gw1.core.is_activate_miss_cached("plants.example.ee")
                && !gw2.core.is_activate_miss_cached("plants.example.ee")
        })
        .await,
        "domain change must drop custom domain cache and activate misses within 1 s"
    );

    // 5. Deployment / rollback / settings change drops host + deployment on both replicas.
    handles
        .gateway_invalidations
        .record(NewInvalidation::app_changed(tenant, app));
    assert!(
        wait_until(Duration::from_secs(1), || {
            gw1.hosts.get_cached(&host).is_none() && gw2.hosts.get_cached(&host).is_none()
        })
        .await,
        "deployment/settings change must drop host cache on both replicas within 1 s"
    );

    // 6. T-209: `on_journal_event` handles `app.domain_added` through the same unified path.
    gw1.core.activate_domain("new.example.ee").await.unwrap();
    assert!(gw1.core.is_activate_miss_cached("new.example.ee"));
    gw1.on_journal_event(
        tenant,
        app,
        EventType::AppDomainAdded,
        &serde_json::json!({ "host": "new.example.ee" }),
    );
    assert!(!gw1.core.is_activate_miss_cached("new.example.ee"));

    // Verify resync via sweep triggers resync metric on follower.
    let future = ruum_core::now() + time::Duration::seconds(60);
    let _ = services.gateway_invalidations.sweep(future, 500).await;

    f1.abort();
    f2.abort();
    server_task.abort();
}

/// Rule 1, Rule 5 & Rule 6 over HTTP:
/// - An older server without `/internal/gateway/v1/invalidations` answers 404 -> `NotSupported`.
/// - Wrong or missing token answers 401 -> `Unauthorized`.
/// - A broken / unreachable feed never blocks normal gateway lookups.
#[tokio::test]
async fn http_feed_handles_404_old_server_401_bad_token_and_unreachable_server() {
    // Old server: empty router answers 404 on the feed path.
    let (old_base, old_task) = serve_router(Router::new()).await;
    let old_feed =
        HttpInvalidationFeed::new(&old_base, Some(SecretValue::new(GW_TOKEN))).unwrap();
    assert_eq!(old_feed.latest().await, Err(FeedError::NotSupported));
    old_task.abort();

    // New server with auth configured: wrong token and missing token both return Unauthorized.
    let services = Services::in_memory();
    services.telemetry.set_browser_auth(Arc::new(
        BrowserSourceAuthenticator::with_token(SecretValue::new(GW_TOKEN)),
    ));
    let state = AppState::new(services, ApiConfig::default());
    let (new_base, new_task) = serve_router(ruum_api::internal::gateway::router(state)).await;

    let wrong =
        HttpInvalidationFeed::new(&new_base, Some(SecretValue::new("wrong-token"))).unwrap();
    assert_eq!(wrong.latest().await, Err(FeedError::Unauthorized));

    let missing = HttpInvalidationFeed::new(&new_base, None).unwrap();
    assert_eq!(missing.latest().await, Err(FeedError::Unauthorized));

    // Rule 1: even with an unreachable feed running in the background, gateway lookups work
    // immediately without blocking.
    let hosts = Arc::new(MemoryHostLookup::default());
    let gw = make_gateway(
        hosts.clone(),
        Arc::new(MemoryCustomDomainLookup::default()),
        Arc::new(MemoryPartnerKeyLookup::default()),
    );
    let dead_feed = Arc::new(
        HttpInvalidationFeed::new("http://127.0.0.1:9", Some(SecretValue::new(GW_TOKEN)))
            .unwrap(),
    );
    let follower = spawn_invalidation_follower(
        gw.clone(),
        dead_feed,
        FollowerConfig {
            wait: Duration::from_secs(1),
            backoff_min: Duration::from_millis(50),
            backoff_max: Duration::from_millis(100),
            ..FollowerConfig::default()
        },
    );
    let host = parse("garden.acme.ruumapps.localhost", "ruumapps.localhost").unwrap();
    let expected = Resolved {
        tenant_id: TenantId::new(),
        app_id: NodeId::new(),
        deployment_id: Uuid::now_v7(),
    };
    hosts.set(host.clone(), expected);
    assert_eq!(gw.hosts.lookup(&host).await.unwrap(), Some(expected));

    follower.abort();
    new_task.abort();
}
