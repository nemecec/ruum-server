//! End-to-end tests of card W-3c through the real `ruum-gateway` handler and real `ruum-api`
//! internal listener (`/internal/gateway/v1/metrics` and `/internal/gateway/v1/telemetry`):
//!
//! - a scripted burst of 5xx that five admitted visitors get through the gateway flushes
//!   server-side counts to the core and triggers automatic rollback to the previous live
//!   version, writing `app.rolled_back` and opening an issue with actor "the app";
//! - one visitor's burst of app 5xx and slow GETs never rolls back, and a flood of good
//!   requests never blocks a rollback (the rule counts visitors, not requests);
//! - a request with a body never counts a gateway timeout; a GET that times out does;
//! - a report sent twice (a lost answer) is counted once;
//! - gateway 502 (crashed sandbox) counts as a server-side error while platform 503 (`OverLimit`)
//!   never counts as a deployment error;
//! - a visitor flood of 4xx from the app's own handler and a forged burst of browser error events
//!   through `POST /.ruum/v1/telemetry` never trigger an automatic rollback.

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, header};
use ruum_api::{ApiConfig, AppState};
use ruum_core::Services;
use ruum_core::actor::{Actor, Context, PrincipalKind};
use ruum_core::apps::rollback::{AutoRollbackConfig, evaluate_once};
use ruum_core::apps::settings::{Access, SettingsInput};
use ruum_core::apps::store::{
    ApprovalChange, Archive, DeploymentSource, DeploymentState, Environment, GatewayMetricTotals,
    NewDeployment, Release, ReleaseKind, RollbackWatchState,
};
use ruum_core::apps::{AppParts, CreateApp};
use ruum_core::identity::VerifiedLogin;
use ruum_core::identity::app_sign_in::wire::{
    ActivateDomainAnswer, ActivateDomainQuery, AgentAnswer, AgentRequest, DeploymentInfo,
    DeploymentQuery, EndSessionRequest, GatewayMetricsReport, LiveDeploymentInfo,
    LiveDeploymentQuery, PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse,
    SessionInfo, SessionRequest, UpstreamAnswer, UpstreamQuery, UpstreamTold,
};
use ruum_core::journal::EventType;
use ruum_core::nodes::OnConflict;
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::source::BrowserSourceAuthenticator;
use ruum_gateway::core_api::{CoreApi, CoreResult, HttpCore, MetricsAnswer};
use ruum_gateway::host::{AppHost, MemoryHostLookup, Resolved};
use ruum_gateway::proxy::ProxyConfig;
use ruum_gateway::sandbox::{HoldConfig, Sandboxes};
use ruum_gateway::static_files::NoSiteFiles;
use ruum_gateway::telemetry::{HttpTelemetrySink, TelemetryConfig};
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::{Config, Gateway};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use uuid::Uuid;

const DOMAIN: &str = "ruumapps.localhost";
const TELEMETRY_TOKEN: &str = "gw-w3c-test-token-0123456789abcdef";

