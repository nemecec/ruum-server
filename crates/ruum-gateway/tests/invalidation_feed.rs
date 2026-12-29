//! The feed of changes between the core's internal listener and gateways, over HTTP (card
//! GW-FEED; backlog T-549, T-190, PR1-4, T-209, G1A-1).

use async_trait::async_trait;
use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ruum_api::{ApiConfig, AppState};
use ruum_core::gateway_invalidations::NewInvalidation;
use ruum_core::identity::app_sign_in::wire::{
    AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest, PREFIX,
    PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo, SessionRequest,
};
use ruum_core::identity::app_sign_in::{AppBinding, AppEnv};
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::source::BrowserSourceAuthenticator;
use ruum_core::{NodeId, Services, TenantId};
use ruum_gateway::core_api::{CoreApi, CoreResult};
use ruum_gateway::host::{MemoryHostLookup, Resolved, parse};
use ruum_gateway::invalidations::{Feed, FeedError, FollowerConfig, HttpFeed, spawn_follower};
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
            session_id: None,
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

async fn serve(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{addr}"), task)
}

fn core_with_token() -> (Services, ruum_core::services::MemoryHandles) {
    let (services, handles) = Services::in_memory_with_handles();
    let auth = BrowserSourceAuthenticator::with_token(SecretValue::new(GW_TOKEN));
    services.telemetry.set_browser_auth(Arc::new(auth));
    (services, handles)
}

fn router(services: Services) -> Router {
    ruum_api::internal::gateway::router(AppState::new(services, ApiConfig::default()))
}

fn gateway(hosts: Arc<MemoryHostLookup>) -> Arc<Gateway> {
    let config = Config {
        apps_domain: "ruumapps.localhost".into(),
        platform_url: "https://ruum.localhost".into(),
        ui_origin: "https://ruum.localhost".into(),
    };
    Arc::new(Gateway::new(
        config,
        hosts,
        Arc::new(StaticCore),
        UserTokenSigner::from_seed("https://ruum.localhost", [2u8; 32]).unwrap(),
        Arc::new(NoSiteFiles),
    ))
}

fn feed(base: &str) -> Arc<HttpFeed> {
    Arc::new(HttpFeed::new(base, Some(SecretValue::new(GW_TOKEN))).unwrap())
}

