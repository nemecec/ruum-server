//! Unit and service tests for automatic rollback on server-side signals (card W-3c).

use super::*;
use crate::apps::deployments::{
    CreateDeployment, PublishDeployment, Published, SourceRequest, node22,
};
use crate::apps::settings::{RollbackInput, SettingsInput};
use crate::apps::store::{
    Archive, DeploymentSource, DeploymentState, GatewayMetricDelta, NewDeployment,
    ROLLBACK_WATCH_WINDOW, Release,
};
use crate::apps::{AppDeployment, AppParts, CreateApp};
use crate::identity::VerifiedLogin;
use crate::journal::EventType;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::runtime::program::{Step, command};
use crate::runtime::{
    HealthCheck, ImageRef, Limits, MemoryBuilder, MemoryDriver, MemoryRegistry, MemoryUsage,
    OciDigest, RuntimeDriver, SecretValue, ServiceSpec, WorkloadKind, WorkloadSpec,
};
use crate::telemetry::source::{BearerToken, BrowserSourceAuthenticator};
use crate::telemetry::{
    BrowserBatchInput, BrowserLogInput, BrowserMeta, LogBody, LogRecord, Severity, SourceIdentity,
};
use crate::tenants::Tenant;
use crate::{Services, UserId};
use serde_json::json;
use std::sync::Arc;

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    folder: NodeId,
    registry: Arc<MemoryRegistry>,
    driver: Arc<MemoryDriver>,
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
    let (mut s, handles) = Services::in_memory_with_handles();
    let registry = MemoryRegistry::new();
    let runtime_usage = Arc::new(MemoryUsage::new());
    let driver = Arc::new(MemoryDriver::new(registry.clone(), runtime_usage.clone()));
    let mut parts = AppParts::memory(Some(handles.journal.clone()));
    parts.runtime = driver.clone();
    crate::apps::install(&mut s, parts).unwrap();
    s.apps.set_node22(node22::Node22 {
        builder: Arc::new(MemoryBuilder::new(registry.clone(), runtime_usage)),
        settings: node22::Node22Settings {
            start_wait: Duration::from_secs(5),
            ..Default::default()
        },
        tokens: None,
    });
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Rollback Club".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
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
        folder,
        registry,
        driver,
    }
}

impl World {
    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    async fn app(&self, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.o(),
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

    async fn folder_with(&self, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let c = self.o();
        let dir = self
            .s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: self.folder,
                    name: name.into(),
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
        for (fname, data) in files {
            let file = self
                .s
                .nodes
                .create(
                    &c,
                    NewNode {
                        parent_id: dir,
                        name: (*fname).into(),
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
                .put_content(&c, file, bytes::Bytes::copy_from_slice(data), None, None)
                .await
                .unwrap();
        }
        dir
    }

    async fn publish_static(&self, app: NodeId, tag: &str, html: &str) -> AppDeployment {
        let c = self.o();
        let dir = self
            .folder_with(
                tag,
                &[
                    ("app.yaml", b"runtime: static\n"),
                    ("index.html", html.as_bytes()),
                ],
            )
            .await;
        let dep = self
            .s
            .apps
            .create_deployment(
                &c,
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: dir,
                        version_id: None,
                    },
                    label: Some(tag.into()),
                    draft: None,
                },
            )
            .await
            .unwrap();
        for _ in 0..200 {
            let d = self
                .s
                .apps
                .get_deployment(&c, app, dep.id, Duration::from_millis(100))
                .await
                .unwrap();
            if !d.state.is_moving() {
                assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
                break;
            }
        }
        match self
            .s
            .apps
            .publish_deployment(
                &c,
                app,
                dep.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
        {
            Published::Live(live) => *live,
            Published::ApprovalRequired(_) => panic!("user publish should not need approval"),
        }
    }

    /// Releases a live node22 deployment directly through the store with a registered OCI digest,
    /// returning the new live deployment row.
    async fn release_node22_live(
        &self,
        app: NodeId,
        expected_live: Option<Uuid>,
        label: &str,
        migrations_applied: usize,
        migrations_json: Value,
    ) -> DeploymentRow {
        let id = Uuid::now_v7();
        let digest = OciDigest::of(format!("{app}-{label}-{id}").as_bytes());
        let identity = WorkloadIdentity {
            tenant: self.team.id,
            app,
            deployment: id,
            environment: RuntimeEnv::Live,
        };
        self.registry.push(&identity, &digest);
        let released = self
            .s
            .apps
            .store()
            .release(
                &self.o(),
                NewDeployment {
                    id,
                    app_node_id: app,
                    environment: Environment::Live,
                    state: DeploymentState::Live,
                    short_id: super::super::slugs::short_id(),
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
                        size: 32,
                        chunks: vec![1, 2, 3],
                    },
                    manifest: Some(json!({ "runtime": "node22" })),
                    stages: json!([]),
                    migrations: migrations_json,
                    published_from: None,
                    expires_at: None,
                    image_digest: Some(digest.as_str().to_owned()),
                    new_chunks: Vec::new(),
                },
                Release {
                    kind: ReleaseKind::Publish,
                    expected_live,
                    restored_from: None,
                    rollback_of: None,
                    approval_id: None,
                    migrations_applied,
                    rollback: None,
                },
            )
            .await
            .unwrap();
        released.deployment
    }

    async fn live_id(&self, app: NodeId) -> Option<Uuid> {
        self.s
            .apps
            .store()
            .get_app(self.team.id, app)
            .await
            .unwrap()
            .and_then(|a| a.live_deployment_id)
    }

    async fn rolled_back_entries(&self, app: NodeId) -> Vec<crate::journal::JournalEntry> {
        self.s
            .journal
            .read(&self.o(), None, 1000)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|e| e.node_id == Some(app) && e.event == EventType::AppRolledBack)
            .collect()
    }
}