async fn spawn_status_upstream(status: StatusCode) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move || async move { (status, "reply") });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// An upstream that answers after `delay` (slower than the gateway's first-byte timeout).
async fn spawn_slow_upstream(delay: std::time::Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move || async move {
        tokio::time::sleep(delay).await;
        (StatusCode::OK, "late")
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// The real core over HTTP, except that an app session cookie `member-N` is a person the
/// workspace admitted, `outsider-N` a signed-in outsider of the public app (no `use`), and
/// `account-N` a signed-in outsider of a `signed_in` publication: `use` through `user:*`, so
/// `allowed` but not `admitted`, as the real core answers (`t6_world.rs`
/// `signed_in_outsiders_count_as_one_visitor_for_the_automatic_rollback`). The core's sign-in
/// flow is tested elsewhere; here only the visitor kinds matter.
struct SessionCore {
    http: HttpCore,
}

#[async_trait]
impl CoreApi for SessionCore {
    async fn deployment(&self, q: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
        self.http.deployment(q).await
    }
    async fn redeem(&self, r: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        self.http.redeem(r).await
    }
    async fn session(&self, r: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
        let (allowed, admitted) = if r.session.starts_with("member-") {
            (true, true)
        } else if r.session.starts_with("outsider-") {
            (false, false)
        } else if r.session.starts_with("account-") {
            (true, false)
        } else {
            return Ok(None);
        };
        Ok(Some(SessionInfo {
            sub: format!("sub-{}", r.session),
            allowed,
            roles: Vec::new(),
            admitted,
            session_id: None,
        }))
    }
    async fn end_session(&self, r: &EndSessionRequest) -> CoreResult<()> {
        self.http.end_session(r).await
    }
    async fn agent(&self, r: &AgentRequest) -> CoreResult<AgentAnswer> {
        self.http.agent(r).await
    }
    async fn partner_key(&self, q: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
        self.http.partner_key(q).await
    }
    async fn live_deployment(
        &self,
        q: &LiveDeploymentQuery,
    ) -> CoreResult<Option<LiveDeploymentInfo>> {
        self.http.live_deployment(q).await
    }
    async fn activate_domain(
        &self,
        q: &ActivateDomainQuery,
    ) -> CoreResult<Option<ActivateDomainAnswer>> {
        self.http.activate_domain(q).await
    }
    async fn report_metrics(&self, report: &GatewayMetricsReport) -> CoreResult<MetricsAnswer> {
        self.http.report_metrics(report).await
    }
}

struct MockSandboxes {
    answer: Mutex<UpstreamAnswer>,
    /// The core says that the platform is at fault (card PUBLISH-2).
    platform_fault: std::sync::atomic::AtomicBool,
}

impl MockSandboxes {
    fn new(answer: UpstreamAnswer) -> Self {
        Self {
            answer: Mutex::new(answer),
            platform_fault: Default::default(),
        }
    }

    fn set(&self, answer: UpstreamAnswer) {
        *self.answer.lock().unwrap() = answer;
    }
}

#[async_trait]
impl Sandboxes for MockSandboxes {
    async fn upstream(&self, _: &UpstreamQuery) -> CoreResult<UpstreamAnswer> {
        Ok(self.answer.lock().unwrap().clone())
    }

    async fn upstream_told(&self, q: &UpstreamQuery) -> CoreResult<UpstreamTold> {
        Ok(UpstreamTold {
            answer: self.upstream(q).await?,
            platform_fault: self
                .platform_fault
                .load(std::sync::atomic::Ordering::SeqCst),
        })
    }
}

struct Scene {
    services: Services,
    gw: Arc<Gateway>,
    sandboxes: Arc<MockSandboxes>,
    tenant: ruum_core::TenantId,
    owner_ctx: Context,
    app_id: ruum_core::NodeId,
    host_name: String,
    internal_url: String,
    hosts: Arc<MemoryHostLookup>,
    proxy: ProxyConfig,
    v1_id: Uuid,
    v2_id: Uuid,
}

/// A gateway process on the scene's core (each one has its own `gateway_id` and visitor key).
fn gateway(
    hosts: Arc<MemoryHostLookup>,
    internal_url: &str,
    sandboxes: Arc<MockSandboxes>,
    proxy: ProxyConfig,
) -> Arc<Gateway> {
    let sink = Arc::new(
        HttpTelemetrySink::new(internal_url, Some(SecretValue::new(TELEMETRY_TOKEN))).unwrap(),
    );
    Arc::new(
        Gateway::new(
            Config {
                apps_domain: DOMAIN.into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts,
            Arc::new(SessionCore {
                http: HttpCore::new(internal_url)
                    .unwrap()
                    .with_token(Some(SecretValue::new(TELEMETRY_TOKEN))),
            }),
            UserTokenSigner::generate("https://ruum.localhost"),
            Arc::new(NoSiteFiles),
        )
        .with_sandboxes(sandboxes, HoldConfig::default())
        .with_proxy(proxy)
        .with_telemetry(sink, TelemetryConfig::default()),
    )
}

impl Scene {
    /// Another gateway replica in front of the same core.
    fn replica(&self) -> Arc<Gateway> {
        gateway(
            self.hosts.clone(),
            &self.internal_url,
            self.sandboxes.clone(),
            self.proxy.clone(),
        )
    }
}

async fn setup_scene(sandbox_app: bool) -> Scene {
    setup_scene_with(sandbox_app, ProxyConfig::default()).await
}

async fn setup_scene_with(sandbox_app: bool, proxy: ProxyConfig) -> Scene {
    let (mut services, handles) = Services::in_memory_with_handles();
    let mut parts = AppParts::memory(Some(handles.journal.clone()));
    parts.config.apps_domain = DOMAIN.into();
    ruum_core::apps::install(&mut services, parts).unwrap();
    if sandbox_app {
        let registry = ruum_core::runtime::MemoryRegistry::new();
        let usage = Arc::new(ruum_core::runtime::MemoryUsage::new());
        services
            .apps
            .set_node22(ruum_core::apps::deployments::node22::Node22 {
                builder: Arc::new(ruum_core::runtime::MemoryBuilder::new(registry, usage)),
                settings: Default::default(),
                tokens: None,
            });
    }
    services
        .telemetry
        .set_browser_auth(Arc::new(BrowserSourceAuthenticator::with_token(
            SecretValue::new(TELEMETRY_TOKEN),
        )));

    let owner = services
        .identity
        .upsert_from_login(&VerifiedLogin {
            issuer: "https://issuer.example".into(),
            subject: format!("w3c-gw-{}", Uuid::now_v7().simple()),
            email: Some("w3c-owner@example.test".into()),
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
                custom_domains: None,
                by: "admin@ruum.test".into(),
            },
        )
        .await
        .unwrap();
    let owner_ctx = Context {
        tenant: team.id,
        actor: Actor::user(owner.id),
        scope: None,
        idempotency_key: None,
    };
    let app = services
        .apps
        .create(
            &owner_ctx,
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

    let manifest = if sandbox_app {
        serde_json::json!({ "runtime": "node22" })
    } else {
        serde_json::json!({ "runtime": "static" })
    };
    let make_dep = |id: Uuid, label: &str| NewDeployment {
        id,
        app_node_id: app.node.id,
        environment: Environment::Live,
        state: DeploymentState::Live,
        short_id: ruum_core::apps::slugs::short_id(),
        label: Some(label.into()),
        draft: None,
        source: DeploymentSource {
            kind: "file".into(),
            node_id: None,
            version_id: None,
            files: None,
        },
        archive: Archive {
            content_hash: *blake3::hash(label.as_bytes()).as_bytes(),
            size: 16,
            chunks: vec![1, 2, 3],
        },
        manifest: Some(manifest.clone()),
        stages: serde_json::json!([]),
        migrations: serde_json::json!([]),
        published_from: None,
        expires_at: None,
        image_digest: sandbox_app.then(|| {
            ruum_core::runtime::OciDigest::of(label.as_bytes())
                .as_str()
                .to_owned()
        }),
        new_chunks: Vec::new(),
    };

    let v1_id = Uuid::now_v7();
    let v2_id = Uuid::now_v7();
    if !sandbox_app {
        // Put a minimal static index for v1 so automatic rollback can copy v1's site.
        services
            .apps
            .sites()
            .write_site(
                team.id,
                v1_id,
                &[(
                    "index.html".into(),
                    bytes::Bytes::from_static(b"<h1>v1</h1>"),
                )],
                None,
            )
            .await
            .unwrap();
    }
    let first = Uuid::now_v7();
    services
        .apps
        .store()
        .release(
            &owner_ctx,
            make_dep(first, "seed"),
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
    services
        .apps
        .store()
        .release(
            &owner_ctx,
            make_dep(v1_id, "v1"),
            Release {
                kind: ReleaseKind::Publish,
                expected_live: Some(first),
                restored_from: None,
                rollback_of: None,
                approval_id: None,
                migrations_applied: 0,
                rollback: None,
            },
        )
        .await
        .unwrap();
    assert!(
        services
            .apps
            .store()
            .resolve_rollback_watch(
                team.id,
                v1_id,
                None,
                RollbackWatchState::Passed,
                ruum_core::now(),
                Some(ruum_core::apps::rollback::PASSED_CLEAN),
                None,
                None
            )
            .await
            .unwrap()
    );
    // Five people of the workspace used v1 in the hour before (card W-3e).
    let used = services
        .apps
        .store()
        .record_gateway_metrics(
            team.id,
            &[ruum_core::apps::store::GatewayMetricSlot {
                tenant_id: team.id,
                app_node_id: app.node.id,
                deployment_id: v1_id,
                gateway_id: Uuid::now_v7(),
                slot_at: ruum_core::now(),
                requests: 5,
                upstream_5xx: 0,
                gateway_5xx: 0,
                sources: 5,
                error_sources: 0,
                anonymous: false,
                anonymous_error: false,
                people: 5,
                error_people: 0,
            }],
            ruum_core::now(),
        )
        .await
        .unwrap();
    assert_eq!(used, 1);
    services
        .apps
        .store()
        .release(
            &owner_ctx,
            make_dep(v2_id, "v2"),
            Release {
                kind: ReleaseKind::Publish,
                expected_live: Some(v1_id),
                restored_from: None,
                rollback_of: None,
                approval_id: None,
                migrations_applied: 0,
                rollback: None,
            },
        )
        .await
        .unwrap();

    // Start the real internal listener of the core.
    let state = AppState::new(services.clone(), ApiConfig::default());
    let internal_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal_addr = internal_l.local_addr().unwrap();
    let internal_router = ruum_api::internal::router(
        state,
        ruum_api::internal::TlsAskConfig::for_content_url("https://content.ruumapps.localhost", 20)
            .with_apps_domain(DOMAIN),
    );
    tokio::spawn(async move {
        let _ = axum::serve(internal_l, internal_router).await;
    });
    let internal_url = format!("http://{internal_addr}");

    let tenant_slug = services
        .apps
        .store()
        .tenant_settings(team.id)
        .await
        .unwrap()
        .unwrap()
        .slug;
    let app_host = AppHost {
        tenant_slug: tenant_slug.clone(),
        app_slug: app.slug.clone(),
        short_id: None,
    };
    let host_name = format!("{}.{}.{DOMAIN}", app.slug, tenant_slug);
    let hosts = Arc::new(MemoryHostLookup::default());
    hosts.set(
        app_host.clone(),
        Resolved {
            tenant_id: team.id,
            app_id: app.node.id,
            deployment_id: v2_id,
        },
    );
    let sandboxes = Arc::new(MockSandboxes::new(UpstreamAnswer::NotRunning));
    let gw = gateway(
        hosts.clone(),
        &internal_url,
        sandboxes.clone(),
        proxy.clone(),
    );

    Scene {
        services,
        gw,
        sandboxes,
        tenant: team.id,
        owner_ctx,
        app_id: app.node.id,
        host_name,
        internal_url,
        hosts,
        proxy,
        v1_id,
        v2_id,
    }
}

async fn get_app(gw: &Arc<Gateway>, host: &str, path: &str) -> StatusCode {
    send_as(gw, host, Method::GET, path, None, None).await
}

/// A request as the visitor with app session `session` (`None`: anonymous).
async fn send_as(
    gw: &Arc<Gateway>,
    host: &str,
    method: Method,
    path: &str,
    session: Option<&str>,
    body: Option<&'static str>,
) -> StatusCode {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host);
    if let Some(s) = session {
        b = b.header(header::COOKIE, format!("__Host-ruum_app={s}"));
    }
    let req = match body {
        Some(text) => b
            .header(header::CONTENT_TYPE, "text/plain")
            .header(header::CONTENT_LENGTH, text.len())
            .body(Body::from(text))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    ruum_gateway::handle(State(gw.clone()), req).await.status()
}

/// The counts the core holds for `deployment`.
async fn totals(sc: &Scene, deployment: Uuid) -> GatewayMetricTotals {
    let now = ruum_core::now();
    sc.services
        .apps
        .store()
        .gateway_metric_totals(
            sc.tenant,
            sc.app_id,
            deployment,
            now - time::Duration::hours(1),
            now + time::Duration::hours(1),
        )
        .await
        .unwrap()
}

async fn live_of(sc: &Scene) -> Option<Uuid> {
    sc.services
        .apps
        .store()
        .get_app(sc.tenant, sc.app_id)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id
}

#[tokio::test]
async fn scripted_5xx_burst_through_gateway_triggers_auto_rollback_and_issue() {
    let sc = setup_scene(false).await;
    let bad_upstream = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    sc.gw.upstreams.set(sc.v2_id, &bad_upstream);

    // Five people the workspace admitted get server errors.
    for i in 0..5 {
        let member = format!("member-{i}");
        for _ in 0..5 {
            let status = send_as(
                &sc.gw,
                &sc.host_name,
                Method::GET,
                "/broken",
                Some(&member),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    let flushed = sc.gw.flush_metrics().await.unwrap();
    assert_eq!(flushed, 1);

    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 25);
    assert_eq!(t.upstream_5xx, 25);
    assert_eq!(t.gateway_5xx, 0);
    assert_eq!((t.sources, t.error_sources), (5, 5));
    assert!(!t.anonymous);

    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1, "{round:?}");

    let live = sc
        .services
        .apps
        .store()
        .get_app(sc.tenant, sc.app_id)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id
        .unwrap();
    assert_ne!(live, sc.v2_id);

    let v2 = sc
        .services
        .apps
        .store()
        .get_deployment(sc.tenant, sc.app_id, sc.v2_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v2.state, DeploymentState::RolledBack);

    let entries: Vec<_> = sc
        .services
        .journal
        .read(&sc.owner_ctx, None, 1000)
        .await
        .unwrap()
        .items
        .into_iter()
        .filter(|e| e.node_id == Some(sc.app_id) && e.event == EventType::AppRolledBack)
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor.actor.kind, PrincipalKind::App);
    assert_eq!(entries[0].data["reason"], "error_rate");

    let watch = sc
        .services
        .apps
        .store()
        .get_rollback_watch(sc.tenant, sc.v2_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RolledBack);
    assert!(watch.issue_node_id.is_some());
    let new_live = sc
        .services
        .apps
        .store()
        .get_deployment(sc.tenant, sc.app_id, live)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new_live.published_from, Some(sc.v1_id));
}

#[tokio::test]
async fn gateway_502_counts_while_over_limit_503_never_triggers_rollback() {
    let sc = setup_scene(true).await;

    // 1. Platform 503 OverLimit: visitor cannot force a rollback by exhausting workspace limits.
    sc.sandboxes.set(UpstreamAnswer::OverLimit);
    for _ in 0..30 {
        let status = get_app(&sc.gw, &sc.host_name, "/").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 0);
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);

    // 2. Crashed sandbox -> gateway 502: counts as `gateway_5xx` for five admitted people
    //    who all met the same crashed instance.
    sc.sandboxes.set(UpstreamAnswer::Crashed);
    for i in 0..5 {
        let member = format!("member-{i}");
        for _ in 0..5 {
            let status =
                send_as(&sc.gw, &sc.host_name, Method::GET, "/", Some(&member), None).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY);
        }
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);

    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 25);
    assert_eq!(t.gateway_5xx, 25);
    assert_eq!(t.upstream_5xx, 0);
    assert_eq!(t.visitors_with_errors(), 5);

    // Several visitors can all meet the same crashed instance.
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!((round.still_watching, round.rollback_blocked), (1, 0));
    let app = sc
        .services
        .apps
        .store()
        .get_app(sc.tenant, sc.app_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(app.live_deployment_id, Some(sc.v2_id));
}

/// RELIABILITY-6: a drained node, or a runtime that does not answer, gives five people of the
/// workspace a `502` right after a good publish. The core says that it was the platform, so no
/// error of the app is counted and the release stays.
#[tokio::test]
async fn a_platform_fault_never_counts_towards_a_rollback() {
    let sc = setup_scene(true).await;
    sc.sandboxes
        .platform_fault
        .store(true, std::sync::atomic::Ordering::SeqCst);
    for answer in [UpstreamAnswer::Crashed, UpstreamAnswer::NotRunning] {
        sc.sandboxes.set(answer);
        for i in 0..5 {
            let member = format!("member-{i}");
            let status =
                send_as(&sc.gw, &sc.host_name, Method::GET, "/", Some(&member), None).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY);
        }
    }
    sc.gw.flush_metrics().await.unwrap();
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!((t.gateway_5xx, t.visitors_with_errors()), (0, 0));
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!((round.rolled_back, round.rollback_blocked), (0, 0));
    assert_eq!(live_of(&sc).await, Some(sc.v2_id));
}

/// An app on a new address that answers `200`; its URL and its task.
async fn listening_app() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(async || StatusCode::OK);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, server)
}

