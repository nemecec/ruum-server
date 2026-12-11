//! End-to-end tests of card W-3c through the real `ruum-gateway` handler and real `ruum-api`
//! internal listener (`/internal/gateway/v1/metrics` and `/internal/gateway/v1/telemetry`):
//!
//! - a scripted burst of 5xx through the gateway flushes server-side counts to the core and
//!   triggers automatic rollback to the previous live version, writing `app.rolled_back` and
//!   opening an issue with actor "the app";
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
    ApprovalChange, Archive, DeploymentSource, DeploymentState, Environment, NewDeployment,
    Release, ReleaseKind, RollbackWatchState, floor_minute,
};
use ruum_core::apps::{AppParts, CreateApp};
use ruum_core::identity::VerifiedLogin;
use ruum_core::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
use ruum_core::journal::EventType;
use ruum_core::nodes::OnConflict;
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::source::BrowserSourceAuthenticator;
use ruum_gateway::core_api::{CoreResult, HttpCore};
use ruum_gateway::host::{AppHost, MemoryHostLookup, Resolved};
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

struct MockSandboxes {
    answer: Mutex<UpstreamAnswer>,
}

impl MockSandboxes {
    fn new(answer: UpstreamAnswer) -> Self {
        Self {
            answer: Mutex::new(answer),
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
}

struct Scene {
    services: Services,
    gw: Arc<Gateway>,
    sandboxes: Arc<MockSandboxes>,
    tenant: ruum_core::TenantId,
    owner_ctx: Context,
    app_id: ruum_core::NodeId,
    host_name: String,
    v1_id: Uuid,
    v2_id: Uuid,
}

async fn setup_scene(sandbox_app: bool) -> Scene {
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
    services
        .apps
        .store()
        .release(
            &owner_ctx,
            make_dep(v1_id, "v1"),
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
    let sink = Arc::new(
        HttpTelemetrySink::new(&internal_url, Some(SecretValue::new(TELEMETRY_TOKEN))).unwrap(),
    );
    let gw = Arc::new(
        Gateway::new(
            Config {
                apps_domain: DOMAIN.into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts.clone(),
            Arc::new(HttpCore::new(&internal_url).unwrap()),
            UserTokenSigner::generate("https://ruum.localhost"),
            Arc::new(NoSiteFiles),
        )
        .with_sandboxes(sandboxes.clone(), HoldConfig::default())
        .with_telemetry(sink, TelemetryConfig::default()),
    );

    Scene {
        services,
        gw,
        sandboxes,
        tenant: team.id,
        owner_ctx,
        app_id: app.node.id,
        host_name,
        v1_id,
        v2_id,
    }
}

async fn get_app(gw: &Arc<Gateway>, host: &str, path: &str) -> StatusCode {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    ruum_gateway::handle(State(gw.clone()), req).await.status()
}

#[tokio::test]
async fn scripted_5xx_burst_through_gateway_triggers_auto_rollback_and_issue() {
    let sc = setup_scene(false).await;
    let bad_upstream = spawn_status_upstream(StatusCode::INTERNAL_SERVER_ERROR).await;
    sc.gw.upstreams.set(sc.v2_id, &bad_upstream);

    for _ in 0..25 {
        let status = get_app(&sc.gw, &sc.host_name, "/broken").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }
    let flushed = sc.gw.flush_metrics().await.unwrap();
    assert_eq!(flushed, 1);

    let now = ruum_core::now();
    let totals = sc
        .services
        .apps
        .store()
        .gateway_metric_totals(
            sc.tenant,
            sc.app_id,
            Some(sc.v2_id),
            None,
            floor_minute(now - time::Duration::minutes(5)),
            floor_minute(now),
        )
        .await
        .unwrap();
    assert_eq!(totals.requests, 25);
    assert_eq!(totals.upstream_5xx, 25);
    assert_eq!(totals.gateway_5xx, 0);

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

    // 2. Crashed sandbox -> gateway 502: counts as `gateway_5xx` and rolls back.
    sc.sandboxes.set(UpstreamAnswer::Crashed);
    for _ in 0..25 {
        let status = get_app(&sc.gw, &sc.host_name, "/").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }
    assert_eq!(sc.gw.flush_metrics().await.unwrap(), 1);

    let now = ruum_core::now();
    let totals = sc
        .services
        .apps
        .store()
        .gateway_metric_totals(
            sc.tenant,
            sc.app_id,
            Some(sc.v2_id),
            None,
            floor_minute(now - time::Duration::minutes(5)),
            floor_minute(now),
        )
        .await
        .unwrap();
    assert_eq!(totals.requests, 25);
    assert_eq!(totals.gateway_5xx, 25);
    assert_eq!(totals.upstream_5xx, 0);

    // The 502s fire the rollback. The scene's images are not in a registry, so the start of
    // v1 before the switch (the check of a person's rollback too) refuses it: the rollback is
    // blocked and reported, never half done.
    let round = evaluate_once(&sc.services, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rollback_blocked, 1, "{round:?}");
    let watch = sc
        .services
        .apps
        .store()
        .get_rollback_watch(sc.tenant, sc.v2_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RollbackBlocked);
    assert!(
        watch
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("did not start")),
        "{:?}",
        watch.reason
    );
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
    let now = ruum_core::now();
    let totals = sc
        .services
        .apps
        .store()
        .gateway_metric_totals(
            sc.tenant,
            sc.app_id,
            Some(sc.v2_id),
            None,
            floor_minute(now - time::Duration::minutes(5)),
            floor_minute(now),
        )
        .await
        .unwrap();
    assert_eq!(totals.requests, 60);
    assert_eq!(totals.errors_5xx, 0);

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