#[test]
fn error_rate_threshold_rules() {
    let cfg = AutoRollbackConfig::default();
    let zero = GatewayMetricTotals::default();

    // Below minimum requests (20) or minimum errors (5): never triggers.
    assert!(
        evaluate_error_rate(
            zero,
            GatewayMetricTotals {
                requests: 19,
                errors_5xx: 19,
                gateway_5xx: 19,
                upstream_5xx: 0,
            },
            3.0,
            &cfg,
        )
        .is_none()
    );
    assert!(
        evaluate_error_rate(
            zero,
            GatewayMetricTotals {
                requests: 100,
                errors_5xx: 4,
                gateway_5xx: 4,
                upstream_5xx: 0,
            },
            3.0,
            &cfg,
        )
        .is_none()
    );
    // At or below 1%: never triggers even with many requests.
    assert!(
        evaluate_error_rate(
            zero,
            GatewayMetricTotals {
                requests: 1000,
                errors_5xx: 10,
                gateway_5xx: 10,
                upstream_5xx: 0,
            },
            3.0,
            &cfg,
        )
        .is_none()
    );
    // Above 1% with zero baseline and >= min samples: triggers.
    assert!(
        evaluate_error_rate(
            zero,
            GatewayMetricTotals {
                requests: 100,
                errors_5xx: 5,
                gateway_5xx: 0,
                upstream_5xx: 5,
            },
            3.0,
            &cfg,
        )
        .is_some()
    );
    // With 5% baseline and factor 3.0, 14% stays below 15%, 15% triggers.
    let base = GatewayMetricTotals {
        requests: 200,
        errors_5xx: 10,
        gateway_5xx: 0,
        upstream_5xx: 10,
    };
    assert!(
        evaluate_error_rate(
            base,
            GatewayMetricTotals {
                requests: 100,
                errors_5xx: 14,
                gateway_5xx: 14,
                upstream_5xx: 0,
            },
            3.0,
            &cfg,
        )
        .is_none()
    );
    assert!(
        evaluate_error_rate(
            base,
            GatewayMetricTotals {
                requests: 100,
                errors_5xx: 15,
                gateway_5xx: 15,
                upstream_5xx: 0,
            },
            3.0,
            &cfg,
        )
        .is_some()
    );
}