/// RELIABILITY-6 with backlog P-92: the instance goes away under an address that the gateway remembers.
/// A request with a body finds that out before anything of the body is sent, and the core says what is
/// true now. It counts only when the app is at fault.
#[tokio::test]
async fn a_body_that_finds_no_instance_counts_only_when_the_app_is_at_fault() {
    let (moved, _other) = listening_app().await;
    let (ok, gone, starting) = (
        StatusCode::OK,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
    );
    // (the core's answer after the instance went, with the platform's fault, the visitor's answer,
    // counted)
    for (after, fault, answer, counted) in [
        (Some(UpstreamAnswer::Crashed), true, gone, 0),
        (Some(UpstreamAnswer::Starting), false, starting, 0),
        (Some(UpstreamAnswer::Ready { url: moved }), false, ok, 0),
        (Some(UpstreamAnswer::Crashed), false, gone, 1),
        // The same address: the instance is there and does not listen (yet), as for a `GET`.
        (None, false, starting, 0),
    ] {
        let sc = setup_scene(true).await;
        let (url, server) = listening_app().await;
        let same = UpstreamAnswer::Ready { url };
        sc.sandboxes.set(same.clone());
        let send = async || {
            send_as(
                &sc.gw,
                &sc.host_name,
                Method::POST,
                "/",
                Some("member-a"),
                Some("a body"),
            )
            .await
        };
        assert_eq!(send().await, StatusCode::OK);
        server.abort();
        let _ = server.await;
        let what = format!("{after:?} {fault}");
        sc.sandboxes.set(after.unwrap_or(same));
        sc.sandboxes
            .platform_fault
            .store(fault, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(send().await, answer, "{what}");
        sc.gw.flush_metrics().await.unwrap();
        assert_eq!(totals(&sc, sc.v2_id).await.gateway_5xx, counted, "{what}");
    }
}

/// RELIABILITY-6 (Kimi r6, 4): the core names another address, and that instance goes away too, right
/// after the gateway's check. A request without a body had its second try then, and one with a body is
/// not sent twice: the core says whose fault it is.
#[tokio::test]
async fn a_second_try_that_finds_no_instance_counts_only_when_the_app_is_at_fault() {
    for (method, body) in [(Method::GET, None), (Method::POST, Some("a body"))] {
        for (fault, counted) in [(true, 0), (false, 1)] {
            let sc = setup_scene(true).await;
            let (url, server) = listening_app().await;
            sc.sandboxes.set(UpstreamAnswer::Ready { url });
            let who = Some("member-a");
            let send =
                async || send_as(&sc.gw, &sc.host_name, method.clone(), "/", who, body).await;
            assert_eq!(send().await, StatusCode::OK);
            server.abort();
            let _ = server.await;
            // It takes the connection of the gateway's check and goes away.
            let next = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", next.local_addr().unwrap());
            let checked = tokio::spawn(async move { next.accept().await.is_ok() });
            sc.sandboxes.set(UpstreamAnswer::Ready { url });
            sc.sandboxes
                .platform_fault
                .store(fault, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(send().await, StatusCode::BAD_GATEWAY);
            assert!(checked.await.unwrap(), "there was no second try");
            sc.gw.flush_metrics().await.unwrap();
            assert_eq!(
                totals(&sc, sc.v2_id).await.gateway_5xx,
                counted,
                "{method} {fault}"
            );
        }
    }
}

/// A server that keeps its connections open and counts the requests in `hits`. Once `silent` is set, it
/// closes a connection at its next request without an answer. The task takes connections; the open
/// ones live on without it.
async fn kept_open(
    hits: Arc<std::sync::atomic::AtomicUsize>,
    silent: Arc<std::sync::atomic::AtomicBool>,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::sync::atomic::Ordering::SeqCst;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (hits, silent) = (hits.clone(), silent.clone());
            tokio::spawn(async move {
                let (mut head, mut chunk) = (Vec::new(), [0u8; 1024]);
                while let Ok(n @ 1..) = stream.read(&mut chunk).await {
                    head.extend_from_slice(&chunk[..n]);
                    if !head.ends_with(b"\r\n\r\n") {
                        continue;
                    }
                    head.clear();
                    hits.fetch_add(1, SeqCst);
                    let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
                    if silent.load(SeqCst) || stream.write_all(ok).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (url, task)
}

/// GATEWAY-LOAD's new try (backlog T-101) next to the second address of a sandbox (Kimi's review of the
/// integrated tip of run 47): a `GET` that a kept connection lost, and that went to another address
/// because nobody listens at the first one any more, has no further try there. An app gets it twice at most.
#[tokio::test]
async fn a_request_that_was_sent_again_gets_no_further_try_at_another_address() {
    use std::sync::atomic::Ordering::SeqCst;
    let sc = setup_scene(true).await;
    let (hits, silent) = (Arc::default(), Arc::default());
    let (first, stops) = kept_open(Arc::clone(&hits), Arc::clone(&silent)).await;
    let (second, _stays) = kept_open(Arc::clone(&hits), Arc::clone(&silent)).await;
    let who = Some("member-a");
    let get = async || send_as(&sc.gw, &sc.host_name, Method::GET, "/", who, None).await;
    // The gateway has an open connection to each address, and remembers the first one.
    for url in [&second, &first] {
        sc.gw.sandboxes.forget(&UpstreamQuery {
            tenant_id: sc.tenant,
            app_id: sc.app_id,
            deployment_id: sc.v2_id,
            environment: ruum_core::identity::app_sign_in::AppEnv::Live,
        });
        sc.sandboxes.set(UpstreamAnswer::Ready { url: url.clone() });
        assert_eq!(get().await, StatusCode::OK);
    }
    stops.abort();
    let _ = stops.await;
    sc.sandboxes.set(UpstreamAnswer::Ready { url: second });
    silent.store(true, SeqCst);
    hits.store(0, SeqCst);
    assert_eq!(get().await, StatusCode::BAD_GATEWAY);
    assert_eq!(hits.load(SeqCst), 2);
}

/// RELIABILITY-6 (Kimi r7, 4): no sandbox directory is the platform's fault.
#[tokio::test]
async fn a_gateway_without_a_sandbox_directory_blames_no_app() {
    use ruum_gateway::sandbox::NoSandboxes;
    let q = UpstreamQuery {
        tenant_id: ruum_core::TenantId::new(),
        app_id: ruum_core::NodeId::new(),
        deployment_id: Uuid::now_v7(),
        environment: ruum_core::identity::app_sign_in::AppEnv::Live,
    };
    assert!(NoSandboxes.upstream_told(&q).await.unwrap().platform_fault);
}

/// RELIABILITY-6 (Kimi r7, 5): the core does not answer the question whose fault it is. Nobody
/// knows, so the app is not blamed.
#[tokio::test]
async fn no_answer_of_the_core_blames_no_app() {
    use ruum_gateway::sandbox::SandboxHold;
    struct Silent(bool);
    #[async_trait]
    impl Sandboxes for Silent {
        async fn upstream(&self, _: &UpstreamQuery) -> CoreResult<UpstreamAnswer> {
            if self.0 {
                std::future::pending::<()>().await;
            }
            Err(ruum_gateway::core_api::CoreError("no core".into()))
        }
    }
    for hangs in [true, false] {
        let hold = SandboxHold::new(Arc::new(Silent(hangs)), HoldConfig::default());
        let q = UpstreamQuery {
            tenant_id: ruum_core::TenantId::new(),
            app_id: ruum_core::NodeId::new(),
            deployment_id: Uuid::now_v7(),
            environment: ruum_core::identity::app_sign_in::AppEnv::Live,
        };
        let now = tokio::time::Instant::now();
        assert!(hold.taken_away(&q, "http://127.0.0.1:9", now).await);
    }
}

/// RELIABILITY-6 (Kimi r6, 5): an address of the core that is none is the core's mistake.
#[tokio::test]
async fn a_malformed_address_of_the_core_does_not_count() {
    let sc = setup_scene(true).await;
    sc.sandboxes.set(UpstreamAnswer::Ready {
        url: "ftp://nowhere/path".into(),
    });
    let who = Some("member-a");
    let status = send_as(&sc.gw, &sc.host_name, Method::GET, "/", who, None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    sc.gw.flush_metrics().await.unwrap();
    assert_eq!(totals(&sc, sc.v2_id).await.gateway_5xx, 0);
}

#[tokio::test]
async fn visitor_4xx_flood_and_forged_browser_telemetry_never_trigger_rollback() {
    let sc = setup_scene(false).await;
    let client_err_upstream = spawn_status_upstream(StatusCode::NOT_FOUND).await;
    sc.gw.upstreams.set(sc.v2_id, &client_err_upstream);

    // 1. Visitor flood of 60 404 responses from the app's own handler.
    for _ in 0..60 {
        let status = get_app(&sc.gw, &sc.host_name, "/missing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);

    // 2. Forged burst of browser error events through `POST /.ruum/v1/telemetry`.
    let at = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let events: Vec<_> = (0..30)
        .map(|i| {
            serde_json::json!({
                "kind": "error",
                "at": at,
                "message": format!("TypeError: forged browser error {i}"),
                "route": "/",
            })
        })
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({ "events": events })).unwrap();
    let tel_req = Request::builder()
        .method(Method::POST)
        .uri("/.ruum/v1/telemetry")
        .header(header::HOST, &sc.host_name)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let tel_resp = ruum_gateway::handle(State(sc.gw.clone()), tel_req).await;
    assert_eq!(tel_resp.status(), StatusCode::ACCEPTED);
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 0);

    // Neither 4xx floods nor browser telemetry count as server-side 5xx.
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 60);
    assert_eq!(t.errors_5xx(), 0);
    assert_eq!(t.visitors_with_errors(), 0);

    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(round.still_watching, 1);

    let live = sc
        .services
        .apps
        .store()
        .get_app(sc.tenant, sc.app_id)
        .await
        .unwrap()
        .unwrap()
        .live_deployment_id;
    assert_eq!(live, Some(sc.v2_id));
}

#[tokio::test]
async fn one_visitors_burst_of_app_5xx_and_slow_gets_never_rolls_back() {
    let proxy = ProxyConfig {
        first_byte: std::time::Duration::from_millis(200),
        ..ProxyConfig::default()
    };
    let sc = setup_scene_with(false, proxy).await;
    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    let slow = spawn_slow_upstream(std::time::Duration::from_secs(2)).await;

    // One admitted person and the anonymous visitors (a new cookie each time, or none), and
    // a signed-in outsider with many accounts, send failing requests to a route that fails
    // and slow GETs that pass the first-byte timeout.
    sc.gw.upstreams.set(sc.v2_id, &bad);
    for _ in 0..40 {
        let s = send_as(
            &sc.gw,
            &sc.host_name,
            Method::GET,
            "/boom",
            Some("member-mallory"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
        let s = send_as(&sc.gw, &sc.host_name, Method::GET, "/boom", None, None).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }
    for i in 0..20 {
        let account = format!("outsider-{i}");
        let s = send_as(
            &sc.gw,
            &sc.host_name,
            Method::GET,
            "/boom",
            Some(&account),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }
    sc.gw.upstreams.set(sc.v2_id, &slow);
    for _ in 0..3 {
        let s = send_as(
            &sc.gw,
            &sc.host_name,
            Method::GET,
            "/slow",
            Some("member-mallory"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::GATEWAY_TIMEOUT);
        let s = send_as(&sc.gw, &sc.host_name, Method::GET, "/slow", None, None).await;
        assert_eq!(s, StatusCode::GATEWAY_TIMEOUT);
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);

    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 106);
    assert_eq!(t.upstream_5xx, 100);
    assert_eq!(t.gateway_5xx, 6);
    // 106 failed requests, but two visitors: one person, and everyone else as one.
    assert_eq!(t.visitors_with_errors(), 2);
    assert_eq!(t.visitors(), 2);

    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0, "{round:?}");
    assert_eq!(round.still_watching, 1, "{round:?}");
    assert_eq!(live_of(&sc).await, Some(sc.v2_id));
}

#[tokio::test]
async fn a_flood_of_good_requests_never_blocks_a_rollback() {
    let sc = setup_scene(false).await;
    let good = spawn_status_upstream(StatusCode::OK).await;
    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;

    // One person and the anonymous visitors flood the new version with good requests.
    sc.gw.upstreams.set(sc.v2_id, &good);
    for _ in 0..300 {
        assert_eq!(
            send_as(
                &sc.gw,
                &sc.host_name,
                Method::GET,
                "/",
                Some("member-flood"),
                None
            )
            .await,
            StatusCode::OK
        );
        assert_eq!(get_app(&sc.gw, &sc.host_name, "/").await, StatusCode::OK);
    }
    // Five other people get server errors: 5 of 7 visitors, while only 5 of 605 requests.
    sc.gw.upstreams.set(sc.v2_id, &bad);
    for i in 0..5 {
        let member = format!("member-{i}");
        assert_eq!(
            send_as(
                &sc.gw,
                &sc.host_name,
                Method::GET,
                "/x",
                Some(&member),
                None
            )
            .await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 605);
    assert_eq!((t.visitors(), t.visitors_with_errors()), (7, 5));

    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1, "{round:?}");
    assert_ne!(live_of(&sc).await, Some(sc.v2_id));
}

#[tokio::test]
async fn a_request_with_a_body_never_counts_a_timeout_and_a_get_does() {
    let proxy = ProxyConfig {
        first_byte: std::time::Duration::from_millis(200),
        ..ProxyConfig::default()
    };
    let sc = setup_scene_with(false, proxy).await;
    let slow = spawn_slow_upstream(std::time::Duration::from_secs(2)).await;
    sc.gw.upstreams.set(sc.v2_id, &slow);

    // A POST with a body that the app answers too late: a slow upload may be the visitor's
    // doing, so nothing is counted.
    let s = send_as(
        &sc.gw,
        &sc.host_name,
        Method::POST,
        "/upload",
        Some("member-a"),
        Some("a body"),
    )
    .await;
    assert_eq!(s, StatusCode::GATEWAY_TIMEOUT);
    assert!(sc.gw.metrics.snapshot().is_empty());
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 0);

    // A GET that times out counts one gateway 5xx.
    let s = send_as(
        &sc.gw,
        &sc.host_name,
        Method::GET,
        "/",
        Some("member-a"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::GATEWAY_TIMEOUT);
    let snap = sc.gw.metrics.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(
        (snap[0].requests, snap[0].gateway_5xx, snap[0].upstream_5xx),
        (1, 1, 0)
    );
    assert_eq!((snap[0].sources, snap[0].error_sources), (1, 1));
}

#[tokio::test]
async fn a_report_sent_again_is_counted_once() {
    let sc = setup_scene(false).await;
    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    sc.gw.upstreams.set(sc.v2_id, &bad);
    for i in 0..3 {
        let member = format!("member-{i}");
        send_as(&sc.gw, &sc.host_name, Method::GET, "/", Some(&member), None).await;
    }
    // The same report three times (an answer lost after the core stored it, twice).
    let report = GatewayMetricsReport {
        gateway_id: sc.gw.metrics.gateway_id(),
        samples: sc
            .gw
            .metrics
            .pending()
            .into_iter()
            .map(|p| p.sample)
            .collect(),
    };
    let core = HttpCore::new(&sc.internal_url)
        .unwrap()
        .with_token(Some(SecretValue::new(TELEMETRY_TOKEN)));
    // Without the gateway's credential, or with another one, the core counts nothing (I8-01).
    for token in [None, Some(SecretValue::new(format!("{TELEMETRY_TOKEN}x")))] {
        let forger = HttpCore::new(&sc.internal_url).unwrap().with_token(token);
        assert!(forger.report_metrics(&report).await.is_err());
    }
    let nothing = totals(&sc, sc.v2_id).await;
    assert_eq!((nothing.requests, nothing.upstream_5xx), (0, 0));
    for _ in 0..3 {
        assert_eq!(
            core.report_metrics(&report).await.unwrap(),
            MetricsAnswer::Stored
        );
    }
    // And the gateway's own flush of the same counts.
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 3);
    assert_eq!(t.upstream_5xx, 3);
    assert_eq!((t.sources, t.error_sources), (3, 3));

    // Two more requests: the slot's total, not a sum of reports.
    send_as(
        &sc.gw,
        &sc.host_name,
        Method::GET,
        "/",
        Some("member-0"),
        None,
    )
    .await;
    send_as(
        &sc.gw,
        &sc.host_name,
        Method::GET,
        "/",
        Some("member-9"),
        None,
    )
    .await;
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 5);
    assert_eq!((t.sources, t.error_sources), (4, 4));

    // A report with stale, future, foreign-tenant or impossible samples stores nothing.
    let mut bad_samples = report.samples.clone();
    for s in &mut bad_samples {
        s.slot_at = ruum_core::now() - time::Duration::hours(3);
    }
    let mut future = report.samples[0].clone();
    future.slot_at = ruum_core::now() + time::Duration::hours(1);
    future.requests = 1_000;
    bad_samples.push(future);
    let mut impossible = report.samples[0].clone();
    impossible.error_sources = impossible.sources + 1;
    impossible.requests = 1_000;
    bad_samples.push(impossible);
    let mut foreign = report.samples[0].clone();
    foreign.tenant_id = ruum_core::TenantId::new();
    foreign.requests = 1_000;
    bad_samples.push(foreign);
    let junk = GatewayMetricsReport {
        gateway_id: Uuid::now_v7(),
        samples: bad_samples,
    };
    assert_eq!(
        core.report_metrics(&junk).await.unwrap(),
        MetricsAnswer::Stored
    );
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 5);
}

/// Kimi round 7, finding 1: a report of 500 samples is larger than the real core takes
/// (`413`), and the gateway dropped it. The reports the gateway cuts by size reach the real
/// core through its internal route: a flush of more than 500 samples stores every one, this
/// deployment's counts among them.
#[tokio::test]
async fn a_flush_of_many_deployments_reaches_the_real_core() {
    let sc = setup_scene(false).await;
    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    sc.gw.upstreams.set(sc.v2_id, &bad);
    for i in 0..3 {
        let member = format!("member-{i}");
        send_as(&sc.gw, &sc.host_name, Method::GET, "/", Some(&member), None).await;
    }
    let pending = sc.gw.metrics.pending();
    assert_eq!(pending.len(), 1);
    let real = pending[0].sample.clone();
    // 1,200 samples of other deployments, with long numbers; this deployment's in between.
    let mut samples: Vec<_> = (0..1_200)
        .map(|_| {
            let mut s = real.clone();
            s.tenant_id = ruum_core::TenantId::new();
            s.app_id = ruum_core::NodeId::new();
            s.deployment_id = Uuid::now_v7();
            s.requests = 9_000_000_000_000_000_000;
            s.upstream_5xx = 1_000_000_000_000_000_000;
            s.gateway_5xx = 1_000_000_000_000_000_000;
            s.sources = 1_000_000_000_000;
            s.error_sources = 1_000_000_000_000;
            s
        })
        .collect();
    samples.insert(700, real);
    let gateway_id = sc.gw.metrics.gateway_id();
    let core = HttpCore::new(&sc.internal_url)
        .unwrap()
        .with_token(Some(SecretValue::new(TELEMETRY_TOKEN)));
    // A full batch of 500 samples is too large for the core.
    let full = GatewayMetricsReport {
        gateway_id,
        samples: samples[..ruum_gateway::metrics::MAX_FLUSH_BATCH].to_vec(),
    };
    assert_eq!(
        core.report_metrics(&full).await.unwrap(),
        MetricsAnswer::TooLarge
    );
    let batches = ruum_gateway::metrics::report_batches(&samples);
    assert!(batches.len() > 2, "{batches:?}");
    for b in batches {
        let report = GatewayMetricsReport {
            gateway_id,
            samples: samples[b].to_vec(),
        };
        assert_eq!(
            core.report_metrics(&report).await.unwrap(),
            MetricsAnswer::Stored
        );
    }
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!((t.requests, t.upstream_5xx), (3, 3));
    assert_eq!((t.sources, t.error_sources), (3, 3));
}

/// Review of round 2, finding 1: accounts of signed-in outsiders of a `signed_in` publication
/// (`allowed` through `user:*`, not `admitted`) are one visitor together. Twenty such accounts
/// with server errors never roll back, and three hundred with good requests never block the
/// rollback that five admitted people cause.
#[tokio::test]
async fn signed_in_publication_accounts_neither_force_nor_block_a_rollback() {
    let sc = setup_scene(false).await;
    let good = spawn_status_upstream(StatusCode::OK).await;
    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;

    sc.gw.upstreams.set(sc.v2_id, &bad);
    for i in 0..20 {
        let account = format!("account-{i}");
        let s = send_as(
            &sc.gw,
            &sc.host_name,
            Method::GET,
            "/",
            Some(&account),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!((t.visitors(), t.visitors_with_errors()), (1, 1));
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0, "{round:?}");
    assert_eq!(live_of(&sc).await, Some(sc.v2_id));

    sc.gw.upstreams.set(sc.v2_id, &good);
    for i in 20..320 {
        let account = format!("account-{i}");
        let s = send_as(
            &sc.gw,
            &sc.host_name,
            Method::GET,
            "/",
            Some(&account),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }
    sc.gw.upstreams.set(sc.v2_id, &bad);
    for i in 0..5 {
        let member = format!("member-{i}");
        let s = send_as(&sc.gw, &sc.host_name, Method::GET, "/", Some(&member), None).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 325);
    // 300 good accounts are one visitor with the 20 failed ones: 6 of 6 visitors failed.
    assert_eq!((t.visitors(), t.visitors_with_errors()), (6, 6));
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1, "{round:?}");
    assert_ne!(live_of(&sc).await, Some(sc.v2_id));
}

/// Review of round 2, finding 2 (and Kimi finding 2): a person who reaches several gateway
/// replicas counts once. Two members and the anonymous visitors send failing requests through
/// three gateways: three visitors with errors, below the floor of five, so no rollback (a sum
/// over the gateways would count seven).
#[tokio::test]
async fn a_person_who_reaches_several_gateways_counts_once() {
    let sc = setup_scene(false).await;
    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    let gateways = [sc.gw.clone(), sc.replica(), sc.replica()];
    for gw in &gateways {
        gw.upstreams.set(sc.v2_id, &bad);
        for who in [Some("member-a"), Some("member-b"), None] {
            let s = send_as(gw, &sc.host_name, Method::GET, "/", who, None).await;
            assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
        }
        assert_eq!(gw.flush_metrics().await.unwrap(), 1);
    }
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!(t.requests, 9);
    assert_eq!((t.visitors(), t.visitors_with_errors()), (3, 3));
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0, "{round:?}");
    assert_eq!(live_of(&sc).await, Some(sc.v2_id));
}

/// Card W-3e: five people who only see that the app does not answer never roll back, but Ruum suggests it.
/// Then the app itself answers the same five people with errors, and Ruum goes back.
#[tokio::test]
async fn timeouts_suggest_and_errors_of_the_app_roll_back() {
    let proxy = ProxyConfig {
        first_byte: std::time::Duration::from_millis(200),
        ..ProxyConfig::default()
    };
    let sc = setup_scene_with(false, proxy).await;
    let five_people = async |want: StatusCode| {
        for i in 0..5 {
            let member = format!("member-{i}");
            let got = send_as(&sc.gw, &sc.host_name, Method::GET, "/", Some(&member), None).await;
            assert_eq!(got, want);
        }
        assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);
        evaluate_once(&sc.services, &AutoRollbackConfig::default())
            .await
            .unwrap()
    };
    let watch = async || {
        sc.services
            .apps
            .store()
            .get_rollback_watch(sc.tenant, sc.v2_id)
            .await
            .unwrap()
            .unwrap()
    };
    let slow = spawn_slow_upstream(std::time::Duration::from_secs(2)).await;
    sc.gw.upstreams.set(sc.v2_id, &slow);
    let round = five_people(StatusCode::GATEWAY_TIMEOUT).await;
    assert_eq!(
        (round.rolled_back, round.still_watching),
        (0, 1),
        "{round:?}"
    );
    let t = totals(&sc, sc.v2_id).await;
    assert_eq!((t.people, t.error_people, t.error_sources), (5, 0, 5));
    let marked = watch().await;
    assert!(marked.suggested_at.is_some() && marked.suggestion_issue_id.is_some());
    assert_eq!(live_of(&sc).await, Some(sc.v2_id));

    let bad = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    sc.gw.upstreams.set(sc.v2_id, &bad);
    let round = five_people(StatusCode::INTERNAL_SERVER_ERROR).await;
    assert_eq!(round.rolled_back, 1, "{round:?}");
    assert_eq!(totals(&sc, sc.v2_id).await.error_people, 5);
    assert_eq!(watch().await.state, RollbackWatchState::RolledBack);
    assert_ne!(live_of(&sc).await, Some(sc.v2_id));
}