async fn until(what: &str, within: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + within;
    while !done() {
        assert!(Instant::now() < end, "{what} within {within:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Card: a change reaches every gateway within one second. The entries of another tenant stay
/// while one tenant writes thousands of changes.
#[tokio::test]
async fn two_gateways_hear_of_a_change_within_one_second() {
    let (services, handles) = core_with_token();
    let (base, _server) = serve(router(services)).await;
    let gateways = [gateway(Arc::default()), gateway(Arc::default())];
    for gw in &gateways {
        spawn_follower(gw.clone(), feed(&base), FollowerConfig::default());
    }
    until("the first answers", Duration::from_secs(5), || {
        gateways
            .iter()
            .all(|gw| gw.feed_metrics.last_answer_age().is_some())
    })
    .await;

    let one = AppBinding::live(TenantId::new(), NodeId::new());
    for change in [
        NewInvalidation::app_changed(one.tenant_id, one.app_id),
        NewInvalidation::app_roles_changed(one.tenant_id, one.app_id),
        NewInvalidation::tenant_access_changed(one.tenant_id),
        NewInvalidation::tenant_apps_changed(one.tenant_id),
    ] {
        for gw in &gateways {
            gw.core.session(&one, "cookie").await.unwrap();
        }
        handles.gateway_invalidations.record(change);
        until("the change", Duration::from_secs(1), || {
            gateways
                .iter()
                .all(|gw| gw.core.cached_session(&one, "cookie").is_none())
        })
        .await;
    }

    // One tenant writes for two seconds, more than one answer holds.
    let quiet = AppBinding::live(TenantId::new(), NodeId::new());
    let began = Instant::now();
    let mut asked = 0;
    while began.elapsed() < Duration::from_secs(2) {
        for _ in 0..100 {
            handles
                .gateway_invalidations
                .record(NewInvalidation::app_changed(one.tenant_id, NodeId::new()));
        }
        for gw in &gateways {
            asked += u32::from(gw.core.cached_session(&quiet, "cookie").is_none());
            gw.core.session(&quiet, "cookie").await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(asked, 2, "once for each gateway");
    for gw in &gateways {
        assert_eq!(gw.feed_metrics.resyncs(), 0);
        assert!(gw.feed_metrics.items() > 0);
    }
}

/// Card, point 7: a core that has no feed, refuses the token, is gone, is slow or answers
/// nonsense. Every request goes on, and the entries live as long as without a feed.
#[tokio::test]
async fn a_feed_that_does_not_work_changes_nothing() {
    let path = format!("{PREFIX}/invalidations");
    let answers = |f: fn() -> Response| {
        Router::new().route(&path, axum::routing::get(move || async move { f() }))
    };
    let failed = |e: &FeedError| matches!(e, FeedError::Failed(_));
    type IsWanted = fn(&FeedError) -> bool;
    let cases: [(&str, Router, IsWanted); 7] = [
        ("an older core", Router::new(), |e| {
            *e == FeedError::NotThere
        }),
        ("a refused token", router(Services::in_memory()), |e| {
            *e == FeedError::Refused
        }),
        (
            "an error",
            answers(|| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            failed,
        ),
        ("not JSON", answers(|| "hello".into_response()), failed),
        (
            "no cursor",
            answers(|| r#"{"cursor":"","items":[]}"#.into_response()),
            failed,
        ),
        (
            "an answer without end",
            answers(|| vec![b' '; 2 * 1024 * 1024].into_response()),
            failed,
        ),
        (
            "a redirect",
            answers(|| axum::response::Redirect::temporary("/other").into_response()),
            failed,
        ),
    ];
    for (what, core, is_wanted) in cases {
        let (base, server) = serve(core).await;
        let e = feed(&base).changes(None, Duration::ZERO).await.unwrap_err();
        assert!(is_wanted(&e), "{what}: {e:?}");
        assert!(!e.to_string().contains(GW_TOKEN));
        goes_on(what, &base).await;
        server.abort();
    }
    let slow = Router::new().fallback(std::future::pending::<()>);
    let (base, _server) = serve(slow).await;
    goes_on("a slow core", &base).await;
    goes_on("no core", "http://127.0.0.1:9").await;
    let none = HttpFeed::new(&base, None).unwrap();
    assert_eq!(
        none.changes(None, Duration::ZERO).await,
        Err(FeedError::Refused),
        "without a token it asks nobody"
    );
}

async fn goes_on(what: &str, base: &str) {
    let hosts = Arc::new(MemoryHostLookup::default());
    let gw = gateway(hosts.clone());
    let config = FollowerConfig {
        min_pause: Duration::from_millis(1),
        max_pause: Duration::from_millis(1),
        ..FollowerConfig::default()
    };
    let host = parse("garden.acme.ruumapps.localhost", "ruumapps.localhost").unwrap();
    hosts.set(
        host.clone(),
        Resolved {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: Uuid::now_v7(),
        },
    );
    let follower = spawn_follower(gw.clone(), feed(base), config);
    for _ in 0..40 {
        assert!(gw.hosts.lookup(&host).await.unwrap().is_some());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(hosts.lookups(), 1, "{what}: the entry stays in the cache");
    assert_eq!(gw.feed_metrics.last_answer_age(), None, "{what}");
    follower.abort();
}

fn percentiles(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |p: usize| times[(times.len() * p / 100).min(times.len() - 1)];
    println!(
        "{what}: n={} p50={:?} p99={:?} max={:?}",
        times.len(),
        at(50),
        at(99),
        at(100)
    );
}

/// The numbers of card GW-FEED: from the commit of a change to the dropped entry, and what the
/// row of the feed costs a write. Run it with `RUUM_SUITE_BACKEND=postgres` and `--nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement (a minute, Postgres)"]
async fn measure_the_feed() {
    use ruum_core::actor::{Actor, Context};
    use ruum_core::journal::{EventType, NewEntry, postgres as journal};
    use ruum_testkit::fixtures::{Backend, Who, seed};

    let backend = Backend::start().await;
    let (state, db) = backend.world().await;
    let db = db.expect("RUUM_SUITE_BACKEND=postgres");
    let world = seed(&state).await;
    let (tenant, app, folder) = (world.a.id, world.a.app, world.a.projects);
    let auth = BrowserSourceAuthenticator::with_token(SecretValue::new(GW_TOKEN));
    state.services.telemetry.set_browser_auth(Arc::new(auth));
    let (base, _server) = serve(ruum_api::internal::gateway::router(state)).await;
    let gw = gateway(Arc::default());
    let follower = spawn_follower(gw.clone(), feed(&base), FollowerConfig::default());
    until("the first answer", Duration::from_secs(5), || {
        gw.feed_metrics.last_answer_age().is_some()
    })
    .await;

    let ctx = Context {
        tenant,
        actor: Actor::user(world.a.user_id(Who::Member)),
        scope: None,
        idempotency_key: None,
    };
    let entry = |event, node| NewEntry {
        node_id: Some(node),
        revision: None,
        event,
        data: serde_json::json!({}),
    };
    let binding = AppBinding::live(tenant, app);
    let mut times = Vec::new();
    for i in 0..300_u64 {
        gw.core.session(&binding, "cookie").await.unwrap();
        // At any moment between two looks of the server.
        tokio::time::sleep(Duration::from_millis(i * 37 % 251)).await;
        let mut tx = journal::begin_tenant(db.pool(), tenant).await.unwrap();
        let changed = entry(EventType::AppSettingsChanged, app);
        journal::append(&mut tx, &ctx, changed).await.unwrap();
        tx.commit().await.unwrap();
        let began = Instant::now();
        while gw.core.cached_session(&binding, "cookie").is_some() {
            assert!(began.elapsed() < Duration::from_secs(1));
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        times.push(began.elapsed());
    }
    percentiles("commit to dropped", times);
    follower.abort();

    // In turns, so that a busy server counts for all three.
    let kinds = [
        ("write, no row", EventType::NodeCreated, folder),
        (
            "write, a row about an app",
            EventType::AppSettingsChanged,
            app,
        ),
        ("write, a row about a folder", EventType::GrantAdded, folder),
    ];
    let mut times = [Vec::new(), Vec::new(), Vec::new()];
    for _ in 0..2000 {
        for (i, (_, event, node)) in kinds.iter().enumerate() {
            let began = Instant::now();
            let mut tx = journal::begin_tenant(db.pool(), tenant).await.unwrap();
            journal::append(&mut tx, &ctx, entry(*event, *node))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            times[i].push(began.elapsed());
        }
    }
    for ((what, ..), times) in kinds.iter().zip(times) {
        percentiles(what, times);
    }
    for (what, event, node) in kinds {
        let began = Instant::now();
        let mut tx = journal::begin_tenant(db.pool(), tenant).await.unwrap();
        for _ in 0..5000 {
            journal::append(&mut tx, &ctx, entry(event, node))
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        println!("5000 in one transaction, {what}: {:?}", began.elapsed());
    }
    db.finish().await;
    backend.finish().await;
}