#[tokio::test]
async fn first_publish_has_no_rollback_watch() {
    let w = world().await;
    let app = w.app("first").await;
    let v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;

    // Off for apps without a previous version.
    assert!(
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v1.id)
            .await
            .unwrap()
            .is_none()
    );
    w.s.apps
        .store()
        .record_gateway_metrics(
            w.team.id,
            &[GatewayMetricDelta {
                tenant_id: w.team.id,
                app_node_id: app,
                deployment_id: v1.id,
                bucket_at: crate::now(),
                requests: 50,
                upstream_5xx: 50,
                gateway_5xx: 0,
            }],
        )
        .await
        .unwrap();
    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(w.live_id(app).await, Some(v1.id));
}

#[tokio::test]
async fn burst_of_5xx_rolls_back_writes_app_actor_event_and_opens_issue() {
    let w = world().await;
    let app = w.app("shop").await;
    let v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;

    // Baseline traffic on v1: 100 healthy requests.
    let now = crate::now();
    w.s.apps
        .store()
        .record_gateway_metrics(
            w.team.id,
            &[
                GatewayMetricDelta {
                    tenant_id: w.team.id,
                    app_node_id: app,
                    deployment_id: v1.id,
                    bucket_at: now - time::Duration::minutes(5),
                    requests: 100,
                    upstream_5xx: 0,
                    gateway_5xx: 0,
                },
                GatewayMetricDelta {
                    tenant_id: w.team.id,
                    app_node_id: app,
                    deployment_id: v2.id,
                    bucket_at: now,
                    requests: 25,
                    upstream_5xx: 8,
                    gateway_5xx: 2,
                },
            ],
        )
        .await
        .unwrap();

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1);

    // Live switched to a new release restoring v1; v2 is marked `rolled_back`.
    let new_live_id = w.live_id(app).await.unwrap();
    assert_ne!(new_live_id, v2.id);
    let new_live =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, new_live_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(new_live.published_from, Some(v1.id));
    let replaced =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(replaced.state, DeploymentState::RolledBack);

    // Journal has `app.rolled_back` with actor `{kind: app, id: app}`, `on_behalf_of: null`,
    // `reason: "error_rate"`, and both error rates.
    let entries = w.rolled_back_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor.actor.kind, PrincipalKind::App);
    assert_eq!(entries[0].actor.actor.id, PrincipalId(app.0));
    assert_eq!(entries[0].actor.on_behalf_of, None);
    assert_eq!(entries[0].data["from_deployment_id"], json!(v2.id));
    assert_eq!(entries[0].data["to_deployment_id"], json!(new_live_id));
    assert_eq!(entries[0].data["reason"], "error_rate");
    assert_eq!(entries[0].data["error_rate_before"], json!(0.0));
    assert_eq!(entries[0].data["error_rate_after"], json!(0.4));

    // Issue was opened with actor "the app" and linked on the watch row.
    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RolledBack);
    assert_eq!(watch.rolled_back_to_id, Some(new_live_id));
    let issue_id = watch.issue_node_id.expect("rollback issue opened");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert_eq!(issue.content.source, IssueSource::Monitoring);
    assert_eq!(issue.content.links.app_id, Some(app));
    assert_eq!(issue.content.links.deployment_id, Some(v2.id));
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
    assert_eq!(issue.node.created_by.actor.id, PrincipalId(app.0));
    assert_eq!(issue.node.created_by.on_behalf_of, None);
    assert!(issue.content.body.contains(&v2.id.to_string()));

    // No ping-pong loop: the rollback release itself created no new watch.
    assert!(
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, new_live_id)
            .await
            .unwrap()
            .is_none()
    );
    let round2 = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round2.checked, 0);
}

#[tokio::test]
async fn visitor_4xx_flood_and_browser_events_never_trigger_rollback() {
    let w = world().await;
    let app = w.app("public-site").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;

    // 1. Visitor flood of 200 4xx responses from the app's own handler (requests = 200, 5xx = 0).
    w.s.apps
        .store()
        .record_gateway_metrics(
            w.team.id,
            &[GatewayMetricDelta {
                tenant_id: w.team.id,
                app_node_id: app,
                deployment_id: v2.id,
                bucket_at: crate::now(),
                requests: 200,
                upstream_5xx: 0,
                gateway_5xx: 0,
            }],
        )
        .await
        .unwrap();

    // 2. Forged burst of 40 browser error events through `ingest_browser`.
    let auth = BrowserSourceAuthenticator::with_token(SecretValue::new(
        "test-browser-token-0123456789abcdef",
    ));
    let proof = auth
        .authenticate(Some(&BearerToken::new(
            "test-browser-token-0123456789abcdef",
        )))
        .unwrap();
    let logs: Vec<BrowserLogInput> = (0..40)
        .map(|i| BrowserLogInput {
            record: LogRecord {
                time: crate::now(),
                severity: Severity::Error,
                body: LogBody::Text(format!("TypeError: forged browser error {i}")),
                attributes: Vec::new(),
            },
            kind: "error".into(),
            route: Some("/".into()),
            trace_id: None,
        })
        .collect();
    w.s.telemetry
        .ingest_browser(
            &w.s,
            &proof,
            &SourceIdentity {
                tenant: w.team.id,
                app,
                deployment: v2.id,
                environment: RuntimeEnv::Live,
            },
            &BrowserMeta {
                app_host: Some("public-site.rollback-club.ruumapps.localhost".into()),
                browser: Some("Chrome".into()),
                visit: "visit-1".into(),
                user: "anon:attacker".into(),
            },
            BrowserBatchInput {
                logs,
                metrics: Vec::new(),
            },
            Arc::new(Vec::new()),
        )
        .await
        .unwrap();

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(round.still_watching, 1);
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(w.rolled_back_entries(app).await.is_empty());
}

#[tokio::test]
async fn disabled_setting_and_window_expiry_are_honored() {
    let w = world().await;
    let app = w.app("opt-out").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;

    // Disable automatic rollback for this app.
    w.s.apps
        .update_settings(
            &w.o(),
            app,
            SettingsInput {
                auto_rollback: Some(RollbackInput {
                    enabled: Some(false),
                    error_rate_factor: None,
                }),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();

    w.s.apps
        .store()
        .record_gateway_metrics(
            w.team.id,
            &[GatewayMetricDelta {
                tenant_id: w.team.id,
                app_node_id: app,
                deployment_id: v2.id,
                bucket_at: crate::now(),
                requests: 50,
                upstream_5xx: 50,
                gateway_5xx: 0,
            }],
        )
        .await
        .unwrap();

    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    let outcome = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), crate::now())
        .await
        .unwrap();
    assert_eq!(outcome, WatchOutcome::Disabled);
    assert_eq!(w.live_id(app).await, Some(v2.id));

    // Past the 15-minute watch window, the watch closes as Passed.
    let later = watch.published_at + ROLLBACK_WATCH_WINDOW + time::Duration::seconds(1);
    let outcome = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), later)
        .await
        .unwrap();
    assert_eq!(outcome, WatchOutcome::Passed);
}

#[tokio::test]
async fn sandbox_crash_loop_rolls_back_and_opens_issue() {
    let w = world().await;
    let app = w.app("crashing-node").await;
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;

    // Start a live sandbox instance for v2 that crashes immediately with exit code 1.
    let digest = OciDigest::parse(v2.image_digest.as_deref().unwrap()).unwrap();
    let spec = WorkloadSpec {
        identity: WorkloadIdentity {
            tenant: w.team.id,
            app,
            deployment: v2.id,
            environment: RuntimeEnv::Live,
        },
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: None,
            idle_timeout: None,
        }),
        image: ImageRef::Oci(digest),
        command: command(&[Step::Exit(1)]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new("tok"),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        routes: Vec::new(),
    };
    let inst = w.driver.start(spec).await.unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, inst.id.0, None)
        .await
        .unwrap();

    // Wait for the MemoryDriver program to finish and transition to `Exited(1)`.
    for _ in 0..100 {
        let st = w.driver.status(w.team.id, inst.id).await.unwrap();
        if matches!(st.state, InstanceState::Exited(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1);

    // Rolled back to v1 with `failed_check` and actor "the app".
    let new_live = w.live_id(app).await.unwrap();
    assert_ne!(new_live, v2.id);
    let replaced =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(replaced.state, DeploymentState::RolledBack);

    let entries = w.rolled_back_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["reason"], "failed_check");
    assert_eq!(entries[0].actor.actor.kind, PrincipalKind::App);
    assert_eq!(entries[0].actor.actor.id, PrincipalId(app.0));

    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    let issue_id = watch.issue_node_id.expect("crash issue opened");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert!(issue.content.title.contains("crashed"));
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
}

#[tokio::test]
async fn sandbox_failed_health_checks_roll_back_while_healthy_or_stopped_do_not() {
    let w = world().await;
    let app = w.app("unhealthy-node").await;
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;

    let digest = OciDigest::parse(v2.image_digest.as_deref().unwrap()).unwrap();
    let spec = WorkloadSpec {
        identity: WorkloadIdentity {
            tenant: w.team.id,
            app,
            deployment: v2.id,
            environment: RuntimeEnv::Live,
        },
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: Some(HealthCheck {
                path: "/health".into(),
                interval: Duration::from_millis(10),
                failure_threshold: 2,
            }),
            idle_timeout: None,
        }),
        image: ImageRef::Oci(digest),
        command: command(&[Step::Unhealthy]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new("tok"),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        routes: Vec::new(),
    };
    let inst = w.driver.start(spec).await.unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, inst.id.0, None)
        .await
        .unwrap();

    for _ in 0..100 {
        let st = w.driver.status(w.team.id, inst.id).await.unwrap();
        if st.health == Health::Unhealthy {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1);
    let entries = w.rolled_back_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["reason"], "failed_check");

    // Verify a stopped live sandbox does NOT roll back.
    let app2 = w.app("stopped-node").await;
    let a1 = w.release_node22_live(app2, None, "v1", 0, json!([])).await;
    let a2 = w
        .release_node22_live(app2, Some(a1.id), "v2", 0, json!([]))
        .await;
    let digest2 = OciDigest::parse(a2.image_digest.as_deref().unwrap()).unwrap();
    let inst2 = w
        .driver
        .start(WorkloadSpec {
            identity: WorkloadIdentity {
                tenant: w.team.id,
                app: app2,
                deployment: a2.id,
                environment: RuntimeEnv::Live,
            },
            kind: WorkloadKind::Service(ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: ImageRef::Oci(digest2),
            command: command(&[Step::Serve]),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("tok"),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 128 * 1024 * 1024,
                disk_bytes: 64 * 1024 * 1024,
            },
            routes: Vec::new(),
        })
        .await
        .unwrap();
    w.driver.stop(w.team.id, inst2.id).await.unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, a2.id, Environment::Live, inst2.id.0, None)
        .await
        .unwrap();
    let round2 = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round2.rolled_back, 0);
    assert_eq!(w.live_id(app2).await, Some(a2.id));
}

#[tokio::test]
async fn deployment_with_migrations_does_not_auto_roll_back_and_opens_issue() {
    let w = world().await;
    let app = w.app("migrated").await;
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
    let db_id = Uuid::now_v7();
    let v2 = w
        .release_node22_live(
            app,
            Some(v1.id),
            "v2",
            1,
            json!([{
                "database_id": db_id,
                "name": "0001_add_orders.sql",
                "status": "applied",
            }]),
        )
        .await;

    // Trigger a 5xx burst on v2.
    w.s.apps
        .store()
        .record_gateway_metrics(
            w.team.id,
            &[GatewayMetricDelta {
                tenant_id: w.team.id,
                app_node_id: app,
                deployment_id: v2.id,
                bucket_at: crate::now(),
                requests: 30,
                upstream_5xx: 20,
                gateway_5xx: 0,
            }],
        )
        .await
        .unwrap();

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(round.migration_blocked, 1);

    // Live stays on v2 (never undo a migration automatically), no `app.rolled_back` entry.
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(w.rolled_back_entries(app).await.is_empty());

    // Watch is resolved as `migration_blocked` and an issue was opened with actor "the app".
    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(watch.state, RollbackWatchState::MigrationBlocked);
    let issue_id = watch.issue_node_id.expect("migration-blocked issue opened");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert_eq!(issue.content.source, IssueSource::Monitoring);
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
    assert_eq!(issue.node.created_by.actor.id, PrincipalId(app.0));
    assert!(issue.content.body.contains("0001_add_orders.sql"));
    assert!(issue.content.body.contains("force: true"));

    // Subsequent ticks do not re-trigger or spam issues.
    let round2 = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round2.checked, 0);
}
