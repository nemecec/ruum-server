//! The Kubernetes driver (backlog I6-1) against a fake API server with a fake kubelet
//! (`kube_fake`): the conformance suite of `ruum_core::runtime::conformance`, unchanged, and the
//! driver's own rules: the restricted gVisor pod, no secret value outside the Secret, only the
//! verbs of its Role, the read-back, adoption by another server process, the egress
//! registration and a pod that disappears. No cluster and no Docker needed: these run in every
//! `cargo test`.

#[path = "kube_fake/mod.rs"]
mod kube_fake;

use async_trait::async_trait;
use kube_fake::{Fake, TOKEN, Tamper};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::conformance::{self, DriverFixture, Timing};
use ruum_core::runtime::program::{self, Step};
use ruum_core::runtime::{
    EnvVar, Environment, ExitReason, ImageRef, InstanceState, Limits, MemoryUsage, OciDigest,
    Route, RuntimeDriver, RuntimeError, RuntimeUsage, SecretValue, ServiceSpec, WorkloadIdentity,
    WorkloadKind, WorkloadSpec,
};
use ruum_runtime::kube::{LaunchRefusal, RecordKey};
use ruum_runtime::{EgressNetwork, EgressRegistry};
use ruum_runtime::{KubeConfig, KubeDriver, SharedService, repository};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NS: &str = "ruum-apps";

/// Every registration and unregistration, in order; unregistrations fail while `refuse` is set.
/// With `hold` set, the next registration waits (after `held`) until `release`: a registration
/// in flight while another process acts.
#[derive(Default)]
struct Recording {
    events: Mutex<Vec<String>>,
    /// The tenant of every registration, by network (key).
    tenants: Mutex<Vec<(String, TenantId)>>,
    refuse: AtomicBool,
    /// Every registration as the driver made it.
    seen: Mutex<Vec<EgressNetwork>>,
    /// The tenants that unregistrations name.
    removals: Mutex<Vec<(String, Option<TenantId>)>>,
    /// An unregistration takes this long (milliseconds) and fails: a listener that hangs.
    hang_ms: AtomicU64,
    /// The proxy refuses the registrations of this tenant.
    reject: Mutex<Option<TenantId>>,
    /// A proxy started since the driver asked last.
    restarted: AtomicBool,
    hold: AtomicBool,
    held: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Recording {
    /// The credential digest of the last registration of `pod`.
    fn credential(&self, pod: &str) -> Option<String> {
        let seen = self.seen.lock().unwrap();
        let n = seen.iter().rev().find(|n| n.network == pod)?;
        Some(n.credential.as_ref()?.sha256())
    }

    /// The events about one pod.
    fn of(&self, pod: &str) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.split(' ').nth(1) == Some(pod))
            .cloned()
            .collect()
    }
}

#[async_trait]
impl EgressRegistry for Recording {
    async fn register(&self, n: &EgressNetwork) -> Result<(), RuntimeError> {
        if self.hold.swap(false, Ordering::SeqCst) {
            self.held.notify_one();
            self.release.notified().await;
        }
        if *self.reject.lock().unwrap() == Some(n.identity.tenant) {
            return Err(RuntimeError::Internal {
                reason: "the proxy refused it".into(),
            });
        }
        self.events
            .lock()
            .unwrap()
            .push(format!("register {} {}", n.network, n.subnet));
        self.tenants
            .lock()
            .unwrap()
            .push((n.network.clone(), n.identity.tenant));
        self.seen.lock().unwrap().push(n.clone());
        Ok(())
    }
    async fn restarted(&self) -> bool {
        self.restarted.swap(false, Ordering::SeqCst)
    }
    async fn unregister(
        &self,
        network: &str,
        tenant: Option<TenantId>,
    ) -> Result<(), RuntimeError> {
        self.removals
            .lock()
            .unwrap()
            .push((network.to_owned(), tenant));
        let hang = self.hang_ms.load(Ordering::SeqCst);
        if hang > 0 {
            tokio::time::sleep(Duration::from_millis(hang)).await;
        }
        if hang > 0 || self.refuse.load(Ordering::SeqCst) {
            return Err(RuntimeError::Unavailable {
                reason: "the proxy is down".into(),
            });
        }
        self.events
            .lock()
            .unwrap()
            .push(format!("unregister {network}"));
        Ok(())
    }
}

struct World {
    fake: Arc<Fake>,
    cfg: KubeConfig,
    egress: Arc<Recording>,
    /// The driver behind the test's supervisor listener: the newest one `driver` made (in
    /// production every server replica answers it).
    listener: Arc<Mutex<Option<Arc<KubeDriver>>>>,
    _dir: TempDir,
}

/// The supervisor listener of the server, as `crates/ruum-server` serves it, except that the
/// peer address comes from the fake kubelet's header `x-fake-peer` (the pods' addresses are
/// fake).
async fn start_listener(slot: Arc<Mutex<Option<Arc<KubeDriver>>>>) -> u16 {
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    async fn answer(
        slot: Arc<Mutex<Option<Arc<KubeDriver>>>>,
        headers: HeaderMap,
        launch: bool,
    ) -> axum::response::Response {
        let bearer = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default()
            .to_owned();
        let peer: std::net::IpAddr = headers
            .get("x-fake-peer")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or([127, 0, 0, 1].into());
        let Some(d) = slot.lock().unwrap().clone() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let key = headers
            .get(ruum_supervisor::protocol::TOKEN_KEY_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let r = if launch {
            d.supervisor_launch(&bearer, peer).await
        } else {
            d.supervisor_token(&bearer, peer, key.as_deref()).await
        };
        match r {
            Ok(body) => {
                (StatusCode::OK, [("content-type", "application/json")], body).into_response()
            }
            Err(LaunchRefusal::Forbidden) => StatusCode::FORBIDDEN.into_response(),
            Err(LaunchRefusal::NotReady) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            Err(LaunchRefusal::TooMany) => StatusCode::TOO_MANY_REQUESTS.into_response(),
        }
    }
    let app = axum::Router::new()
        .route(
            "/v1/launch",
            axum::routing::post(|State(s), h| answer(s, h, true)),
        )
        .route(
            "/v1/token",
            axum::routing::post(|State(s), h| answer(s, h, false)),
        )
        .with_state(slot);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(l, app).await.unwrap();
    });
    port
}

/// A temporary folder for the token file, removed at the end.
struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn world(split: bool) -> World {
    let (fake, url) = Fake::start(NS).await;
    let dir = std::env::temp_dir().join(format!("ruum-kube-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, format!("{TOKEN}\n")).unwrap();
    let mut cfg = KubeConfig::new(url.clone(), NS, "gvisor");
    cfg.runtime_class_overhead = kube_fake::staging_runtime_class_overhead();
    cfg.token_file = Some(token);
    cfg.registry = Some("registry.test:5000".into());
    cfg.registry_url = Some(url);
    cfg.routes = BTreeMap::from([
        (
            Route::InternalGateway,
            SharedService {
                address: "127.0.0.11".into(),
                alias: "ruum.internal".into(),
                port: 8080,
            },
        ),
        (
            Route::EgressProxy,
            SharedService {
                address: "127.0.0.12".into(),
                alias: "ruum-egress".into(),
                port: 3128,
            },
        ),
        (
            Route::Pooler,
            SharedService {
                address: "127.0.0.13".into(),
                alias: "ruum-pooler".into(),
                port: 6432,
            },
        ),
    ]);
    cfg.sweep_every = Duration::from_millis(100);
    cfg.start_period = Duration::from_millis(200);
    cfg.stop_timeout = Duration::from_secs(1);
    cfg.reregister_every = Duration::from_millis(300);
    cfg.split_log_streams = split;
    cfg.extra_labels = BTreeMap::from([("ruum.test".into(), "i61".into())]);
    // The sandbox supervisor (I6-20, S-89): the record key, the pinned image, the listener.
    cfg.record_key = Some(RecordKey::new(rand::random()));
    cfg.supervisor_image = format!(
        "registry.test:5000/ruum-supervisor@sha256:{}",
        "5".repeat(64)
    );
    cfg.network_encrypted = true;
    let listener = Arc::new(Mutex::new(None));
    cfg.supervisor_address = "127.0.0.1".into();
    cfg.supervisor_port = start_listener(listener.clone()).await;
    World {
        fake,
        cfg,
        egress: Arc::new(Recording::default()),
        listener,
        _dir: TempDir(dir),
    }
}

impl World {
    fn driver(&self, usage: Arc<MemoryUsage>) -> Arc<KubeDriver> {
        let d = Arc::new(KubeDriver::new(self.cfg.clone(), self.egress.clone(), usage).unwrap());
        *self.listener.lock().unwrap() = Some(d.clone());
        d
    }

    /// A driver of `cfg` with `ledger` (another server process; with one ledger for all, the
    /// platform database's), whose own sweep never runs.
    fn driver_with(
        &self,
        mut cfg: KubeConfig,
        ledger: Arc<dyn ruum_runtime::kube::ledger::SealLedger>,
    ) -> Arc<KubeDriver> {
        cfg.sweep_every = Duration::from_secs(3600);
        let d = Arc::new(
            KubeDriver::with_ledger(
                cfg,
                self.egress.clone(),
                Arc::new(MemoryUsage::new()),
                ledger,
            )
            .unwrap(),
        );
        *self.listener.lock().unwrap() = Some(d.clone());
        d
    }

    /// A driver whose own sweep never runs (the test calls `sweep`).
    fn quiet_driver(&self) -> Arc<KubeDriver> {
        let mut cfg = self.cfg.clone();
        cfg.sweep_every = Duration::from_secs(3600);
        let d = Arc::new(
            KubeDriver::new(cfg, self.egress.clone(), Arc::new(MemoryUsage::new())).unwrap(),
        );
        *self.listener.lock().unwrap() = Some(d.clone());
        d
    }

    fn service(&self, identity: WorkloadIdentity, idle: Option<Duration>) -> WorkloadSpec {
        let mut spec = self.spec(identity, &[Step::Serve]);
        spec.kind = WorkloadKind::Service(ServiceSpec {
            port: 8080,
            health: None,
            idle_timeout: idle,
        });
        spec
    }

    /// An image of the conformance program: its entrypoint `/ruum-program` (the fake kubelet
    /// runs the steps after it), pushed to the repository of the identity.
    fn image(&self, identity: &WorkloadIdentity) -> ImageRef {
        let config = serde_json::json!({
            "architecture": "amd64", "os": "linux",
            "config": { "Entrypoint": ["/ruum-program"], "Cmd": [] },
            "rootfs": { "type": "layers", "diff_ids": [] },
        })
        .to_string();
        let config_digest = OciDigest::of(config.as_bytes());
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": { "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": config_digest.as_str(), "size": config.len() },
            "layers": [],
            "annotations": { "test": uuid::Uuid::now_v7().to_string() },
        })
        .to_string();
        let digest = self.fake.push_image(
            &repository(identity),
            manifest.as_bytes(),
            config.as_bytes(),
        );
        ImageRef::Oci(OciDigest::parse(&digest).unwrap())
    }

    fn spec(&self, identity: WorkloadIdentity, steps: &[Step]) -> WorkloadSpec {
        WorkloadSpec {
            identity,
            kind: WorkloadKind::Service(ServiceSpec {
                port: 8080,
                health: None,
                idle_timeout: None,
            }),
            image: self.image(&identity),
            command: program::command(steps),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new(format!("tok-{}", uuid::Uuid::now_v7().simple())),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 64 << 20,
                disk_bytes: 16 << 20,
            },
            routes: vec![Route::EgressProxy],
            egress_allow: None,
        }
    }
}

fn identity() -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
        environment: Environment::Live,
    }
}

async fn wait_state(
    d: &KubeDriver,
    tenant: TenantId,
    id: ruum_core::runtime::InstanceId,
    pred: impl Fn(&InstanceState) -> bool,
) -> InstanceState {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = d.status(tenant, id).await.unwrap().state;
        if pred(&s) {
            return s;
        }
        assert!(Instant::now() < deadline, "the state stayed {}", s.name());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until a service runs, touching it before every look: on a busy machine its pod can take
/// longer than the idle timeout to run, and the driver then scales it to zero before the test
/// ever sees it running (backlog T-104).
async fn wait_running(d: &KubeDriver, tenant: TenantId, id: ruum_core::runtime::InstanceId) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = d.touch(tenant, id).await;
        let s = d.status(tenant, id).await.unwrap().state;
        if s == InstanceState::Running {
            return;
        }
        assert!(Instant::now() < deadline, "the state stayed {}", s.name());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Fixture {
    world: World,
    driver: Arc<dyn RuntimeDriver>,
    usage: Arc<MemoryUsage>,
}

#[async_trait]
impl DriverFixture for Fixture {
    fn driver(&self) -> Arc<dyn RuntimeDriver> {
        self.driver.clone()
    }
    fn usage(&self) -> Arc<MemoryUsage> {
        self.usage.clone()
    }
    async fn program_image(&self, identity: &WorkloadIdentity) -> Result<ImageRef, String> {
        Ok(self.world.image(identity))
    }
    fn timing(&self) -> Timing {
        Timing {
            idle_timeout: Duration::from_secs(1),
            health_interval: Duration::from_millis(200),
            // activeDeadlineSeconds counts whole seconds.
            job_timeout: Duration::from_secs(1),
            wait: Duration::from_secs(15),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_kubernetes_driver_passes_the_conformance_suite() {
    let world = world(true).await;
    let usage = Arc::new(MemoryUsage::new());
    let driver: Arc<dyn RuntimeDriver> = world.driver(usage.clone());
    let f = Fixture {
        world,
        driver,
        usage,
    };
    let report = conformance::run(&f).await;
    eprintln!(
        "conformance [kubernetes, fake API server]\n{}",
        report.summary()
    );
    report.assert_ok();
    // Every call stayed in the namespace and within the Role (the fake refuses the rest; a
    // refused call would have failed a case), and no Secret was ever read.
    let calls = f.world.fake.calls.lock().unwrap().clone();
    assert!(
        calls
            .iter()
            .all(|(ns, _, r)| ns == NS || (ns.is_empty() && r == "tokenreviews")),
        "a call outside {NS}"
    );
    assert!(
        !calls.iter().any(|(_, _, r)| r == "secrets"),
        "the driver touched a Secret"
    );
    assert!(f.world.fake.secret_names().is_empty(), "a Secret exists");
    // The pods took their launch data from the supervisor listener; a pod whose instance ended
    // before its launch (a stop right after the start) is refused.
    let launches = f.world.fake.launches.lock().unwrap().clone();
    assert!(
        launches.iter().filter(|(_, c)| *c == 200).count() > launches.len() / 2
            && launches.iter().all(|(_, c)| matches!(c, 200 | 403)),
        "{launches:?}"
    );
}

/// The pod is the sandbox of rule 1 in gVisor with the sandbox supervisor as its first process
/// (I6-20), and no secret value is in any Kubernetes object in the clear: not in the pod, not in
/// the record (sealed), and there is no Secret at all (S-89).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pod_is_a_restricted_gvisor_sandbox_without_secret_values() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    let secret = format!("s3cr3t-{}", uuid::Uuid::now_v7().simple());
    let mut spec = w.spec(id, &[Step::Env("API_KEY".into()), Step::Serve]);
    spec.env = vec![
        EnvVar::secret("API_KEY", SecretValue::new(secret.clone())),
        EnvVar::plain("MODE", "visible"),
    ];
    spec.previous_secrets = vec![SecretValue::new("old-value-of-the-secret")];
    let token = spec.workload_token.expose().to_owned();
    let s = d.start(spec).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    let pod = w.fake.pod(NS, &pod_n).unwrap();
    let p = |ptr: &str| pod.pointer(ptr).cloned().unwrap_or_default();
    assert_eq!(p("/spec/runtimeClassName"), "gvisor");
    assert_eq!(p("/spec/automountServiceAccountToken"), false);
    assert_eq!(p("/spec/serviceAccountName"), "ruum-sandbox");
    assert_eq!(p("/spec/enableServiceLinks"), false);
    assert_eq!(p("/spec/hostNetwork"), false);
    assert_eq!(p("/spec/restartPolicy"), "Never");
    assert_eq!(p("/spec/dnsPolicy"), "None");
    assert_eq!(p("/spec/securityContext/runAsNonRoot"), true);
    assert_eq!(p("/spec/securityContext/runAsUser"), 10001);
    assert_eq!(
        p("/spec/securityContext/seccompProfile/type"),
        "RuntimeDefault"
    );
    let c = "/spec/containers/0";
    assert_eq!(
        p(&format!("{c}/securityContext/readOnlyRootFilesystem")),
        true
    );
    assert_eq!(
        p(&format!("{c}/securityContext/allowPrivilegeEscalation")),
        false
    );
    assert_eq!(
        p(&format!("{c}/securityContext/capabilities/drop")),
        serde_json::json!(["ALL"])
    );
    assert_eq!(p(&format!("{c}/resources/limits/cpu")), "250m");
    assert_eq!(p(&format!("{c}/resources/limits/memory")), "64Mi");
    assert_eq!(
        p("/spec/hostAliases/0/hostnames/0"),
        "ruum-egress",
        "the egress proxy by /etc/hosts"
    );
    // The supervisor: installed by the init container from the pinned image into a read-only
    // volume, the app container's command, the projected token of the audience ruum-supervisor.
    assert_eq!(
        p("/spec/initContainers/0/image"),
        serde_json::json!(w.cfg.supervisor_image)
    );
    assert_eq!(p(&format!("{c}/command/0")), "/ruum/bin/ruum-supervisor");
    let mounts = p(&format!("{c}/volumeMounts")).to_string();
    assert!(
        mounts.contains(r#""mountPath":"/ruum/bin","name":"ruum-bin","readOnly":true"#),
        "{mounts}"
    );
    assert_eq!(
        p("/spec/volumes/3/projected/sources/0/serviceAccountToken/audience"),
        "ruum-supervisor"
    );
    assert_eq!(p(&format!("{c}/terminationMessagePolicy")), "File");
    let env = p(&format!("{c}/env"));
    let env_s = env.to_string();
    assert!(env_s.contains("\"HTTPS_PROXY\""), "{env_s}");
    assert!(env_s.contains("http://ruum-egress:3128"), "{env_s}");
    assert!(
        !env_s.contains("valueFrom") && !env_s.contains("API_KEY"),
        "{env_s}"
    );
    // The app got its value from the supervisor, and its output is redacted before the kubelet
    // writes it (the pod log holds the supervisor's output only).
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let logs = d.logs(id.tenant, s.id, None, 100).await.unwrap();
        if logs.iter().any(|l| l.text == "API_KEY=<hidden secret>") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the app did not get its value: {logs:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let raw = w.fake.raw_log(NS, &pod_n);
    assert!(raw.contains("API_KEY=<hidden secret>"), "{raw}");
    assert!(!raw.contains(&secret), "the node's log holds the secret");
    // No secret value in any pod or record, and no Secret.
    let all: String = w
        .fake
        .pods()
        .into_iter()
        .chain(w.fake.config_maps())
        .map(|v| v.to_string())
        .collect();
    for (what, v) in [
        ("the secret", secret.as_str()),
        ("the token", token.as_str()),
        ("the previous secret", "old-value-of-the-secret"),
    ] {
        assert!(!all.contains(v), "{what} is in a pod or a record");
    }
    assert!(all.contains("visible"), "the plain value is in the pod");
    assert!(all.contains("\\\"sealed\\\""), "the record has no seal");
    assert!(w.fake.secret_names().is_empty(), "a Secret exists");
    d.stop(id.tenant, s.id).await.unwrap();
}

/// A pod that the API server stored with another setting (an admission step changed it) is
/// refused and removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_pod_is_refused() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    for t in [
        Tamper::AddCapability,
        Tamper::DropRuntimeClass,
        Tamper::InjectSecretEnv,
        Tamper::ChangeHostAlias,
        Tamper::ServiceAccount,
        Tamper::HostPort,
        Tamper::WritableSupervisor,
        Tamper::TokenAudience,
    ] {
        *w.fake.tamper.lock().unwrap() = t;
        let err = d
            .start(w.spec(identity(), &[Step::Serve]))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "internal", "{t:?}: {err}");
        assert!(w.fake.pods().is_empty(), "{t:?}: the pod stayed");
        assert!(w.fake.config_maps().is_empty(), "{t:?}: the record stayed");
        assert!(w.fake.secret_names().is_empty(), "{t:?}: the Secret stayed");
    }
}

/// The runtime class's overhead (review of I6-20, required change 1): the RuntimeClass
/// admission plugin writes it into every pod, so the exhaustive read-back must know it. A driver
/// with the class's overhead starts (the conformance suite runs with it); one without the
/// setting refuses the stored pod; one with another value is refused at the create. Both fail
/// closed and leave nothing behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runtime_class_overhead_is_checked() {
    let w = world(false).await;
    for overhead in [
        BTreeMap::new(),
        BTreeMap::from([
            ("cpu".to_owned(), "50m".to_owned()),
            ("memory".to_owned(), "128Mi".to_owned()),
        ]),
    ] {
        let mut cfg = w.cfg.clone();
        cfg.runtime_class_overhead = overhead.clone();
        let d =
            Arc::new(KubeDriver::new(cfg, w.egress.clone(), Arc::new(MemoryUsage::new())).unwrap());
        *w.listener.lock().unwrap() = Some(d.clone());
        let err = d
            .start(w.spec(identity(), &[Step::Serve]))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "internal", "{overhead:?}: {err}");
        assert!(w.fake.pods().is_empty(), "{overhead:?}: the pod stayed");
        assert!(
            w.fake.config_maps().is_empty(),
            "{overhead:?}: the record stayed"
        );
    }
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    let s = d.start(w.spec(id, &[Step::Serve])).await.unwrap();
    let pods = w.fake.pods();
    assert_eq!(pods.len(), 1);
    assert_eq!(
        pods[0].pointer("/spec/overhead"),
        Some(&serde_json::json!({ "cpu": "50m", "memory": "64Mi" }))
    );
    d.stop(id.tenant, s.id).await.unwrap();
}

/// A second driver (another server process, or the same after a restart) answers for the
/// instances of the first: status, stop. It reads no log it cannot redact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_server_process_adopts_the_instances() {
    let w = world(false).await;
    let a = w.driver(Arc::new(MemoryUsage::new()));
    let b_usage = Arc::new(MemoryUsage::new());
    let b = w.driver(b_usage.clone());
    let id = identity();
    let s = a
        .start(w.spec(id, &[Step::Print("hi".into()), Step::Serve]))
        .await
        .unwrap();
    wait_state(&b, id.tenant, s.id, |x| *x == InstanceState::Running).await;
    assert_eq!(
        b.status(TenantId::new(), s.id).await.unwrap_err().code(),
        "instance_not_found"
    );
    assert_eq!(
        b.logs(id.tenant, s.id, None, 10).await.unwrap_err().code(),
        "runtime_unavailable",
        "a process that does not know the values reads no log"
    );
    // The run counts while it goes on (card I-8): each look says how long it has run so far.
    let running = |r: &RuntimeUsage| match r {
        RuntimeUsage::Running {
            identity,
            instance,
            run_started,
            ran,
            ..
        } if *instance == s.id && *identity == id => Some((*run_started, *ran)),
        _ => None,
    };
    let (started, ran) = b_usage.records().iter().find_map(running).unwrap();
    assert!(!ran.is_zero());
    b.stop(id.tenant, s.id).await.unwrap();
    assert_eq!(
        a.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::Stopped
    );
    // The end of the run names the same run.
    assert!(b_usage.records().iter().any(|r| matches!(r,
        RuntimeUsage::Instance { run_started, .. } if *run_started == started)));
    // The process that made the change charged the run, once.
    assert!(b_usage.records().iter().any(|r| matches!(r,
        RuntimeUsage::Instance { instance, .. } if *instance == s.id)));
    assert!(w.fake.pods().is_empty());
}

/// The pod's address is registered at the egress proxy before the instance runs, unregistered
/// before the pod goes; a failed unregistration keeps the pod until the sweep gets it through.
/// The stop says so (an error, though the record says stopped), so a caller that tries again
/// until the stop succeeds knows when the pod is gone (Kimi review of LIM-1, run 24, finding 2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_egress_registration_follows_the_pod() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    let s = d.start(w.spec(id, &[Step::Serve])).await.unwrap();
    wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::Running).await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    let ip = w.fake.pod(NS, &pod).unwrap()["status"]["podIP"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        w.egress
            .events
            .lock()
            .unwrap()
            .contains(&format!("register {pod} {ip}/32")),
        "{:?}",
        w.egress.events.lock().unwrap()
    );
    assert_eq!(d.upstream(s.id), Some((ip, 8080)), "the gateway's address");
    w.egress.refuse.store(true, Ordering::SeqCst);
    let err = d.stop(id.tenant, s.id).await.unwrap_err();
    assert_eq!(err.code(), "runtime_unavailable", "{err}");
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::Stopped
    );
    assert!(
        w.fake.pod(NS, &pod).is_some(),
        "the pod went while its address is still registered"
    );
    // Tried again while the proxy still refuses: still an error, and the pod stays.
    assert_eq!(
        d.stop(id.tenant, s.id).await.unwrap_err().code(),
        "runtime_unavailable"
    );
    assert!(w.fake.pod(NS, &pod).is_some());
    w.egress.refuse.store(false, Ordering::SeqCst);
    d.sweep().await;
    assert!(
        w.fake.pod(NS, &pod).is_none(),
        "the sweep did not remove the pod"
    );
    assert!(
        w.egress
            .events
            .lock()
            .unwrap()
            .contains(&format!("unregister {pod}"))
    );
}

/// A stop whose pod delete fails answers an error (the record says stopped), and a stop tried
/// again deletes the pod and succeeds: a caller that holds a place until its stop succeeds
/// never frees it while the pod still runs (Kimi review of LIM-1, run 24, finding 2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_succeeds_only_once_its_pod_is_deleted() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.spec(id, &[Step::Serve])).await.unwrap();
    wait_state(d.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    *w.fake.fail_pod_deletes.lock().unwrap() = 2;
    let err = d.stop(id.tenant, s.id).await.unwrap_err();
    assert_eq!(err.code(), "runtime_unavailable", "{err}");
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::Stopped
    );
    assert!(w.fake.pod(NS, &pod).is_some(), "the fake deleted the pod");
    // The record says stopped already: the stop tries the cleanup again.
    assert_eq!(
        d.stop(id.tenant, s.id).await.unwrap_err().code(),
        "runtime_unavailable"
    );
    assert!(w.fake.pod(NS, &pod).is_some());
    d.stop(id.tenant, s.id).await.unwrap();
    assert!(w.fake.pod(NS, &pod).is_none(), "the pod outlived the stop");
    assert_unregistered(&w, &pod).await;
    // A stop of a stopped instance whose pod is gone succeeds.
    d.stop(id.tenant, s.id).await.unwrap();
}

/// The driver's peer record (card RT-GATE): the running sandbox pod at an address answers with
/// its own tenant, app, deployment and environment; another address answers nobody; after the
/// stop (the pod deleted) the address answers nobody before it can go to another pod.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pod_at_an_address_is_the_caller() {
    use ruum_core::runtime::{PeerBook, PeerLookup};
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.spec(id, &[Step::Serve])).await.unwrap();
    wait_state(d.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    let ip: std::net::IpAddr = w
        .fake
        .pod(NS, &pod)
        .and_then(|p| {
            p.pointer("/status/podIP")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
        .expect("the pod's address")
        .parse()
        .unwrap();
    match d.peer(ip).await.unwrap() {
        PeerLookup::Sandbox(p) => {
            assert_eq!(p.identity, id);
            assert_eq!(p.instance, s.id);
        }
        other => panic!("the pod's address answered {other:?}"),
    }
    assert_eq!(
        d.peer("10.244.9.9".parse().unwrap()).await.unwrap(),
        PeerLookup::Unknown
    );
    d.stop(id.tenant, s.id).await.unwrap();
    assert_eq!(d.peer(ip).await.unwrap(), PeerLookup::Unknown);
}

/// Kimi review of RT-GATE, finding 1: a pod that a holder of the runtime token makes again
/// under a sandbox's name and labels (another uid, never launched), and a run whose pod was
/// never launched, answer nobody at their addresses; the honest launched pod answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pod_made_again_is_never_the_caller() {
    use ruum_core::runtime::{PeerBook, PeerLookup};
    let w = world(false).await;
    let d = w.quiet_driver();
    let ip_of = |pod: &str| -> std::net::IpAddr {
        w.fake
            .pod(NS, pod)
            .and_then(|p| {
                p.pointer("/status/podIP")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            })
            .expect("the pod's address")
            .parse()
            .unwrap()
    };
    // The pod made again.
    let again_id = identity();
    let again = d.start(w.service(again_id, None)).await.unwrap();
    let again_pod = ruum_runtime::kube::pod_name(again.id, 1);
    assert_eq!(wait_launched(&w, &again_pod).await, 200);
    wait_pod_ip(&w, &again_pod).await;
    assert!(
        matches!(d.peer(ip_of(&again_pod)).await.unwrap(), PeerLookup::Sandbox(p) if p.identity == again_id),
        "the launched pod answers"
    );
    let copy = w.fake.pod(NS, &again_pod).unwrap();
    w.fake.remove_pod(NS, &again_pod);
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    assert_eq!(w.create_pod(&copy).await, 201);
    wait_pod_ip(&w, &again_pod).await;
    assert_eq!(
        d.peer(ip_of(&again_pod)).await.unwrap(),
        PeerLookup::Unknown,
        "a pod made again answered as the sandbox"
    );
    // A run whose pod never got its launch.
    let unlaunched_id = identity();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let unlaunched = d.start(w.service(unlaunched_id, None)).await.unwrap();
    let unlaunched_pod = ruum_runtime::kube::pod_name(unlaunched.id, 1);
    wait_pod_ip(&w, &unlaunched_pod).await;
    assert_eq!(
        d.peer(ip_of(&unlaunched_pod)).await.unwrap(),
        PeerLookup::Unknown,
        "a pod that was never launched answered as the sandbox"
    );
}

/// A pod that disappears (a node loss, an eviction) ends its instance as killed; the run is
/// charged once, however many processes look.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vanished_pod_ends_the_instance() {
    let w = world(false).await;
    let usage = Arc::new(MemoryUsage::new());
    let a = w.driver(usage.clone());
    let b = w.driver(usage.clone());
    let id = identity();
    let s = a.start(w.spec(id, &[Step::Serve])).await.unwrap();
    wait_state(&a, id.tenant, s.id, |x| *x == InstanceState::Running).await;
    w.fake
        .remove_pod(NS, &ruum_runtime::kube::pod_name(s.id, 1));
    let (x, y) = tokio::join!(a.status(id.tenant, s.id), b.status(id.tenant, s.id));
    for st in [x.unwrap().state, y.unwrap().state] {
        match st {
            InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
            other => panic!("the state is {}", other.name()),
        }
    }
    let charged = || {
        usage
            .records()
            .iter()
            .filter(|r| matches!(r, RuntimeUsage::Instance { instance, .. } if *instance == s.id))
            .count()
    };
    // The process whose write ends the run charges it, right after the API server answers that
    // write. It can be a sweep of either driver (every 100 ms): its write lands before the two
    // reads above and its charge after them, when the machine is busy (backlog T-104). So the
    // test waits for the charge, then lets both processes look again before it counts.
    let deadline = Instant::now() + Duration::from_secs(10);
    while charged() == 0 {
        assert!(Instant::now() < deadline, "the run was never charged");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    a.sweep().await;
    b.sweep().await;
    for d in [&a, &b] {
        assert!(matches!(
            d.status(id.tenant, s.id).await.unwrap().state,
            InstanceState::Exited(_)
        ));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let runs = charged();
    assert_eq!(runs, 1, "the run was charged {runs} times");
}

/// Without split streams (the API server's feature gate off) the log is one stream, reported as
/// standard output, still redacted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_log_stream_without_split_streams() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    let mut spec = w.spec(
        id,
        &[
            Step::Print("out".into()),
            Step::Stderr("err".into()),
            Step::Token,
            Step::Exit(0),
        ],
    );
    spec.kind = WorkloadKind::Job(ruum_core::runtime::JobSpec {
        timeout: Duration::from_secs(10),
    });
    let token = spec.workload_token.expose().to_owned();
    let s = d.start(spec).await.unwrap();
    wait_state(&d, id.tenant, s.id, |x| {
        matches!(x, InstanceState::Exited(_))
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let logs = d.logs(id.tenant, s.id, None, 100).await.unwrap();
        let texts: Vec<&str> = logs.iter().map(|l| l.text.as_str()).collect();
        if texts.len() >= 3 {
            assert_eq!(texts[..2], ["out", "err"]);
            assert!(
                !texts.iter().any(|t| t.contains(&token)),
                "the token is in the log"
            );
            assert!(
                logs.iter()
                    .all(|l| l.stream == ruum_core::runtime::LogStream::Stdout)
            );
            break;
        }
        assert!(Instant::now() < deadline, "the log is {texts:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The last event of a pod at the egress proxy is its unregistration. A launch in flight at the
/// stop registers the pod after it and takes that back at once (`Inner::take_back`), so this waits
/// a moment for the end; a registration that stays fails.
async fn assert_unregistered(w: &World, pod: &str) {
    let gone = format!("unregister {pod}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.egress.of(pod).last() != Some(&gone) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let events = w.egress.of(pod);
    assert!(
        events.iter().any(|e| e.starts_with("register ")),
        "{events:?}"
    );
    assert_eq!(
        events.last().map(String::as_str),
        Some(format!("unregister {pod}").as_str()),
        "a registration outlived the run: {events:?}"
    );
}

/// A stop by another process while a registration is in flight leaves no registration behind
/// (review of I6-1, change 1; Kimi finding 2): the record names the registration before it is
/// made, and the registering process reads the record again after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_a_registration_leaves_no_registration() {
    let w = world(false).await;
    let a = w.quiet_driver();
    let b = w.quiet_driver();
    let id = identity();
    w.egress.hold.store(true, Ordering::SeqCst);
    let s = a.start(w.service(id, None)).await.unwrap();
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    let a2 = a.clone();
    let observer = tokio::spawn(async move {
        loop {
            let st = a2.status(id.tenant, s.id).await.unwrap().state;
            if st != InstanceState::Starting {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(10), w.egress.held.notified())
        .await
        .expect("no registration started");
    b.stop(id.tenant, s.id).await.unwrap();
    w.egress.release.notify_one();
    let st = tokio::time::timeout(Duration::from_secs(10), observer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(st, InstanceState::Stopped);
    assert_unregistered(&w, &pod).await;
    assert!(w.fake.pod(NS, &pod).is_none());
}

/// A stop by another process while the sweep registers a running pod again (from its older
/// list) leaves no registration behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_a_reregistration_leaves_no_registration() {
    let w = world(false).await;
    let a = w.quiet_driver();
    let b = w.quiet_driver();
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    wait_state(a.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    // Past `reregister_every`, so the sweep registers again.
    tokio::time::sleep(Duration::from_millis(400)).await;
    w.egress.hold.store(true, Ordering::SeqCst);
    let a2 = a.clone();
    let sweep = tokio::spawn(async move { a2.sweep().await });
    tokio::time::timeout(Duration::from_secs(10), w.egress.held.notified())
        .await
        .expect("the sweep did not register again");
    b.stop(id.tenant, s.id).await.unwrap();
    w.egress.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), sweep)
        .await
        .unwrap()
        .unwrap();
    assert_unregistered(&w, &pod).await;
}

/// After another process scaled an instance to zero and woke a new run, this process never
/// gives the gateway the earlier run's address (review of I6-1, change 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_gateway_never_gets_an_earlier_runs_address() {
    let w = world(false).await;
    // No sweeps: only the test's looks change the state, so a slow start on a busy machine is
    // not scaled to zero before the test touches it (backlog T-104).
    let a = w.quiet_driver();
    let b = w.quiet_driver();
    let id = identity();
    let s = a
        .start(w.service(id, Some(Duration::from_secs(1))))
        .await
        .unwrap();
    wait_running(&b, id.tenant, s.id).await;
    let first = b.upstream(s.id).expect("the first run's address");
    wait_state(&a, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    a.wake(id.tenant, s.id).await.unwrap();
    wait_running(&a, id.tenant, s.id).await;
    let second = a.upstream(s.id).expect("the second run's address");
    assert_ne!(first, second, "the fake gives each pod its own address");
    let st = b.wake(id.tenant, s.id).await.unwrap();
    assert_eq!(st.state, InstanceState::Running);
    assert_eq!(b.upstream(s.id), Some(second));
}

/// The registry lost the image of an instance that scaled to zero (card APP-HEAL): the wake
/// says so and changes nothing (no run, no pod that waits for an image that never comes and
/// ends as a crash), and the instance can still be stopped. With the image back it wakes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_without_its_image_says_so_and_changes_nothing() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let spec = w.service(id, Some(Duration::from_secs(1)));
    let ImageRef::Oci(digest) = spec.image.clone() else {
        panic!("a service runs an image");
    };
    let s = d.start(spec).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
    wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    let pods = w.fake.pods().len();
    let repo = ruum_runtime::repository(&id);
    w.fake.lose_images(&repo);
    let err = d.wake(id.tenant, s.id).await.unwrap_err();
    assert!(matches!(err, RuntimeError::ImageNotFound { .. }), "{err:?}");
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::ScaledToZero
    );
    assert_eq!(w.fake.pods().len(), pods);
    w.fake.push(&repo, digest.as_str());
    d.wake(id.tenant, s.id).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
    w.fake.lose_images(&repo);
    wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    d.stop(id.tenant, s.id).await.unwrap();
}

/// A token rotation through a process that does not follow the log is refused, so a new token
/// never reaches a log without its redaction (review of I6-1, change 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_process_that_redacts_rotates_the_token() {
    let w = world(false).await;
    let a = w.driver(Arc::new(MemoryUsage::new()));
    let b = w.quiet_driver();
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    let err = b
        .rotate_token(id.tenant, s.id, SecretValue::new("tok-new-value-1234"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "runtime_unavailable", "{err}");
    a.rotate_token(id.tenant, s.id, SecretValue::new("tok-new-value-1234"))
        .await
        .unwrap();
}

/// The logs that a process keeps of an instance go after the retention also when another process
/// ended the instance and removed its record (review of I6-1, change 6).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_logs_go_when_another_process_ended_the_instance() {
    let mut w = world(false).await;
    w.cfg.ended_retention = Duration::from_millis(300);
    let a = w.quiet_driver();
    let b = w.quiet_driver();
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    wait_state(a.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    assert_eq!(a.kept_instances(), 1);
    b.stop(id.tenant, s.id).await.unwrap();
    a.sweep().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    b.sweep().await;
    assert!(w.fake.config_maps().is_empty(), "b removed the record");
    a.sweep().await;
    assert_eq!(
        a.kept_instances(),
        0,
        "a kept the logs of a removed instance"
    );
}

/// A wake after a failed unregistration of the previous run waits until it passes (Kimi finding
/// 3): a new run never forgets a registration.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_waits_for_the_previous_unregistration() {
    let w = world(false).await;
    // No sweep: only the test's looks change the state, so a slow start or wake on a busy
    // machine is not scaled to zero before the test touches it (backlog T-104).
    let a = w.quiet_driver();
    let id = identity();
    let s = a
        .start(w.service(id, Some(Duration::from_secs(1))))
        .await
        .unwrap();
    wait_running(&a, id.tenant, s.id).await;
    let first = ruum_runtime::kube::pod_name(s.id, 1);
    w.egress.refuse.store(true, Ordering::SeqCst);
    wait_state(&a, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    let err = a.wake(id.tenant, s.id).await.unwrap_err();
    assert_eq!(err.code(), "runtime_unavailable", "{err}");
    assert!(w.fake.pod(NS, &first).is_some(), "the registered pod went");
    w.egress.refuse.store(false, Ordering::SeqCst);
    a.wake(id.tenant, s.id).await.unwrap();
    wait_running(&a, id.tenant, s.id).await;
    let second = ruum_runtime::kube::pod_name(s.id, 2);
    let events = w.egress.events.lock().unwrap().clone();
    let un = events
        .iter()
        .position(|e| *e == format!("unregister {first}"));
    let re = events
        .iter()
        .position(|e| e.starts_with(&format!("register {second} ")));
    assert!(
        matches!((un, re), (Some(u), Some(r)) if u < r),
        "{events:?}"
    );
    a.sweep().await;
    assert!(w.fake.pod(NS, &first).is_none(), "the old pod stayed");
}

/// A start that the sweep's first list missed keeps its pod: the record is read again before an
/// orphan pod is deleted (Kimi finding 10, the race fix of `f497d42`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_the_sweeps_list_missed_keeps_its_pod() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    // No egress route: no registration names the pod, so only the record's state keeps it.
    let mut spec = w.service(id, None);
    spec.routes = Vec::new();
    let s = d.start(spec).await.unwrap();
    wait_state(d.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    w.fake.hide_records_once.store(true, Ordering::SeqCst);
    d.sweep().await;
    assert!(
        w.fake
            .pod(NS, &ruum_runtime::kube::pod_name(s.id, 1))
            .is_some(),
        "the sweep deleted a running pod"
    );
}

/// A short job's log is read also when the job ended between the log request and the pod look
/// (Kimi finding 10, the race fix of `f497d42`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_jobs_log_is_read_after_it_ended() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.spec(id, &[Step::Print("only line".into()), Step::Exit(0)]);
    spec.kind = WorkloadKind::Job(ruum_core::runtime::JobSpec {
        timeout: Duration::from_secs(10),
    });
    w.fake.log_not_ready_once.store(true, Ordering::SeqCst);
    let s = d.start(spec).await.unwrap();
    wait_state(d.as_ref(), id.tenant, s.id, |x| {
        matches!(x, InstanceState::Exited(_))
    })
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let logs = d.logs(id.tenant, s.id, None, 10).await.unwrap();
        if logs.iter().any(|l| l.text == "only line") {
            break;
        }
        assert!(Instant::now() < deadline, "the log was lost: {logs:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The fake's admission is the namespace's rule set (S-83, S-89): the supervisor's pod passes
/// (every test above); a Secret volume, an environment value from any object, `envFrom`,
/// another service account, a projected token of another audience or lifetime, another init
/// container, a writable supervisor volume and another termination message path are refused.
#[test]
fn the_admission_rules_admit_only_the_supervisor_shape() {
    let base = serde_json::json!({
        "metadata": { "labels": { "ruum.instance": uuid::Uuid::now_v7().to_string() } },
        "spec": {
            "runtimeClassName": "gvisor",
            "serviceAccountName": "ruum-sandbox",
            "automountServiceAccountToken": false,
            "initContainers": [{ "name": "ruum-supervisor", "volumeMounts": [{ "name": "ruum-bin", "mountPath": "/ruum/bin" }] }],
            "containers": [{ "name": "app", "env": [{ "name": "MODE", "value": "x" }],
                "terminationMessagePath": "/dev/termination-log", "terminationMessagePolicy": "File",
                "volumeMounts": [{ "name": "ruum-bin", "mountPath": "/ruum/bin", "readOnly": true }] }],
            "volumes": [
                { "name": "ruum-bin", "emptyDir": { "medium": "Memory" } },
                { "name": "ruum-id", "projected": { "sources": [{ "serviceAccountToken": {
                    "audience": "ruum-supervisor", "expirationSeconds": 600, "path": "token" } }] } },
            ],
        },
    });
    assert_eq!(kube_fake::admit(&base), Ok(()));
    let change = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut p = base.clone();
        f(&mut p);
        p
    };
    let cases = [
        (
            "a Secret volume",
            change(&|p| {
                p["spec"]["volumes"][0] =
                    serde_json::json!({ "name": "t", "secret": { "secretName": "ruum-i-0" } })
            }),
        ),
        (
            "an environment value from a Secret",
            change(
                &|p| p["spec"]["containers"][0]["env"] = serde_json::json!([{ "name": "X", "valueFrom": { "secretKeyRef": { "name": "x", "key": "y" } } }]),
            ),
        ),
        (
            "an environment value from a ConfigMap",
            change(
                &|p| p["spec"]["containers"][0]["env"] = serde_json::json!([{ "name": "X", "valueFrom": { "configMapKeyRef": { "name": "x", "key": "y" } } }]),
            ),
        ),
        (
            "envFrom",
            change(&|p| {
                p["spec"]["containers"][0]["envFrom"] =
                    serde_json::json!([{ "secretRef": { "name": "x" } }])
            }),
        ),
        (
            "the default service account",
            change(&|p| p["spec"]["serviceAccountName"] = serde_json::json!("default")),
        ),
        (
            "the server's service account",
            change(&|p| p["spec"]["serviceAccountName"] = serde_json::json!("ruum-server")),
        ),
        (
            "an API audience",
            change(&|p| {
                p["spec"]["volumes"][1]["projected"]["sources"][0]["serviceAccountToken"]["audience"] =
                    serde_json::json!("https://kubernetes.default.svc")
            }),
        ),
        (
            "a long-lived token",
            change(&|p| {
                p["spec"]["volumes"][1]["projected"]["sources"][0]["serviceAccountToken"]["expirationSeconds"] =
                    serde_json::json!(86400)
            }),
        ),
        (
            "a projected Secret",
            change(&|p| {
                p["spec"]["volumes"][1]["projected"]["sources"] =
                    serde_json::json!([{ "secret": { "name": "x" } }])
            }),
        ),
        (
            "a second source",
            change(&|p| {
                p["spec"]["volumes"][1]["projected"]["sources"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!({ "configMap": { "name": "x" } }))
            }),
        ),
        (
            "another init container",
            change(&|p| p["spec"]["initContainers"][0]["name"] = serde_json::json!("other")),
        ),
        (
            "an init container with more mounts",
            change(&|p| {
                p["spec"]["initContainers"][0]["volumeMounts"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!({ "name": "ruum-id", "mountPath": "/x" }))
            }),
        ),
        (
            "a writable supervisor",
            change(&|p| {
                p["spec"]["containers"][0]["volumeMounts"][0]["readOnly"] = serde_json::json!(false)
            }),
        ),
        (
            "another termination path",
            change(&|p| {
                p["spec"]["containers"][0]["terminationMessagePath"] = serde_json::json!("/tmp/x")
            }),
        ),
        (
            "a fallback to logs",
            change(&|p| {
                p["spec"]["containers"][0]["terminationMessagePolicy"] =
                    serde_json::json!("FallbackToLogsOnError")
            }),
        ),
        (
            "no gVisor",
            change(&|p| p["spec"]["runtimeClassName"] = serde_json::json!("runc")),
        ),
        (
            "an automounted token",
            change(&|p| p["spec"]["automountServiceAccountToken"] = serde_json::json!(true)),
        ),
        (
            "an ephemeral container",
            change(&|p| p["spec"]["ephemeralContainers"] = serde_json::json!([{ "name": "x" }])),
        ),
        (
            "no init container",
            change(&|p| {
                p["spec"].as_object_mut().unwrap().remove("initContainers");
            }),
        ),
        (
            "no supervisor mount",
            change(&|p| p["spec"]["containers"][0]["volumeMounts"] = serde_json::json!([])),
        ),
        (
            "two projected tokens",
            change(&|p| {
                let mut v = p["spec"]["volumes"][1].clone();
                v["name"] = serde_json::json!("ruum-id2");
                p["spec"]["volumes"].as_array_mut().unwrap().push(v);
            }),
        ),
    ];
    for (what, pod) in cases {
        assert!(kube_fake::admit(&pod).is_err(), "{what} was admitted");
    }
}

/// The launch decision trusts the pod's `status.podIPs` and its app container's `startedAt`
/// (S-89), so the runtime identity may never write a pod or its status (review of I6-20,
/// required change 3; `ops/rbac-check.sh` asserts the same against the live cluster).
#[test]
fn the_runtime_role_writes_no_pod_and_no_pod_status() {
    for (resource, verbs) in kube_fake::role_rules() {
        if resource.starts_with("pods") {
            for v in &verbs {
                assert!(
                    !matches!(v.as_str(), "update" | "patch" | "*"),
                    "the runtime Role may {v} {resource}"
                );
            }
        }
        assert!(
            !matches!(resource.as_str(), "pods/status" | "pods/*" | "*"),
            "the runtime Role names {resource}"
        );
    }
}

/// The runtime identity has no verb on Secrets at all (S-89: no Secret holds a value, so none is
/// needed): create, get, list, watch, patch, update and delete are refused by its Role, and the
/// namespace admits no Secret anyway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runtime_identity_has_no_verb_on_secrets() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let s = d.start(w.service(identity(), None)).await.unwrap();
    let name = ruum_runtime::kube::object_name(s.id);
    let base = format!("{}/api/v1/namespaces/{NS}/secrets", w.cfg.api_url);
    let one = format!("{base}/{name}");
    let http = reqwest::Client::new();
    let body =
        serde_json::json!({ "apiVersion": "v1", "kind": "Secret", "metadata": { "name": name } });
    let calls = [
        ("create", http.post(&base).json(&body)),
        ("get", http.get(&one)),
        ("list", http.get(&base)),
        ("watch", http.get(&base).query(&[("watch", "true")])),
        (
            "patch",
            http.patch(&one)
                .header("content-type", "application/merge-patch+json")
                .body("{}"),
        ),
        ("update", http.put(&one).json(&body)),
        ("delete", http.delete(&one)),
    ];
    for (what, req) in calls {
        let r = req.bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 403, "{what} of a Secret is allowed");
    }
    assert!(
        kube_fake::admit_secret(&body).is_err(),
        "a Secret was admitted"
    );
    assert!(w.fake.secret_names().is_empty());
}

/// Waits until the fake kubelet recorded the launch of `pod` (its status code).
async fn wait_launched(w: &World, pod: &str) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some((_, c)) = w
            .fake
            .launches
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(p, _)| p == pod)
        {
            return *c;
        }
        assert!(Instant::now() < deadline, "no launch of {pod}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl World {
    /// The record ConfigMap of an instance, as the fake stores it.
    fn record(&self, id: ruum_core::runtime::InstanceId) -> serde_json::Value {
        let name = ruum_runtime::kube::object_name(id);
        self.fake
            .config_maps()
            .into_iter()
            .find(|c| c["metadata"]["name"] == serde_json::json!(name))
            .expect("the record")
    }

    /// Replaces the record's data as a holder of the runtime identity's token can (`PUT` with
    /// the current resourceVersion).
    async fn put_record_data(&self, id: ruum_core::runtime::InstanceId, data: serde_json::Value) {
        self.put_record(id, |cm| cm["data"] = data).await;
    }

    /// Changes the record ConfigMap (metadata too) with `f` and writes it back, as a writer of
    /// ConfigMaps can.
    async fn put_record(
        &self,
        id: ruum_core::runtime::InstanceId,
        f: impl FnOnce(&mut serde_json::Value),
    ) {
        let mut cm = self.record(id);
        f(&mut cm);
        let url = format!(
            "{}/api/v1/namespaces/{NS}/configmaps/{}",
            self.cfg.api_url,
            ruum_runtime::kube::object_name(id)
        );
        let r = reqwest::Client::new()
            .put(url)
            .bearer_auth(TOKEN)
            .json(&cm)
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.status());
    }

    /// Changes the record's JSON (`data.record`) with `f` and writes it back.
    async fn change_record(
        &self,
        id: ruum_core::runtime::InstanceId,
        f: impl Fn(&mut serde_json::Value),
    ) {
        let cm = self.record(id);
        let mut rec: serde_json::Value =
            serde_json::from_str(cm["data"]["record"].as_str().unwrap()).unwrap();
        f(&mut rec);
        self.put_record_data(id, serde_json::json!({ "record": rec.to_string() }))
            .await;
    }

    /// A projected token for `pod` (its name and uid now) and the pod's address, as the kubelet
    /// gives them to the pod.
    fn pod_token(&self, pod: &str) -> (String, std::net::IpAddr) {
        let p = self.fake.pod(NS, pod).expect("the pod");
        let tok = self.fake.issue(kube_fake::Issued {
            audience: "ruum-supervisor".into(),
            namespace: NS.into(),
            service_account: "ruum-sandbox".into(),
            pod: pod.into(),
            pod_uid: p["metadata"]["uid"].as_str().unwrap().into(),
            exp: time::OffsetDateTime::now_utc().unix_timestamp() + 600,
        });
        let ip = p["status"]["podIP"].as_str().unwrap().parse().unwrap();
        (tok, ip)
    }

    /// Makes a pod as a holder of the runtime identity's token can (`POST`).
    async fn create_pod(&self, pod: &serde_json::Value) -> u16 {
        let mut body = pod.clone();
        if let Some(m) = body["metadata"].as_object_mut() {
            for k in ["uid", "resourceVersion", "namespace"] {
                m.remove(k);
            }
        }
        body.as_object_mut().unwrap().remove("status");
        reqwest::Client::new()
            .post(format!("{}/api/v1/namespaces/{NS}/pods", self.cfg.api_url))
            .bearer_auth(TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

/// S-89, the binding the pod's creator cannot forge: a holder of the runtime identity's token
/// deletes a running sandbox pod and makes it again, the same in every byte (it passes the
/// admission rules and the exhaustive read-back). The new pod has another uid, so the kubelet's
/// token names a pod that the seal does not: its launch is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pod_made_again_by_the_runtime_identity_gets_no_launch_data() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.spec(id, &[Step::Env("API_KEY".into()), Step::Serve]);
    let secret = format!("victim-{}", uuid::Uuid::now_v7().simple());
    spec.env = vec![EnvVar::secret("API_KEY", SecretValue::new(secret.clone()))];
    let s = d.start(spec).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let honest = w.fake.pod(NS, &pod_n).unwrap();
    let url = format!("{}/api/v1/namespaces/{NS}/pods/{pod_n}", w.cfg.api_url);
    let r = reqwest::Client::new()
        .delete(url)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    w.fake.launches.lock().unwrap().clear();
    assert_eq!(w.create_pod(&honest).await, 201, "the copy is admitted");
    assert_eq!(
        wait_launched(&w, &pod_n).await,
        403,
        "the copy got the launch data"
    );
    let raw = w.fake.raw_log(NS, &pod_n);
    assert!(!raw.contains(&secret), "{raw}");
    // A pod under another name with the victim's labels gets nothing either.
    let mut other = honest.clone();
    other["metadata"]["name"] = serde_json::json!(format!("{pod_n}9"));
    assert_eq!(w.create_pod(&other).await, 201);
    assert_eq!(wait_launched(&w, &format!("{pod_n}9")).await, 403);
}

/// S-89: the launch data is given once per pod, only to the pod's own address, only for a token
/// of the sandbox ServiceAccount with the audience ruum-supervisor; a token request comes only
/// after the launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_launch_is_once_per_pod_from_its_address_and_audience() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let (tok, ip) = w.pod_token(&pod_n);
    assert_eq!(
        d.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "a second launch"
    );
    assert!(
        d.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .is_ok(),
        "the token after the launch"
    );
    let elsewhere: std::net::IpAddr = "10.9.9.9".parse().unwrap();
    assert_eq!(
        d.supervisor_token(&tok, elsewhere, kube_fake::key_for(&tok).as_deref())
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden,
        "another address"
    );
    let p = w.fake.pod(NS, &pod_n).unwrap();
    let uid = p["metadata"]["uid"].as_str().unwrap().to_owned();
    for (what, aud, sa) in [
        ("another audience", "kubernetes", "ruum-sandbox"),
        ("another ServiceAccount", "ruum-supervisor", "default"),
    ] {
        let bad = w.fake.issue(kube_fake::Issued {
            audience: aud.into(),
            namespace: NS.into(),
            service_account: sa.into(),
            pod: pod_n.clone(),
            pod_uid: uid.clone(),
            exp: time::OffsetDateTime::now_utc().unix_timestamp() + 600,
        });
        assert_eq!(
            d.supervisor_token(&bad, ip, kube_fake::key_for(&bad).as_deref())
                .await
                .unwrap_err(),
            LaunchRefusal::Forbidden,
            "{what}"
        );
    }
    assert_eq!(
        d.supervisor_token(
            "not-a-token",
            ip,
            kube_fake::key_for("not-a-token").as_deref()
        )
        .await
        .unwrap_err(),
        LaunchRefusal::Forbidden
    );
}

/// S-89: a writer of ConfigMaps changes a fixed field of the record (the image), or moves the
/// seal of another instance into it: the seal no longer matches and every request is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_record_or_a_moved_seal_is_refused() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (a, b) = (identity(), identity());
    let sa = d.start(w.service(a, None)).await.unwrap();
    let sb = d.start(w.service(b, None)).await.unwrap();
    let (pa, pb) = (
        ruum_runtime::kube::pod_name(sa.id, 1),
        ruum_runtime::kube::pod_name(sb.id, 1),
    );
    assert_eq!(wait_launched(&w, &pa).await, 200);
    assert_eq!(wait_launched(&w, &pb).await, 200);
    let (ta, ia) = w.pod_token(&pa);
    let (tb, ib) = w.pod_token(&pb);
    assert!(
        d.supervisor_token(&ta, ia, kube_fake::key_for(&ta).as_deref())
            .await
            .is_ok()
    );
    w.change_record(sa.id, |r| {
        r["image"] = serde_json::json!("registry.test:5000/ruum/evil/evil@sha256:00")
    })
    .await;
    assert_eq!(
        d.supervisor_token(&ta, ia, kube_fake::key_for(&ta).as_deref())
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden,
        "a changed image"
    );
    let sealed_a: serde_json::Value =
        serde_json::from_str(w.record(sa.id)["data"]["record"].as_str().unwrap()).unwrap();
    w.change_record(sb.id, |r| r["sealed"] = sealed_a["sealed"].clone())
        .await;
    assert_eq!(
        d.supervisor_token(&tb, ib, kube_fake::key_for(&tb).as_deref())
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden,
        "a moved seal"
    );
}

/// After a wake the new pod's supervisor redacts the tokens that rotations replaced (they stay
/// valid until their expiry): the seal keeps them and the launch answer names them (Kimi
/// re-check of I6-20, finding 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_woken_pod_redacts_the_earlier_tokens() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    // Idle after 3 s: the rotations end well before the scale to zero.
    let spec = w.service(id, Some(Duration::from_secs(3)));
    let first = spec.workload_token.expose().to_owned();
    let s = d.start(spec).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
    let second = format!("tok-second-{}", uuid::Uuid::now_v7().simple());
    let third = format!("tok-third-{}", uuid::Uuid::now_v7().simple());
    for t in [&second, &third] {
        d.touch(id.tenant, s.id).await.unwrap();
        d.rotate_token(id.tenant, s.id, SecretValue::new(t.clone()))
            .await
            .unwrap();
    }
    let st = wait_state(&d, id.tenant, s.id, |x| {
        matches!(x, InstanceState::ScaledToZero | InstanceState::Exited(_))
    })
    .await;
    assert_eq!(
        st,
        InstanceState::ScaledToZero,
        "{st:?} {:?}",
        w.fake.launches.lock().unwrap()
    );
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    d.wake(id.tenant, s.id).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 2);
    let deadline = Instant::now() + Duration::from_secs(10);
    while w
        .fake
        .pod(NS, &pod_n)
        .and_then(|p| p.pointer("/status/podIP").cloned())
        .is_none()
    {
        assert!(Instant::now() < deadline, "the woken pod did not run");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (tok, ip) = w.pod_token(&pod_n);
    let deadline = Instant::now() + Duration::from_secs(10);
    let answer = loop {
        match d.supervisor_launch(&tok, ip).await {
            Ok(a) => break a,
            Err(LaunchRefusal::NotReady) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("the woken pod's launch: {e:?}"),
        }
    };
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["token"], serde_json::json!(third));
    let redact: Vec<String> = serde_json::from_value(answer["redact"].clone()).unwrap();
    assert!(
        redact.contains(&first) && redact.contains(&second),
        "the earlier tokens are not redacted after the wake"
    );
    d.stop(id.tenant, s.id).await.unwrap();
}

/// A touch says that it worked only when the record holds it (card LR-2, independent Kimi review,
/// finding 3): a process that does not hold the instance has no other place for it. Another
/// writer that came first is no failure: the touch is tried again on the new record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_touch_that_is_not_recorded_is_an_error() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let spec = w.service(id, Some(Duration::from_secs(60)));
    let s = d.start(spec).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
    let other = w.quiet_driver();
    let last = || {
        let cm = w.record(s.id);
        let rec: serde_json::Value =
            serde_json::from_str(cm["data"]["record"].as_str().unwrap()).unwrap();
        rec["last_touch_ms"].as_i64().unwrap()
    };
    let old = last() - 30_000;
    let refuse = |n: u32, code: u16| *w.fake.refuse_touches.lock().unwrap() = (n, code);
    for (code, name) in [(409, "conflicts"), (500, "faults")] {
        w.change_record(s.id, |r| r["last_touch_ms"] = old.into())
            .await;
        refuse(1000, code);
        let e = other.touch(id.tenant, s.id).await.unwrap_err();
        assert!(matches!(e, RuntimeError::Unavailable { .. }), "{name}: {e}");
        assert_eq!(last(), old, "{name}");
        // A wake of an instance that runs does not need the touch.
        let woken = other.wake(id.tenant, s.id).await;
        assert!(woken.is_ok(), "{name}: {woken:?}");
        refuse(0, 0);
    }
    w.change_record(s.id, |r| r["last_touch_ms"] = old.into())
        .await;
    refuse(1, 409);
    other.touch(id.tenant, s.id).await.unwrap();
    assert!(last() > old, "the touch was lost to another writer");
    d.stop(id.tenant, s.id).await.unwrap();
}

/// A token rotation seals the new token into the record; the supervisor gets it at its next
/// token request (the conformance suite checks that the app reads it, redacted). An older seal
/// put back by a writer of the record is refused (S-89 rollback).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rotation_reseals_and_an_older_seal_is_refused() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let before = w.record(s.id);
    let new = format!("tok-rotated-{}", uuid::Uuid::now_v7().simple());
    d.rotate_token(id.tenant, s.id, SecretValue::new(new.clone()))
        .await
        .unwrap();
    let after = w.record(s.id);
    assert_ne!(before["data"], after["data"], "the seal did not change");
    assert!(
        !after.to_string().contains(&new),
        "the new token is in the record in the clear"
    );
    let (tok, ip) = w.pod_token(&pod_n);
    let answer = d
        .supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
        .await
        .expect("the current token");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["token"], serde_json::json!(new));
    // The seal of before the rotation, put back (a writer of ConfigMaps): refused.
    w.put_record_data(s.id, before["data"].clone()).await;
    assert_eq!(
        d.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden
    );
}

/// Waits until the fake kubelet gave `pod` an address (it runs).
async fn wait_pod_ip(w: &World, pod: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while w
        .fake
        .pod(NS, pod)
        .and_then(|p| p.pointer("/status/podIP").cloned())
        .is_none()
    {
        assert!(Instant::now() < deadline, "the pod {pod} did not run");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The launch of `pod` as its supervisor asks for it: again while the server answers "not
/// ready".
async fn launch_when_ready(
    d: &KubeDriver,
    tok: &str,
    ip: std::net::IpAddr,
) -> Result<Vec<u8>, LaunchRefusal> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match d.supervisor_launch(tok, ip).await {
            Err(LaunchRefusal::NotReady) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            r => {
                if let Ok(a) = &r {
                    kube_fake::remember_key(tok, a);
                }
                return r;
            }
        }
    }
}

/// T-85: a token rotation reads the seal (generation N), then the pod's launch in the same
/// process writes N+1 before the rotation goes on. The rotation reads the record again and
/// seals the new token; it does not take its own stale read for an older seal put back (which
/// refused the rotation: `a_woken_pod_redacts_the_earlier_tokens` failed so under load).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotation_that_read_before_a_launch_wrote_reads_again() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    // The rotation reads the record twice: its state check, then the reseal. Hold the second.
    w.fake
        .hold_config_map_get(&ruum_runtime::kube::object_name(s.id), 1);
    let new = format!("tok-rotated-{}", uuid::Uuid::now_v7().simple());
    let rotation = {
        let (d, new) = (d.clone(), new.clone());
        tokio::spawn(async move { d.rotate_token(id.tenant, s.id, SecretValue::new(new)).await })
    };
    tokio::time::timeout(Duration::from_secs(10), w.fake.get_held.notified())
        .await
        .expect("the rotation's reseal did not read the record");
    // Meanwhile the launch seals the pod's uid into the launched list: one generation up.
    let answer = launch_when_ready(&d, &tok, ip).await.expect("the launch");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_ne!(answer["token"], serde_json::json!(new));
    w.fake.get_release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), rotation)
        .await
        .expect("the rotation did not end")
        .unwrap()
        .expect("the rotation after a launch in the same process");
    let answer = d
        .supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
        .await
        .expect("the token");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["token"], serde_json::json!(new));
    d.stop(id.tenant, s.id).await.unwrap();
}

/// T-85, the other order: the launch reads the seal (generation N), then a token rotation in
/// the same process writes N+1. The launch reads the record again and answers with the new
/// token; it does not refuse the pod for an older seal put back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_that_read_before_a_rotation_wrote_reads_again() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    // The launch reads the record once per try (a try that is not ready stops before it).
    w.fake
        .hold_config_map_get(&ruum_runtime::kube::object_name(s.id), 0);
    let launch = {
        let (d, tok) = (d.clone(), tok.clone());
        tokio::spawn(async move { launch_when_ready(&d, &tok, ip).await })
    };
    tokio::time::timeout(Duration::from_secs(10), w.fake.get_held.notified())
        .await
        .expect("the launch did not read the record");
    let new = format!("tok-rotated-{}", uuid::Uuid::now_v7().simple());
    d.rotate_token(id.tenant, s.id, SecretValue::new(new.clone()))
        .await
        .expect("the rotation");
    w.fake.get_release.notify_one();
    let answer = tokio::time::timeout(Duration::from_secs(10), launch)
        .await
        .expect("the launch did not end")
        .unwrap()
        .expect("the launch after a rotation in the same process");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["token"], serde_json::json!(new));
    d.stop(id.tenant, s.id).await.unwrap();
}

/// S-91: the running instances' log rings of one process stay within the live budget and each
/// tenant's share as lines arrive; the sweep brings the total under the budget by taking from
/// the tenant with the most bytes, so a quiet tenant keeps its lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_logs_stay_within_the_budget() {
    let mut w = world(false).await;
    w.cfg.max_live_log_bytes = 96 * 1024;
    w.cfg.max_tenant_live_log_bytes = 48 * 1024;
    let d = w.quiet_driver();
    let quiet = identity();
    let q = d
        .start(w.spec(quiet, &[Step::Print("quiet line".into()), Step::Serve]))
        .await
        .unwrap();
    let line = "n".repeat(1000);
    let mut steps: Vec<Step> = (0..60).map(|_| Step::Print(line.clone())).collect();
    steps.push(Step::Serve);
    let (a, b) = (identity(), identity());
    let mut ids = Vec::new();
    for t in [a, b] {
        for _ in 0..4 {
            ids.push((t, d.start(w.spec(t, &steps)).await.unwrap().id));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    // Every program printed its 60 lines (the pod logs hold them; the driver's rings keep what
    // the budget allows).
    for (_, i) in &ids {
        let pod = ruum_runtime::kube::pod_name(*i, 1);
        while w.fake.raw_log(NS, &pod).lines().count() < 60 {
            assert!(Instant::now() < deadline, "the lines did not arrive");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for t in [a, b] {
        assert!(
            d.live_log_bytes(Some(t.tenant)) <= 48 * 1024,
            "{}",
            d.live_log_bytes(Some(t.tenant))
        );
    }
    assert!(d.live_log_bytes(None) <= 96 * 1024 + 48 * 1024);
    d.sweep().await;
    assert!(
        d.live_log_bytes(None) <= 96 * 1024,
        "{}",
        d.live_log_bytes(None)
    );
    assert_eq!(
        d.logs(quiet.tenant, q.id, None, 10).await.unwrap().len(),
        1,
        "the quiet tenant lost its line"
    );
}

/// One tenant cannot take every instance slot of a process with instances scaled to zero (Kimi
/// run 15, I6-1 finding 5; backlog R2A-9): past its share its start is `unavailable`, and another
/// tenant still starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenant_cannot_take_every_slot() {
    let mut w = world(false).await;
    w.cfg.max_instances = 4;
    w.cfg.max_tenant_instances = 2;
    // No sweep of its own: on a busy machine a sweep scaled an instance (idle after 200 ms) to
    // zero while its start was still writing the seal, and the start failed (backlog T-104).
    // The test's own looks scale them to zero.
    let d = w.quiet_driver();
    let a = identity();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let s = d
            .start(w.service(a, Some(Duration::from_millis(200))))
            .await
            .unwrap();
        ids.push(s.id);
    }
    for i in &ids {
        wait_state(&d, a.tenant, *i, |x| *x == InstanceState::ScaledToZero).await;
    }
    for _ in 0..2 {
        let err = d
            .start(w.service(a, Some(Duration::from_millis(200))))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "runtime_unavailable", "{err}");
    }
    let b = identity();
    for _ in 0..2 {
        d.start(w.service(b, None)).await.unwrap();
    }
}

/// Starts at the same time cannot pass a tenant's share together: the slot is taken under the
/// lock of the check (Kimi review of the fix of finding 5).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_starts_keep_the_tenant_share() {
    let mut w = world(false).await;
    w.cfg.max_instances = 8;
    w.cfg.max_tenant_instances = 2;
    let d = Arc::new(w.driver(Arc::new(MemoryUsage::new())));
    let a = identity();
    let specs: Vec<_> = (0..6).map(|_| w.service(a, None)).collect();
    let tasks: Vec<_> = specs
        .into_iter()
        .map(|spec| {
            let d = d.clone();
            tokio::spawn(async move { d.start(spec).await })
        })
        .collect();
    let mut ok = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => ok += 1,
            Err(e) => assert_eq!(e.code(), "runtime_unavailable", "{e}"),
        }
    }
    assert_eq!(ok, 2, "{ok} starts passed a share of 2");
}

/// The logs of an instance scaled to zero count to the byte cap (Kimi run 15, I6-1 finding 5):
/// past it they go, and the instance keeps its values (a token rotation still works).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scaled_to_zero_logs_count_to_the_byte_cap() {
    let mut w = world(false).await;
    w.cfg.max_ended_log_bytes = 1;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.spec(id, &[Step::Print("hello from the run".into()), Step::Serve]);
    spec.kind = WorkloadKind::Service(ServiceSpec {
        port: 8080,
        health: None,
        idle_timeout: Some(Duration::from_millis(200)),
    });
    let s = d.start(spec).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while d.logs(id.tenant, s.id, None, 10).await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no log line");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    loop {
        d.sweep().await;
        if d.status(id.tenant, s.id).await.unwrap().state == InstanceState::ScaledToZero {
            break;
        }
        assert!(Instant::now() < deadline, "it did not scale to zero");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.sweep().await;
    assert!(
        d.logs(id.tenant, s.id, None, 10).await.unwrap().is_empty(),
        "the logs of an instance scaled to zero stayed past the byte cap"
    );
    assert_eq!(d.kept_instances(), 1, "the instance was forgotten");
    d.rotate_token(id.tenant, s.id, SecretValue::new("tok-after-the-cap-1234"))
        .await
        .unwrap();
}

/// The launch comes only within two minutes of the app container's start (Kimi review of I6-20,
/// finding 2): later it can only be the app asking again, which a seal put back on another
/// replica could otherwise hide. The kubelet writes the start; the pod's creator cannot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_launch_is_refused_long_after_the_start() {
    let w = world(false).await;
    let d = w.quiet_driver();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while w
        .fake
        .pod(NS, &pod_n)
        .and_then(|p| p.pointer("/status/podIP").cloned())
        .is_none()
    {
        assert!(Instant::now() < deadline, "the pod did not run");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (tok, ip) = w.pod_token(&pod_n);
    // The kubelet writes the status on its own schedule (Kimi re-check of I6-20, finding 2): no
    // start or no address in it yet means "ask again", never a final refusal.
    let saved = w.fake.pod(NS, &pod_n).unwrap()["status"].clone();
    w.fake.edit_pod_status(NS, &pod_n, |st| {
        st["containerStatuses"][0]["state"] = serde_json::json!({ "waiting": {} });
    });
    assert_eq!(
        d.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::NotReady,
        "no start in the status yet"
    );
    w.fake.edit_pod_status(NS, &pod_n, |st| {
        st.as_object_mut().unwrap().remove("containerStatuses");
    });
    assert_eq!(
        d.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::NotReady,
        "no container status yet"
    );
    let running = saved.clone();
    w.fake.edit_pod_status(NS, &pod_n, |st| {
        *st = running;
        st.as_object_mut().unwrap().remove("podIP");
        st["podIPs"] = serde_json::json!([]);
    });
    assert_eq!(
        d.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::NotReady,
        "no address in the status yet"
    );
    let ended = saved.clone();
    w.fake.edit_pod_status(NS, &pod_n, |st| {
        *st = ended;
        st["containerStatuses"][0]["state"] =
            serde_json::json!({ "terminated": { "exitCode": 0, "reason": "Completed" } });
    });
    assert_eq!(
        d.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "an app container that ended"
    );
    w.fake.edit_pod_status(NS, &pod_n, |st| *st = saved);
    w.fake.age_pod(NS, &pod_n, 600);
    assert_eq!(
        d.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "a launch ten minutes after the start"
    );
    w.fake.age_pod(NS, &pod_n, 1);
    assert!(
        d.supervisor_launch(&tok, ip).await.is_ok(),
        "the launch right after the start"
    );
}

/// Backlog I620-9: a writer of ConfigMaps saves the seal of a pod's run before its launch and
/// puts it back after the launch. Another server process (or a restarted one) that shares the
/// platform database's ledger refuses the pod a second launch, within the launch window too: the
/// ledger keeps the generation mark and the launch. A process with a ledger of its own (the
/// residual before I620-9) would launch it again, which the control case shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_back_seal_gets_no_second_launch_on_another_replica() {
    let w = world(false).await;
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let a = w.driver_with(w.cfg.clone(), shared.clone());
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = a.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    // The seal of the run with its pod, before the launch (generation N, no launched pod).
    let deadline = Instant::now() + Duration::from_secs(10);
    let before = loop {
        let r = w.record(s.id);
        let sealed = r["data"]["record"]
            .as_str()
            .is_some_and(|t| t.contains("\"sealed\":\"v1."));
        if sealed {
            break r;
        }
        assert!(Instant::now() < deadline, "the run was not sealed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(launch_when_ready(&a, &tok, ip).await.is_ok(), "the launch");
    w.put_record_data(s.id, before["data"].clone()).await;
    let b = w.driver_with(w.cfg.clone(), shared.clone());
    assert_eq!(
        b.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "another replica launched the pod again from a seal put back"
    );
    assert_eq!(
        a.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "the same replica launched the pod again"
    );
    // The control: a process whose ledger is its own sees nothing of the first launch.
    let own = w.driver_with(
        w.cfg.clone(),
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    assert!(
        own.supervisor_launch(&tok, ip).await.is_ok(),
        "the control: without the shared ledger the put-back seal opens a second launch"
    );
}

/// Kimi, run 17, finding 1: a writer of ConfigMaps adds a finalizer to a launched pod's record
/// and makes it look ended past its retention, so the sweep's `DELETE` is accepted but the record
/// stays, under the same uid, with `metadata.deletionTimestamp`. The sweep must keep the record's
/// ledger rows (it forgets them only once a read shows the record gone), and no replica launches
/// a pod from a record that is being deleted: neither one sharing the ledger nor one with a
/// ledger of its own (the control of `a_put_back_seal_gets_no_second_launch_on_another_replica`
/// launches there).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_held_by_a_finalizer_keeps_its_launches_and_launches_nothing() {
    let mut w = world(false).await;
    w.cfg.ended_retention = Duration::from_millis(100);
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let a = w.driver_with(w.cfg.clone(), shared.clone());
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    let pod_uid = w.fake.pod(NS, &pod_n).unwrap()["metadata"]["uid"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let before = loop {
        let r = w.record(s.id);
        if r["data"]["record"]
            .as_str()
            .is_some_and(|t| t.contains("\"sealed\":\"v1."))
        {
            break r;
        }
        assert!(Instant::now() < deadline, "the run was not sealed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let record_uid = before["metadata"]["uid"].as_str().unwrap().to_owned();
    assert!(launch_when_ready(&a, &tok, ip).await.is_ok(), "the launch");
    // The finalizer, and the record ended long ago and unregistered.
    w.put_record(s.id, |cm| {
        cm["metadata"]["finalizers"] = serde_json::json!(["example.com/hold"]);
        let mut rec: serde_json::Value =
            serde_json::from_str(cm["data"]["record"].as_str().unwrap()).unwrap();
        rec["state"] = serde_json::json!({ "state": "stopped" });
        rec["ended_ms"] = serde_json::json!(1);
        rec["registered"] = serde_json::Value::Null;
        cm["data"]["record"] = serde_json::json!(rec.to_string());
    })
    .await;
    // The sweep may not take the pod meanwhile (an unregistration that fails keeps it).
    w.egress.refuse.store(true, Ordering::SeqCst);
    a.sweep().await;
    let held = w.record(s.id);
    assert_eq!(held["metadata"]["uid"].as_str(), Some(record_uid.as_str()));
    assert!(
        held.pointer("/metadata/deletionTimestamp").is_some(),
        "the sweep did not delete the record: {held}"
    );
    assert!(w.fake.pod(NS, &pod_n).is_some(), "the sweep took the pod");
    let r = ruum_runtime::kube::ledger::RecordRef {
        tenant: id.tenant,
        instance: s.id,
        record_uid: record_uid.clone(),
    };
    assert!(
        !shared.claim_launch(&r, &pod_uid).await.unwrap(),
        "the sweep forgot the launch of a record that is still there"
    );
    // The seal from before the launch, put back into the held record.
    w.put_record_data(s.id, before["data"].clone()).await;
    assert!(
        w.record(s.id)
            .pointer("/metadata/deletionTimestamp")
            .is_some()
    );
    let b = w.driver_with(w.cfg.clone(), shared.clone());
    assert_eq!(
        b.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "another replica launched the pod again from a record being deleted"
    );
    let own = w.driver_with(
        w.cfg.clone(),
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    assert_eq!(
        own.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "a record being deleted launched a pod"
    );
    // Once the finalizer goes, the API server removes the record.
    w.put_record(s.id, |cm| {
        cm["metadata"]["finalizers"] = serde_json::json!([]);
    })
    .await;
    assert!(w.fake.config_maps().is_empty(), "the record stayed");
}

/// The claims of a projected token for `pod`, unsigned unless the fake issued it.
fn claims_of(w: &World, pod: &str) -> kube_fake::Issued {
    let p = w.fake.pod(NS, pod).expect("the pod");
    kube_fake::Issued {
        audience: "ruum-supervisor".into(),
        namespace: NS.into(),
        service_account: "ruum-sandbox".into(),
        pod: pod.into(),
        pod_uid: p["metadata"]["uid"].as_str().unwrap().into(),
        exp: time::OffsetDateTime::now_utc().unix_timestamp() + 600,
    }
}

/// Backlog I620-12: a bearer that does not read as a projected token of a sandbox pod at the
/// peer's address costs the API server no `TokenReview`; one that does (a sandbox can write its
/// own pod's claims) is bounded per peer address (429) and for all peers together (503).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forged_tokens_cost_no_review_and_reviews_are_bounded() {
    let w = world(false).await;
    let mut cfg = w.cfg.clone();
    // Few instances, so the small bounds below pass the driver's capacity check.
    cfg.max_instances = 8;
    cfg.max_tenant_instances = 4;
    cfg.peer_reviews_per_minute = 3;
    let d = w.driver_with(
        cfg,
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    let s = d.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let ip: std::net::IpAddr = w.fake.pod(NS, &pod_n).unwrap()["status"]["podIP"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let base = w.fake.token_reviews();
    let good = claims_of(&w, &pod_n);
    let elsewhere: std::net::IpAddr = "10.9.9.9".parse().unwrap();
    let mut other_ns = good.clone();
    other_ns.namespace = "ruum".into();
    let mut other_aud = good.clone();
    other_aud.audience = "kubernetes".into();
    let mut no_pod = good.clone();
    no_pod.pod = format!("{pod_n}9");
    let mut other_uid = good.clone();
    other_uid.pod_uid = "another-uid".into();
    let mut expired = good.clone();
    expired.exp = 1;
    for (what, bearer, peer) in [
        ("not a JWT", "not-a-token".to_owned(), ip),
        (
            "another namespace",
            kube_fake::unsigned_token(&other_ns),
            ip,
        ),
        (
            "another audience",
            kube_fake::unsigned_token(&other_aud),
            ip,
        ),
        ("an expired token", kube_fake::unsigned_token(&expired), ip),
        (
            "a pod that does not exist",
            kube_fake::unsigned_token(&no_pod),
            ip,
        ),
        ("another uid", kube_fake::unsigned_token(&other_uid), ip),
        (
            "another address",
            kube_fake::unsigned_token(&good),
            elsewhere,
        ),
    ] {
        assert_eq!(
            d.supervisor_token(&bearer, peer, kube_fake::key_for(&bearer).as_deref())
                .await
                .unwrap_err(),
            LaunchRefusal::Forbidden,
            "{what}"
        );
        assert_eq!(w.fake.token_reviews(), base, "{what} cost a TokenReview");
    }
    // Claims whose pod name or uid is not in the driver's exact form never reach the API path
    // (review of I620-G, required change 1): no call of the fake at all.
    let uid = good.pod_uid.clone();
    let mut bad_names: Vec<(String, String)> = [
        "../configmaps/x".to_owned(),
        format!("{pod_n}/log"),
        format!("{pod_n}?watch=1"),
        format!("{pod_n}%2Flog"),
        pod_n.to_uppercase(),
        format!("{pod_n}/"),
        format!("ruum-i--{}", 1),
        pod_n.replace("-1", "-01"),
        pod_n.replace("-1", "-+1"),
        String::new(),
    ]
    .into_iter()
    .map(|n| (n, uid.clone()))
    .collect();
    for u in [
        "../x",
        "a/b",
        "x?y",
        "",
        "another-uid",
        &uid.to_uppercase(),
        &uid.replace('-', ""),
    ] {
        bad_names.push((pod_n.clone(), u.to_owned()));
    }
    for (name, u) in bad_names {
        let mut c = good.clone();
        c.pod = name.clone();
        c.pod_uid = u.clone();
        let calls = w.fake.calls.lock().unwrap().len();
        assert_eq!(
            d.supervisor_token(
                &kube_fake::unsigned_token(&c),
                ip,
                kube_fake::key_for(&kube_fake::unsigned_token(&c)).as_deref()
            )
            .await
            .unwrap_err(),
            LaunchRefusal::Forbidden,
            "name {name:?} uid {u:?}"
        );
        assert_eq!(
            w.fake.calls.lock().unwrap().len(),
            calls,
            "name {name:?} uid {u:?} reached the API"
        );
    }
    // The ghost claim above put `ip` in its quarantine on `d`: the claims of its own pod now get
    // 429 at once, with no review (Kimi, run 17, third re-check finding 1).
    assert_eq!(
        d.supervisor_token(
            &kube_fake::unsigned_token(&good),
            ip,
            kube_fake::key_for(&kube_fake::unsigned_token(&good)).as_deref()
        )
        .await
        .unwrap_err(),
        LaunchRefusal::TooMany
    );
    assert_eq!(
        w.fake.token_reviews(),
        base,
        "a quarantined address cost a review"
    );
    // Claims that name the pod at its address: reviewed (and refused), exactly the peer's bound
    // in a minute, then 429 without a review. A process with no quarantine yet (another
    // replica), so the per-peer bound itself answers (Kimi, run 17, review k17i620g: on `d` the
    // quarantine answered every claim and the check proved nothing).
    let mut cfg = w.cfg.clone();
    cfg.max_instances = 8;
    cfg.max_tenant_instances = 4;
    cfg.peer_reviews_per_minute = 3;
    let p = w.driver_with(
        cfg,
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    let mut answers = Vec::new();
    for _ in 0..6 {
        answers.push(
            p.supervisor_token(
                &kube_fake::unsigned_token(&good),
                ip,
                kube_fake::key_for(&kube_fake::unsigned_token(&good)).as_deref(),
            )
            .await
            .unwrap_err(),
        );
    }
    assert_eq!(
        answers,
        [
            LaunchRefusal::Forbidden,
            LaunchRefusal::Forbidden,
            LaunchRefusal::Forbidden,
            LaunchRefusal::TooMany,
            LaunchRefusal::TooMany,
            LaunchRefusal::TooMany,
        ],
        "no bound per peer"
    );
    assert_eq!(
        w.fake.token_reviews() - base,
        3,
        "{} reviews for one peer in a minute",
        w.fake.token_reviews() - base
    );
    // The bound of all peers together: a burst of two, one more per second.
    let mut cfg = w.cfg.clone();
    // Few instances, so the small bounds below pass the driver's capacity check.
    cfg.max_instances = 8;
    cfg.max_tenant_instances = 4;
    cfg.review_burst = 2;
    cfg.review_rate_per_sec = 1;
    // A tenant's share is at most the bound of all peers (the bound of all peers alone, with
    // another tenant's peer, is `one_tenant_cannot_spend_every_tenants_reviews`).
    cfg.tenant_review_burst = 2;
    cfg.tenant_review_rate_per_sec = 1;
    let g = w.driver_with(
        cfg,
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    let before = w.fake.token_reviews();
    let mut answers = Vec::new();
    for _ in 0..5 {
        answers.push(
            g.supervisor_token(
                &kube_fake::unsigned_token(&good),
                ip,
                kube_fake::key_for(&kube_fake::unsigned_token(&good)).as_deref(),
            )
            .await
            .unwrap_err(),
        );
    }
    assert!(
        answers.contains(&LaunchRefusal::NotReady),
        "no bound for all peers: {answers:?}"
    );
    assert!(
        w.fake.token_reviews() - before <= 3,
        "{} reviews past the bound of all peers",
        w.fake.token_reviews() - before
    );
}

/// Review of I620-G, required change 3: one tenant's sandboxes that flood the reviews spend
/// only their tenant's share, so another tenant's review is still made; a refusal spends none
/// of the peer's allowance. The control: with a share as large as the bound of all peers, the
/// flood leaves the other tenant `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenant_cannot_spend_every_tenants_reviews() {
    let w = world(false).await;
    let d = w.driver_with(
        w.cfg.clone(),
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    let mut pods = Vec::new();
    for _ in 0..2 {
        let s = d.start(w.service(identity(), None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod_n).await, 200);
        let ip: std::net::IpAddr = w.fake.pod(NS, &pod_n).unwrap()["status"]["podIP"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        pods.push((kube_fake::unsigned_token(&claims_of(&w, &pod_n)), ip));
    }
    let (flood, flood_ip) = pods[0].clone();
    let (other, other_ip) = pods[1].clone();
    for (share, other_reviewed) in [(2, true), (4, false)] {
        let mut cfg = w.cfg.clone();
        // Few instances, so the small bounds below pass the driver's capacity check.
        cfg.max_instances = 8;
        cfg.max_tenant_instances = 4;
        cfg.peer_reviews_per_minute = 1000;
        cfg.review_burst = 4;
        cfg.review_rate_per_sec = 1;
        cfg.tenant_review_burst = share;
        cfg.tenant_review_rate_per_sec = 1;
        let g = w.driver_with(
            cfg,
            Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
        );
        // The flood: unsigned tokens of the first tenant's pod (each review refuses them), until
        // the bound answers 503.
        let mut answers = Vec::new();
        for _ in 0..8 {
            let a = g
                .supervisor_token(&flood, flood_ip, kube_fake::key_for(&flood).as_deref())
                .await
                .unwrap_err();
            answers.push(a);
            if a == LaunchRefusal::NotReady {
                break;
            }
        }
        assert_eq!(
            answers.last(),
            Some(&LaunchRefusal::NotReady),
            "share {share}: no bound: {answers:?}"
        );
        let before = w.fake.token_reviews();
        let a = g
            .supervisor_token(&other, other_ip, kube_fake::key_for(&other).as_deref())
            .await
            .unwrap_err();
        if other_reviewed {
            assert_eq!(
                (a, w.fake.token_reviews() - before),
                (LaunchRefusal::Forbidden, 1),
                "share {share}: the other tenant's review was not made"
            );
        } else {
            assert_eq!(
                (a, w.fake.token_reviews() - before),
                (LaunchRefusal::NotReady, 0),
                "share {share}: the control"
            );
        }
    }
    // A request refused by a bucket spends none of the peer's allowance.
    let mut cfg = w.cfg.clone();
    // Few instances, so the small bounds below pass the driver's capacity check.
    cfg.max_instances = 8;
    cfg.max_tenant_instances = 4;
    cfg.peer_reviews_per_minute = 2;
    cfg.review_burst = 1;
    cfg.review_rate_per_sec = 1;
    cfg.tenant_review_burst = 1;
    cfg.tenant_review_rate_per_sec = 1;
    let g = w.driver_with(
        cfg,
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    assert_eq!(
        g.supervisor_token(&flood, flood_ip, kube_fake::key_for(&flood).as_deref())
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden
    );
    for _ in 0..5 {
        assert_eq!(
            g.supervisor_token(&flood, flood_ip, kube_fake::key_for(&flood).as_deref())
                .await
                .unwrap_err(),
            LaunchRefusal::NotReady,
            "a refused request spent the peer's allowance"
        );
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        g.supervisor_token(&flood, flood_ip, kube_fake::key_for(&flood).as_deref())
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden,
        "the second review of the peer's two was not made"
    );
}

/// Kimi, run 17, re-check finding 1 (backlog I620-17): whole supervisor requests are bounded
/// per tenant, not only the `TokenReview`s. One tenant's sandboxes that send many token requests
/// (cached reviews, each still a pod and record read and a ledger read) spend only their
/// tenant's share, so another tenant's request is still answered; a sandbox that forges tokens
/// from an address whose tenant the pre-check knows pays from that share before any pod read.
/// The control: with a share as large as the bound of all, the flood leaves the other tenant
/// `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenant_cannot_spend_every_tenants_requests() {
    let w = world(false).await;
    let d = w.driver_with(
        w.cfg.clone(),
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    let mut pods = Vec::new();
    for _ in 0..2 {
        let s = d.start(w.service(identity(), None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod_n).await, 200);
        let (tok, ip) = w.pod_token(&pod_n);
        let forged = kube_fake::unsigned_token(&claims_of(&w, &pod_n));
        pods.push((tok, ip, forged));
    }
    let (flood, flood_ip, forged) = pods[0].clone();
    let (other, other_ip, _) = pods[1].clone();
    let pod_reads = || {
        w.fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, verb, r)| verb == "get" && r == "pods")
            .count()
    };
    for (share, other_answered) in [(3, true), (6, false)] {
        let mut cfg = w.cfg.clone();
        // Few instances, so the small bounds below pass the driver's capacity check.
        cfg.max_instances = 8;
        cfg.max_tenant_instances = 4;
        cfg.request_burst = 6;
        cfg.request_rate_per_sec = 1;
        cfg.tenant_request_burst = share;
        cfg.tenant_request_rate_per_sec = 1;
        cfg.unknown_request_burst = 6;
        cfg.unknown_request_rate_per_sec = 1;
        let g = w.driver_with(
            cfg,
            Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
        );
        // The flood: the first tenant's valid token, until the bound answers 503.
        let mut answers = Vec::new();
        for _ in 0..10 {
            let a = g
                .supervisor_token(&flood, flood_ip, kube_fake::key_for(&flood).as_deref())
                .await;
            let stop = a == Err(LaunchRefusal::NotReady);
            answers.push(a.map(|_| ()));
            if stop {
                break;
            }
        }
        assert_eq!(
            answers.last(),
            Some(&Err(LaunchRefusal::NotReady)),
            "share {share}: no bound: {answers:?}"
        );
        assert!(
            answers[0].is_ok(),
            "share {share}: the first request was refused: {answers:?}"
        );
        if share == 3 {
            // A forged token from the flooding pod's address: refused before any pod read.
            let before = pod_reads();
            assert_eq!(
                g.supervisor_token(&forged, flood_ip, kube_fake::key_for(&forged).as_deref())
                    .await
                    .unwrap_err(),
                LaunchRefusal::NotReady,
                "a forged token past the tenant's share"
            );
            assert_eq!(
                pod_reads(),
                before,
                "a forged token past the share read the pod"
            );
        }
        let a = g
            .supervisor_token(&other, other_ip, kube_fake::key_for(&other).as_deref())
            .await;
        if other_answered {
            assert!(
                a.is_ok(),
                "share {share}: the other tenant's request was refused: {:?}",
                a.err()
            );
        } else {
            assert_eq!(
                a.err(),
                Some(LaunchRefusal::NotReady),
                "share {share}: the control"
            );
        }
    }
}

/// Kimi, run 17, second and third re-checks: the tenant of an address comes from the pods the
/// sweep lists (and the pre-check), bound to the pod's uid. A sandbox whose forged tokens name a
/// pod that does not exist gets one pod read, then its address waits in quarantine (`429`, no
/// read, no share spent). Requests from addresses of no known tenant spend only their own share,
/// never the known tenants' bound of all, even when that share is spent. An address that another
/// tenant's pod took over is not charged to its former tenant, also before the next sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_that_reveal_no_tenant_spend_no_other_tenants_share() {
    let w = world(false).await;
    let d = w.driver_with(
        w.cfg.clone(),
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    let mut pods = Vec::new();
    for _ in 0..2 {
        let s = d.start(w.service(identity(), None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod_n).await, 200);
        let (tok, ip) = w.pod_token(&pod_n);
        pods.push((pod_n, tok, ip));
    }
    let (a_pod, a_tok, a_ip) = pods[0].clone();
    let (b_pod, b_tok, b_ip) = pods[1].clone();
    // Claims of a pod that does not exist (the driver's name form, another instance).
    let mut ghost = claims_of(&w, &a_pod);
    ghost.pod =
        ruum_runtime::kube::pod_name(ruum_core::runtime::InstanceId(uuid::Uuid::now_v7()), 1);
    ghost.pod_uid = uuid::Uuid::now_v7().hyphenated().to_string();
    let ghost = kube_fake::unsigned_token(&ghost);
    let driver = |unknown_burst: u32| {
        let mut cfg = w.cfg.clone();
        // Few instances, so the small bounds below pass the driver's capacity check.
        cfg.max_instances = 8;
        cfg.max_tenant_instances = 4;
        cfg.request_burst = 6;
        cfg.request_rate_per_sec = 1;
        cfg.tenant_request_burst = 3;
        cfg.tenant_request_rate_per_sec = 1;
        cfg.unknown_request_burst = unknown_burst;
        cfg.unknown_request_rate_per_sec = 1;
        w.driver_with(
            cfg,
            Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
        )
    };
    let pod_reads = || {
        w.fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, verb, r)| verb == "get" && r == "pods")
            .count()
    };
    // 1. A tenant's own address, a pod that does not exist: one pod read, then quarantine.
    let g = driver(2);
    g.sweep().await;
    let before = pod_reads();
    let mut answers = Vec::new();
    for _ in 0..5 {
        answers.push(
            g.supervisor_token(&ghost, a_ip, kube_fake::key_for(&ghost).as_deref())
                .await
                .map(|_| ()),
        );
    }
    assert_eq!(
        answers,
        vec![
            Err(LaunchRefusal::Forbidden),
            Err(LaunchRefusal::TooMany),
            Err(LaunchRefusal::TooMany),
            Err(LaunchRefusal::TooMany),
            Err(LaunchRefusal::TooMany)
        ],
        "a failed pre-check's address was not held"
    );
    assert_eq!(pod_reads() - before, 1, "a held address read pods");
    assert!(
        g.supervisor_token(&b_tok, b_ip, kube_fake::key_for(&b_tok).as_deref())
            .await
            .is_ok(),
        "the other tenant was refused"
    );
    // 2. Addresses of no pod spend their whole share; the known tenants' bound stays.
    let g = driver(6);
    g.sweep().await;
    let mut answers = Vec::new();
    for i in 1..=7 {
        let ip: std::net::IpAddr = format!("10.123.0.{i}").parse().unwrap();
        answers.push(
            g.supervisor_token(&ghost, ip, kube_fake::key_for(&ghost).as_deref())
                .await
                .map(|_| ()),
        );
    }
    assert_eq!(
        answers
            .iter()
            .filter(|a| **a == Err(LaunchRefusal::Forbidden))
            .count(),
        6
    );
    assert_eq!(answers.last(), Some(&Err(LaunchRefusal::NotReady)));
    assert!(
        g.supervisor_token(&b_tok, b_ip, kube_fake::key_for(&b_tok).as_deref())
            .await
            .is_ok(),
        "unknown addresses spent a known tenant's capacity"
    );
    // 3. The first tenant spends its share, its pod goes, and the second tenant's pod gets its
    // address: the second tenant is answered there before any sweep, and after one.
    let g = driver(2);
    g.sweep().await;
    let mut answers = Vec::new();
    for _ in 0..6 {
        let a = g
            .supervisor_token(&a_tok, a_ip, kube_fake::key_for(&a_tok).as_deref())
            .await
            .map(|_| ());
        let stop = a == Err(LaunchRefusal::NotReady);
        answers.push(a);
        if stop {
            break;
        }
    }
    assert_eq!(answers.last(), Some(&Err(LaunchRefusal::NotReady)));
    w.fake.remove_pod(NS, &a_pod);
    let moved = a_ip.to_string();
    w.fake.edit_pod_status(NS, &b_pod, |st| {
        st["podIP"] = serde_json::json!(moved);
        st["podIPs"] = serde_json::json!([{ "ip": moved }]);
    });
    let a = g
        .supervisor_token(&b_tok, a_ip, kube_fake::key_for(&b_tok).as_deref())
        .await;
    assert!(
        a.is_ok(),
        "a reused address was charged to its former tenant: {:?}",
        a.err()
    );
    g.sweep().await;
    let a = g
        .supervisor_token(&b_tok, a_ip, kube_fake::key_for(&b_tok).as_deref())
        .await;
    assert!(a.is_ok(), "after the sweep: {:?}", a.err());
}

/// Kimi, run 17, second re-check finding 3: the review and request bounds must serve the
/// instance caps (a review per sandbox per review lifetime, a request per token poll, with
/// headroom); the driver refuses bounds that cannot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounds_too_low_for_the_instance_caps_are_refused() {
    let w = world(false).await;
    let ok = |cfg: KubeConfig| {
        KubeDriver::with_ledger(
            cfg,
            w.egress.clone(),
            Arc::new(MemoryUsage::new()),
            Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
        )
        .is_ok()
    };
    assert!(ok(w.cfg.clone()), "the defaults");
    let mut c = w.cfg.clone();
    c.tenant_review_rate_per_sec = 4;
    c.tenant_review_burst = 8;
    assert!(!ok(c), "4 reviews a second for 512 instances of a tenant");
    let mut c = w.cfg.clone();
    c.review_rate_per_sec = 20;
    c.review_burst = 40;
    c.tenant_review_rate_per_sec = 4;
    c.tenant_review_burst = 8;
    c.max_tenant_instances = 64;
    assert!(!ok(c), "20 reviews a second for 4096 instances");
    let mut c = w.cfg.clone();
    c.tenant_request_rate_per_sec = 10;
    assert!(!ok(c), "10 requests a second for 512 instances of a tenant");
    // Rounded up: 61 instances need more than one review a second (61 * 1.5 / 60).
    let mut c = w.cfg.clone();
    c.max_instances = 61;
    c.max_tenant_instances = 61;
    c.review_rate_per_sec = 4;
    c.review_burst = 8;
    c.tenant_review_rate_per_sec = 1;
    c.tenant_review_burst = 1;
    assert!(!ok(c), "one review a second for 61 instances");
    let mut c = w.cfg.clone();
    c.max_instances = 40;
    c.max_tenant_instances = 40;
    c.review_rate_per_sec = 4;
    c.review_burst = 8;
    c.tenant_review_rate_per_sec = 1;
    c.tenant_review_burst = 1;
    assert!(ok(c), "one review a second for 40 instances");
    // No overflow at the largest caps: refused, no panic.
    let mut c = w.cfg.clone();
    c.max_instances = usize::MAX;
    c.max_tenant_instances = usize::MAX;
    assert!(!ok(c), "the largest caps");
}

/// Review of I620-G, required change 2: a launch whose record write the API server refused
/// with a status that writes nothing (`503`) releases its ledger claim, so the supervisor's next
/// ask gets the launch; one whose write may have gone through (`500`) keeps the claim, and the
/// pod gets no launch again: it is told so at once (card SANDBOX-2), so its run ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_write_that_surely_failed_does_not_burn_the_launch() {
    let w = world(false).await;
    let d = w.driver_with(
        w.cfg.clone(),
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new()),
    );
    for (code, launches_after) in [(503u16, true), (500, false)] {
        w.fake.skip_launch_once.store(true, Ordering::SeqCst);
        let s = d.start(w.service(identity(), None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        wait_pod_ip(&w, &pod_n).await;
        let (tok, ip) = w.pod_token(&pod_n);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !w.record(s.id)["data"]["record"]
            .as_str()
            .is_some_and(|t| t.contains("\"sealed\":\"v1."))
        {
            assert!(Instant::now() < deadline, "the run was not sealed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Ask until the refused write was tried (earlier asks may wait for the app's start).
        *w.fake.fail_config_map_put_once.lock().unwrap() = Some(code);
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.fake.fail_config_map_put_once.lock().unwrap().is_some() {
            assert!(
                Instant::now() < deadline,
                "{code}: the launch write was not tried"
            );
            let refusal = d.supervisor_launch(&tok, ip).await.unwrap_err();
            let tried = w.fake.fail_config_map_put_once.lock().unwrap().is_none();
            let want = if tried && !launches_after {
                LaunchRefusal::Forbidden
            } else {
                LaunchRefusal::NotReady
            };
            assert_eq!(refusal, want, "{code}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if launches_after {
            let next = launch_when_ready(&d, &tok, ip).await;
            assert!(next.is_ok(), "{code}: the launch was burnt: {next:?}");
        } else {
            // While the claim is young enough to be in work: ask again; then refused. Never
            // launched.
            let deadline = Instant::now() + Duration::from_secs(40);
            loop {
                match d.supervisor_launch(&tok, ip).await.unwrap_err() {
                    LaunchRefusal::NotReady if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    last => {
                        assert_eq!(last, LaunchRefusal::Forbidden, "{code}");
                        break;
                    }
                }
            }
        }
    }
}

/// Backlog I620-2: with TLS on the launch channel the pod's command names the `https` listener
/// and the pin of the certificate derived from the record key; without TLS and without an
/// encrypted node network the driver does not start.
#[test]
fn the_launch_channel_is_tls_with_the_pin_or_refused() {
    let cfg = staging_config();
    let pod = ruum_runtime::kube::sample_pod(&cfg);
    let cmd: Vec<String> =
        serde_json::from_value(pod["spec"]["containers"][0]["command"].clone()).unwrap();
    let at = |flag: &str| {
        cmd.iter()
            .position(|a| a == flag)
            .and_then(|i| cmd.get(i + 1))
            .cloned()
            .unwrap_or_default()
    };
    assert!(at("--launch-url").starts_with("https://"), "{cmd:?}");
    let pin = ruum_runtime::kube::tls::SupervisorTls::derive(cfg.record_key.as_ref().unwrap())
        .unwrap()
        .pin;
    assert_eq!(at("--server-pin"), pin);
    let mut plain = cfg.clone();
    plain.supervisor_tls = false;
    let cmd = ruum_runtime::kube::sample_pod(&plain).to_string();
    assert!(
        !cmd.contains("--server-pin") && !cmd.contains("https://"),
        "{cmd}"
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let none: Arc<dyn ruum_runtime::EgressRegistry> = Arc::new(ruum_runtime::NoEgress);
        let mut c = cfg.clone();
        c.supervisor_image = format!("r/ruum-supervisor@sha256:{}", "1".repeat(64));
        c.supervisor_address = "127.0.0.1".into();
        assert!(KubeDriver::new(c.clone(), none.clone(), Arc::new(MemoryUsage::new())).is_ok());
        c.supervisor_tls = false;
        assert!(
            KubeDriver::new(c.clone(), none.clone(), Arc::new(MemoryUsage::new())).is_err(),
            "neither TLS nor an encrypted node network"
        );
        c.network_encrypted = true;
        assert!(KubeDriver::new(c, none, Arc::new(MemoryUsage::new())).is_ok());
    });
}

/// Backlog I620-16: a writer of ConfigMaps changes a new record between its create and its first
/// seal (here its limits, or the record made again under another uid). The first seal binds the
/// record as the server made it, so the start fails, the pod goes and nothing is sealed; the
/// control start without the change runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_seal_binds_the_record_as_made() {
    let w = world(false).await;
    let d = w.quiet_driver();
    type Edit = Box<dyn FnOnce(&mut serde_json::Value) + Send>;
    let edits: Vec<(&str, Edit)> = vec![
        (
            "forged limits",
            Box::new(|cm| {
                let mut rec: serde_json::Value =
                    serde_json::from_str(cm["data"]["record"].as_str().unwrap()).unwrap();
                rec["limits"]["memory_bytes"] = serde_json::json!(8u64 << 30);
                cm["data"]["record"] = serde_json::json!(rec.to_string());
            }),
        ),
        (
            "a record made again",
            Box::new(|cm| {
                cm["metadata"]["uid"] = serde_json::json!(uuid::Uuid::now_v7().to_string());
            }),
        ),
    ];
    for (what, edit) in edits {
        *w.fake.edit_created_config_map_once.lock().unwrap() = Some(edit);
        let pods_before = w.fake.pods().len();
        let err = d.start(w.service(identity(), None)).await.unwrap_err();
        assert!(
            matches!(&err, RuntimeError::Internal { reason } if reason.contains("first seal")),
            "{what}: {err:?}"
        );
        assert_eq!(w.fake.pods().len(), pods_before, "{what}: a pod stayed");
        assert!(
            w.fake.config_maps().iter().all(|cm| !cm["data"]["record"]
                .as_str()
                .is_some_and(|t| t.contains("\"sealed\":\"v1."))),
            "{what}: a forged record was sealed"
        );
    }
    let s = d
        .start(w.service(identity(), None))
        .await
        .expect("the control");
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
}

/// Backlog I620-8: past the start grace, a pod that its run's seal does not name ends the run as
/// killed and goes: a pod made again under the run's name (another uid), and a record that a
/// crash left without its first seal. An honest run of the same age keeps running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pod_that_its_seal_does_not_name_is_ended() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let age = |r: &mut serde_json::Value| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
        r["run_started_ms"] = serde_json::json!(now - 120_000);
    };
    let gone_or_going = |pod: &str| {
        w.fake
            .pod(NS, pod)
            .is_none_or(|p| p["metadata"]["deletionTimestamp"].is_string())
    };
    // The honest control.
    let honest_id = identity();
    let honest = d.start(w.service(honest_id, None)).await.unwrap();
    let honest_pod = ruum_runtime::kube::pod_name(honest.id, 1);
    assert_eq!(wait_launched(&w, &honest_pod).await, 200);
    wait_pod_ip(&w, &honest_pod).await;
    w.change_record(honest.id, age).await;
    // A pod made again by a holder of the runtime token.
    let again_id = identity();
    let again = d.start(w.service(again_id, None)).await.unwrap();
    let again_pod = ruum_runtime::kube::pod_name(again.id, 1);
    assert_eq!(wait_launched(&w, &again_pod).await, 200);
    let copy = w.fake.pod(NS, &again_pod).unwrap();
    w.fake.remove_pod(NS, &again_pod);
    // The copy waits for a launch that never comes (it does not ask, so it does not exit).
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    assert_eq!(w.create_pod(&copy).await, 201);
    wait_pod_ip(&w, &again_pod).await;
    // The same writer keeps the record's start time just ahead of the clock (Kimi re-checks of
    // I620-R): the pod's own creationTimestamp (two minutes ago) still makes the run old.
    w.fake.backdate_pod(NS, &again_pod, 120);
    w.change_record(again.id, |r| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
        r["run_started_ms"] = serde_json::json!(now + 30_000);
    })
    .await;
    // A record without its first seal (a crash between the pod and the seal).
    let crash_id = identity();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let crash = d.start(w.service(crash_id, None)).await.unwrap();
    let crash_pod = ruum_runtime::kube::pod_name(crash.id, 1);
    wait_pod_ip(&w, &crash_pod).await;
    w.change_record(crash.id, |r| {
        r["sealed"] = serde_json::Value::Null;
        age(r);
    })
    .await;
    for (tenant, id, pod) in [
        (again_id.tenant, again.id, &again_pod),
        (crash_id.tenant, crash.id, &crash_pod),
    ] {
        match d.status(tenant, id).await.unwrap().state {
            InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed, "{pod}"),
            other => panic!("{pod}: the state is {}", other.name()),
        }
        assert!(gone_or_going(pod), "{pod} stayed");
    }
    let st = d.status(honest_id.tenant, honest.id).await.unwrap().state;
    assert!(
        matches!(st, InstanceState::Running | InstanceState::Starting),
        "the honest run: {}",
        st.name()
    );
    assert!(!gone_or_going(&honest_pod));
    // The remembered check goes with a record deleted while live (Kimi review of I620-R,
    // finding 1): the sweep keeps only the records its list names.
    assert!(d.remembered_seal_checks() >= 1);
    let url = format!(
        "{}/api/v1/namespaces/{NS}/configmaps/{}",
        w.cfg.api_url,
        ruum_runtime::kube::object_name(honest.id)
    );
    let r = reqwest::Client::new()
        .delete(url)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    d.sweep().await;
    assert_eq!(d.remembered_seal_checks(), 0);
}

/// Backlog I6-21: a run whose pod stays pending (an image that does not pull) ends as killed past
/// the start deadline, and its pod goes; before the deadline it stays starting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_stays_starting_ends_at_the_start_deadline() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    wait_pod_ip(&w, &pod_n).await;
    w.fake.edit_pod_status(NS, &pod_n, |st| {
        *st = serde_json::json!({
            "phase": "Pending",
            "containerStatuses": [{ "name": "app", "ready": false,
                "state": { "waiting": { "reason": "ImagePullBackOff" } } }],
        });
    });
    let back = |secs: i64| {
        move |r: &mut serde_json::Value| {
            let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
            r["run_started_ms"] = serde_json::json!(now - secs * 1000);
        }
    };
    // A pod whose creationTimestamp reads old (an API server clock behind the server's by more
    // than the deadline) does not move the deadline: it counts from the record's start (Kimi
    // re-check 3 of I620-R). The pod's age ends the run only past twice the deadline (independent
    // Kimi review, finding 3; `a_fresh_record_start_does_not_keep_a_run_starting`).
    w.fake.backdate_pod(NS, &pod_n, 1100);
    w.change_record(s.id, back(300)).await;
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::Starting,
        "before the deadline"
    );
    w.change_record(s.id, back(601)).await;
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
    assert!(
        w.fake
            .pod(NS, &pod_n)
            .is_none_or(|p| p["metadata"]["deletionTimestamp"].is_string()),
        "the pod stayed"
    );
}

/// Independent Kimi review of I620-R, finding 1: a seal check remembered for a run holds only for
/// the record it was made on. A writer of ConfigMaps who changes the fixed fields after the check
/// (here the limits), or deletes the record and makes it again with the same data (another uid),
/// gets the run ended as killed at the next observation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remembered_seal_check_binds_the_record() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let age = |r: &mut serde_json::Value| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
        r["run_started_ms"] = serde_json::json!(now - 120_000);
    };
    let mut runs = Vec::new();
    for _ in 0..2 {
        let id = identity();
        let s = d.start(w.service(id, None)).await.unwrap();
        let pod = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod).await, 200);
        wait_pod_ip(&w, &pod).await;
        w.change_record(s.id, age).await;
        let st = d.status(id.tenant, s.id).await.unwrap().state;
        assert!(
            matches!(st, InstanceState::Running | InstanceState::Starting),
            "before the change: {}",
            st.name()
        );
        runs.push((id, s.id, pod));
    }
    assert_eq!(d.remembered_seal_checks(), 2);
    // Forged limits on the first record.
    w.change_record(runs[0].1, |r| {
        r["limits"]["memory_bytes"] = serde_json::json!(8u64 << 30);
    })
    .await;
    // The second record deleted and made again with the same data.
    let mut cm = w.record(runs[1].1);
    let base = format!("{}/api/v1/namespaces/{NS}/configmaps", w.cfg.api_url);
    let http = reqwest::Client::new();
    let r = http
        .delete(format!(
            "{base}/{}",
            ruum_runtime::kube::object_name(runs[1].1)
        ))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    for k in ["uid", "resourceVersion", "creationTimestamp"] {
        if let Some(m) = cm["metadata"].as_object_mut() {
            m.remove(k);
        }
    }
    let r = http
        .post(&base)
        .bearer_auth(TOKEN)
        .json(&cm)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    for (id, inst, pod) in &runs {
        match d.status(id.tenant, *inst).await.unwrap().state {
            InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed, "{pod}"),
            other => panic!("{pod}: the state is {}", other.name()),
        }
        assert!(
            w.fake
                .pod(NS, pod)
                .is_none_or(|p| p["metadata"]["deletionTimestamp"].is_string()),
            "{pod} stayed"
        );
    }
}

/// Independent Kimi review of I620-R, finding 2: a pod made again and then deleted with a long
/// grace time (so it reads as being deleted) is still checked against its run's seal: the run
/// ends as killed and the driver deletes the pod. An honest pod being deleted keeps its run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pod_being_deleted_is_checked_against_the_seal() {
    let w = world(false).await;
    let d = w.quiet_driver();
    // As the API server writes it: `deletionTimestamp` is the time of the delete plus its grace
    // (card SANDBOX-2: a pod that is still there long after that time ends its run,
    // `a_pod_that_does_not_go_ends_its_run`).
    let terminating = |p: &mut serde_json::Value| {
        p["metadata"]["deletionTimestamp"] = serde_json::json!(rfc3339_in(86_400));
        p["metadata"]["deletionGracePeriodSeconds"] = serde_json::json!(86_400);
    };
    // The honest control: a sealed run whose pod is being deleted.
    let honest_id = identity();
    let honest = d.start(w.service(honest_id, None)).await.unwrap();
    let honest_pod = ruum_runtime::kube::pod_name(honest.id, 1);
    assert_eq!(wait_launched(&w, &honest_pod).await, 200);
    wait_pod_ip(&w, &honest_pod).await;
    w.fake.backdate_pod(NS, &honest_pod, 120);
    w.fake.edit_pod(NS, &honest_pod, terminating);
    // A copy of a run's pod, made again by a holder of the runtime token, then deleted with a
    // day of grace.
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    let copy = w.fake.pod(NS, &pod).unwrap();
    w.fake.remove_pod(NS, &pod);
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    assert_eq!(w.create_pod(&copy).await, 201);
    wait_pod_ip(&w, &pod).await;
    w.fake.backdate_pod(NS, &pod, 120);
    w.fake.edit_pod(NS, &pod, terminating);
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
    assert!(w.fake.pod(NS, &pod).is_none(), "the copy stayed");
    let st = d.status(honest_id.tenant, honest.id).await.unwrap().state;
    assert!(
        matches!(st, InstanceState::Running | InstanceState::Starting),
        "the honest run: {}",
        st.name()
    );
    assert!(w.fake.pod(NS, &honest_pod).is_some());
}

/// Independent Kimi review of I620-R, finding 3: a writer of ConfigMaps who keeps the record's
/// start time just ahead of the clock holds a starting run at most twice the start deadline (by
/// the pod's creationTimestamp); and a start time far in the future does not keep a run without
/// a pod starting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_record_start_does_not_keep_a_run_starting() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let ahead = |secs: i64| {
        move |r: &mut serde_json::Value| {
            let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
            r["run_started_ms"] = serde_json::json!(now + secs * 1000);
        }
    };
    // A sealed run whose image does not pull, made 21 minutes ago (twice the deadline is 20).
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    wait_pod_ip(&w, &pod).await;
    w.fake.edit_pod_status(NS, &pod, |st| {
        *st = serde_json::json!({
            "phase": "Pending",
            "containerStatuses": [{ "name": "app", "ready": false,
                "state": { "waiting": { "reason": "ImagePullBackOff" } } }],
        });
    });
    w.fake.backdate_pod(NS, &pod, 1260);
    w.change_record(s.id, ahead(30)).await;
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
    assert!(
        w.fake
            .pod(NS, &pod)
            .is_none_or(|p| p["metadata"]["deletionTimestamp"].is_string()),
        "the pod stayed"
    );
    // A run whose pod is gone, with a start time a day ahead.
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    w.fake.remove_pod(NS, &pod);
    w.change_record(s.id, ahead(86_400)).await;
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
}

/// Independent Kimi review of I620-R, finding 4: a record that names another tenant's pod as its
/// egress registration never gets that registration removed or registered under its identity,
/// not by the observation, the sweep's registration again, or the end of its run. Its own pod's
/// registration goes instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_cannot_unregister_another_tenants_pod() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let victim_id = identity();
    let victim = d.start(w.service(victim_id, None)).await.unwrap();
    wait_state(d.as_ref(), victim_id.tenant, victim.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    let victim_pod = ruum_runtime::kube::pod_name(victim.id, 1);
    assert_eq!(wait_launched(&w, &victim_pod).await, 200);
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    wait_state(d.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    let name_victim = |r: &mut serde_json::Value| {
        r["registered"] = serde_json::json!(ruum_runtime::kube::pod_name(victim.id, 1));
    };
    // The observation and the sweep (past `reregister_every`).
    w.change_record(s.id, name_victim).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    d.sweep().await;
    d.status(id.tenant, s.id).await.unwrap();
    // The end of the run (its pod gone).
    w.change_record(s.id, name_victim).await;
    w.fake.remove_pod(NS, &pod);
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
    assert!(
        !w.egress
            .of(&victim_pod)
            .iter()
            .any(|e| e.starts_with("unregister ")),
        "the victim's registration was removed: {:?}",
        w.egress.of(&victim_pod)
    );
    assert!(
        w.egress
            .tenants
            .lock()
            .unwrap()
            .iter()
            .all(|(n, t)| n != &victim_pod || *t == victim_id.tenant),
        "the victim's pod was registered under another tenant"
    );
    assert_unregistered(&w, &pod).await;
    assert_eq!(
        d.status(victim_id.tenant, victim.id).await.unwrap().state,
        InstanceState::Running
    );
}

/// Kimi re-check of the I620-R fixes: a record that names an earlier run of its own instance as
/// its registration still gets its current run's pod unregistered at the end of the run; and a
/// record moved by a writer of ConfigMaps to a run without a pod, with `registered` naming the
/// real pod and a start time kept fresh, does not keep that pod: the sweep unregisters and
/// deletes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_key_of_another_run_does_not_keep_a_registration_or_a_pod() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (w, d) = (&w, &d);
    let running = |id: WorkloadIdentity| async move {
        let s = d.start(w.service(id, None)).await.unwrap();
        wait_state(d.as_ref(), id.tenant, s.id, |x| {
            *x == InstanceState::Running
        })
        .await;
        let pod = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(w, &pod).await, 200);
        (s.id, pod)
    };
    // A key of another run of the same instance, then the run ends (its pod gone).
    let id = identity();
    let (inst, pod) = running(id).await;
    w.change_record(inst, |r| {
        r["registered"] = serde_json::json!(ruum_runtime::kube::pod_name(inst, 7));
    })
    .await;
    w.fake.remove_pod(NS, &pod);
    match d.status(id.tenant, inst).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
    assert_unregistered(w, &pod).await;
    // A record moved to a run without a pod, still naming the real pod.
    let id = identity();
    let (inst, pod) = running(id).await;
    w.change_record(inst, |r| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
        r["run"] = serde_json::json!(5);
        r["state"] = serde_json::json!({ "state": "starting" });
        r["run_started_ms"] = serde_json::json!(now + 30_000);
    })
    .await;
    assert_eq!(
        d.status(id.tenant, inst).await.unwrap().state,
        InstanceState::Starting
    );
    d.sweep().await;
    assert!(w.fake.pod(NS, &pod).is_none(), "the real pod stayed");
    assert_unregistered(w, &pod).await;
}

/// Backlog I620-14: values that do not fit one ConfigMap once escaped and sealed are refused at
/// the start with a clear error, before anything is made; values of the same length that fit
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_too_large_for_its_config_map_is_refused_at_start() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let with_values = |c: char| {
        let mut spec = w.service(identity(), None);
        spec.env = (0..15)
            .map(|i| {
                EnvVar::secret(
                    format!("K{i}"),
                    SecretValue::new(c.to_string().repeat(16 * 1024)),
                )
            })
            .collect();
        spec
    };
    let creates = || {
        w.fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, verb, _)| verb == "create")
            .count()
    };
    let before = creates();
    // Control characters: six bytes each once escaped as JSON.
    let err = d.start(with_values('\u{1}')).await.unwrap_err();
    assert!(
        matches!(&err, RuntimeError::InvalidSpec { reason, .. } if reason.contains("ConfigMap")),
        "{err:?}"
    );
    assert_eq!(creates(), before, "a record or a pod was made");
    let s = d.start(with_values('a')).await.expect("values that fit");
    assert_eq!(
        wait_launched(&w, &ruum_runtime::kube::pod_name(s.id, 1)).await,
        200
    );
}

/// Backlog I620-14 and the Kimi re-check of I620-R: a rotation that would grow the seal past what
/// one ConfigMap holds is refused with the clear error, and the instance can still be stopped
/// (the plain writes after a seal keep their room).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rotation_past_the_config_map_is_refused_and_the_run_still_stops() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.service(id, None);
    // 120 KiB of control characters: about 960 KiB once escaped and sealed, within the cap.
    spec.env = (0..8)
        .map(|i| EnvVar::secret(format!("K{i}"), SecretValue::new("\u{1}".repeat(15 * 1024))))
        .collect();
    let s = d.start(spec).await.expect("start within the cap");
    let mut refused = None;
    for i in 0..15 {
        let token = format!("{i:02}{}", "t".repeat(16 * 1024 - 2));
        if let Err(e) = d
            .rotate_token(id.tenant, s.id, SecretValue::new(token))
            .await
        {
            refused = Some(e);
            break;
        }
    }
    let err = refused.expect("a rotation past the cap was taken");
    assert!(
        matches!(&err, RuntimeError::InvalidSpec { reason, .. } if reason.contains("ConfigMap")),
        "{err:?}"
    );
    d.stop(id.tenant, s.id).await.expect("the stop");
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::Stopped
    );
}

/// The driver's settings on staging (`charts/ruum` `templates/server.yaml` and
/// `crates/ruum-server` `wiring.rs`): the namespace, the runtime class and its overhead, the
/// egress proxy, the supervisor listener with TLS. The image digest is a placeholder (a dry run pulls
/// nothing).
fn staging_config() -> KubeConfig {
    let mut c = KubeConfig::new("https://kubernetes.default.svc", "ruum-apps", "gvisor");
    c.runtime_class_overhead = kube_fake::staging_runtime_class_overhead();
    c.supervisor_image = format!("ghcr.io/nemecec/ruum-supervisor@sha256:{}", "0".repeat(64));
    c.supervisor_address = "ruum-supervisor.ruum.svc.cluster.local".into();
    // TLS on the launch channel (backlog I620-2), as staging runs it; the pin in the sample comes
    // from this fixed sample key (staging's pin comes from its own record key).
    c.supervisor_tls = true;
    c.record_key = Some(RecordKey::new([0x5a; 32]));
    c.routes = BTreeMap::from([(
        Route::EgressProxy,
        SharedService {
            address: "ruum-egress.ruum.svc.cluster.local".into(),
            alias: "ruum-egress".into(),
            port: 3128,
        },
    )]);
    c
}

const SAMPLE_POD: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/staging/k8s/sandbox-sample-pod.json"
);
const SAMPLE_POD_STORED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/staging/k8s/sandbox-sample-pod.stored.json"
);

/// The sample pod that `ops/gvisor-check.sh` sends to the API server (a server-side dry run) is
/// the one this driver makes on staging (review of I6-20, required change 2). After a change of
/// the pod, the message holds the new file.
#[test]
fn the_staging_sample_pod_is_the_drivers() {
    let want = format!(
        "{}\n",
        serde_json::to_string_pretty(&ruum_runtime::kube::sample_pod(&staging_config())).unwrap()
    );
    let have = std::fs::read_to_string(SAMPLE_POD).unwrap_or_default();
    assert!(
        have == want,
        "deploy/staging/k8s/sandbox-sample-pod.json is not the driver's pod; the new file:\n--- sample pod ---\n{want}--- end ---"
    );
}

/// What the real API server stored for the sample pod (`ops/gvisor-check.sh` writes it; the
/// orchestrator commits it before the driver is turned on) passes the driver's read-back: every
/// default the API server and its admission plugins add is one the read-back knows. Without the
/// committed answer the gate is the live check (deploy/staging/README.md).
#[test]
fn the_api_servers_answer_to_the_sample_pod_passes_the_read_back() {
    let Ok(text) = std::fs::read_to_string(SAMPLE_POD_STORED) else {
        return;
    };
    let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        ruum_runtime::kube::check_stored_sample(&staging_config(), &stored),
        Ok(())
    );
}

// ------------------------------------------------------------------- SBX-2

/// Card SBX-2, finding S-1: the launch data bounds the largest file of the app by its disk limit,
/// and the values that pick what a program loads (`PATH`, `LD_*`) reach the app only through the
/// launch data: in the container's environment they would steer the readiness probe, which runs
/// beside the supervisor and so without its limits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_launch_bounds_files_and_the_probe_gets_no_loader_settings() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    let mut spec = w.service(id, None);
    spec.limits.disk_bytes = 48 << 20;
    for (k, v) in [
        ("LD_PRELOAD", "/app/evil.so"),
        ("LD_LIBRARY_PATH", "/app/lib"),
        ("PATH", "/app/bin:/bin"),
        ("KUBERNETES_SERVICE_HOST", "127.0.0.1"),
        ("KUBERNETES_SERVICE_PORT", "1"),
        ("MODE", "plain"),
    ] {
        spec.env.push(EnvVar::plain(k, v));
    }
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(spec).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    let answer = launch_when_ready(&d, &tok, ip).await.expect("the launch");
    let v: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(v["file_size_limit"], 48u64 << 20);
    let env: BTreeMap<String, String> =
        serde_json::from_value::<Vec<(String, String)>>(v["env"].clone())
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(
        env.get("LD_PRELOAD").map(String::as_str),
        Some("/app/evil.so")
    );
    assert_eq!(
        env.get("LD_LIBRARY_PATH").map(String::as_str),
        Some("/app/lib")
    );
    assert_eq!(env.get("PATH").map(String::as_str), Some("/app/bin:/bin"));
    // Card SBX-3: the supervisor tests the network policies with the kubelet's address of the
    // Kubernetes API, so an app's own values of it reach only the app.
    assert_eq!(
        env.get("KUBERNETES_SERVICE_HOST").map(String::as_str),
        Some("127.0.0.1")
    );
    assert_eq!(
        env.get("KUBERNETES_SERVICE_PORT").map(String::as_str),
        Some("1")
    );
    assert!(!env.contains_key("MODE"), "a plain value stays in the pod");
    let pod = w.fake.pod(NS, &pod_n).unwrap();
    let names: Vec<String> = pod["spec"]["containers"][0]["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(names.iter().any(|n| n == "MODE"), "{names:?}");
    assert!(
        !names.iter().any(|n| n == "PATH" || n.starts_with("LD_")),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.starts_with("KUBERNETES_")),
        "{names:?}"
    );
}

/// Card DATA-STG: a sandbox with the pooler route gets the pooler's address by name and its CA in the
/// launch answer; a sandbox without a database gets neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_app_with_a_database_gets_the_pooler_and_its_ca() {
    const CA: &str = "-----BEGIN CERTIFICATE-----\ntest\n-----END CERTIFICATE-----\n";
    let mut w = world(false).await;
    w.cfg.pooler_ca = Some(CA.into());
    let d = w.driver(Arc::new(MemoryUsage::new()));
    for routes in [
        vec![Route::EgressProxy],
        vec![Route::EgressProxy, Route::Pooler],
    ] {
        let bound = routes.contains(&Route::Pooler);
        let mut spec = w.service(identity(), None);
        spec.routes = routes;
        w.fake.skip_launch_once.store(true, Ordering::SeqCst);
        let s = d.start(spec).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        wait_pod_ip(&w, &pod_n).await;
        let (tok, ip) = w.pod_token(&pod_n);
        let answer = launch_when_ready(&d, &tok, ip).await.expect("the launch");
        let v: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(v["db_ca"].as_str(), bound.then_some(CA));
        let hosts = w.fake.pod(NS, &pod_n).unwrap()["spec"]["hostAliases"].to_string();
        assert_eq!(hosts.contains("ruum-pooler"), bound, "{hosts}");
    }
}

/// Kimi round 2 of SBX-2: an instance that a server of the release before made keeps `LD_*` and
/// `PATH` plain in its record. Its next run is as a new instance's: the pod does not have them (so
/// not its readiness probe), the launch data does. The run after that changes nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_moves_the_loader_settings_of_an_older_record_into_the_launch() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    let mut spec = w.service(id, Some(Duration::from_secs(1)));
    spec.env.push(EnvVar::plain("LD_PRELOAD", "/app/evil.so"));
    spec.env.push(EnvVar::plain("MODE", "plain"));
    let s = d.start(spec).await.unwrap();
    for run in [2, 3] {
        wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
        let plain = |w: &World| {
            let rec: serde_json::Value =
                serde_json::from_str(w.record(s.id)["data"]["record"].as_str().unwrap()).unwrap();
            rec["env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "LD_PRELOAD" && e["value"] == "/app/evil.so")
        };
        if run == 2 {
            d.make_loader_env_plain(s.id).await.unwrap();
            assert!(plain(&w), "the record is as the release before made it");
        }
        w.fake.skip_launch_once.store(true, Ordering::SeqCst);
        d.wake(id.tenant, s.id).await.unwrap();
        assert!(!plain(&w), "run {run}: the value stays plain in the record");
        let pod_n = ruum_runtime::kube::pod_name(s.id, run);
        wait_pod_ip(&w, &pod_n).await;
        let pod = w.fake.pod(NS, &pod_n).unwrap();
        let env = pod["spec"]["containers"][0]["env"].as_array().unwrap();
        assert!(env.iter().any(|e| e["name"] == "MODE"));
        assert!(!env.iter().any(|e| e["name"] == "LD_PRELOAD"), "{env:?}");
        let (tok, ip) = w.pod_token(&pod_n);
        let answer = launch_when_ready(&d, &tok, ip).await.expect("the launch");
        let v: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        let given: Vec<_> = v["env"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e[0] == "LD_PRELOAD")
            .collect();
        assert_eq!(given.len(), 1, "run {run}: {given:?}");
        assert_eq!(given[0][1], "/app/evil.so");
    }
}

// ------------------------------------------------------------------- SANDBOX-2

/// The time `secs` from now, as the API server writes times.
fn rfc3339_in(secs: i64) -> String {
    (time::OffsetDateTime::now_utc() + time::Duration::seconds(secs))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

/// The settings of the next release: another supervisor image (every release has one), and other
/// values of the settings that the pod is made from.
fn next_release(cfg: &KubeConfig) -> KubeConfig {
    let mut c = cfg.clone();
    c.supervisor_image = format!(
        "registry.test:5000/ruum-supervisor@sha256:{}",
        "6".repeat(64)
    );
    c.stop_timeout = Duration::from_secs(2);
    if let Some(s) = c.routes.get_mut(&Route::EgressProxy) {
        s.address = "127.0.0.99".into();
        s.port = 3129;
    }
    c
}

/// RUNTIME-1: a pod is held to what the driver sent when it made it (in the seal), not to the
/// settings of the process that answers. After a release a running sandbox still gets new
/// tokens, and during the rollout a pod of one release takes its launch from a replica of the
/// other, in both directions. A pod that somebody changed is refused, also when the change is
/// exactly what the new release would make.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_of_another_release_is_held_to_the_pod_it_was_made_as() {
    let w = world(false).await;
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let old = w.driver_with(w.cfg.clone(), shared.clone());
    let (clock, tokens) = run_tokens(&old);
    let id = identity();
    let s = old.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let new = w.driver_with(next_release(&w.cfg), shared.clone());
    share_run_tokens(&new, &clock, &tokens);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok).expect("the supervisor's token key");
    let launched = token_of(&old.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    // The process that followed the run is gone; past two renewal intervals another renews.
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    let renewed = token_of(
        &new.supervisor_token(&tok, ip, Some(&key))
            .await
            .expect("a token after the release"),
    );
    assert_ne!(renewed, launched);
    // The rollout: each release launches a pod of the other.
    for (maker, other) in [(&old, &new), (&new, &old)] {
        w.fake.skip_launch_once.store(true, Ordering::SeqCst);
        let s = maker.start(w.service(identity(), None)).await.unwrap();
        let pod = ruum_runtime::kube::pod_name(s.id, 1);
        wait_pod_ip(&w, &pod).await;
        let (tok, ip) = w.pod_token(&pod);
        assert!(
            launch_when_ready(other, &tok, ip).await.is_ok(),
            "a launch at a replica of the other release"
        );
    }
    // The pod changed into what the new release would send: not what the seal names.
    let image = next_release(&w.cfg).supervisor_image;
    w.fake.edit_pod(NS, &pod_n, |p| {
        p["spec"]["initContainers"][0]["image"] = serde_json::json!(image);
    });
    for d in [&old, &new] {
        assert_eq!(
            d.supervisor_token(&tok, ip, Some(&key)).await.unwrap_err(),
            LaunchRefusal::Forbidden,
            "a changed pod"
        );
    }
}

/// Card APP-KEYS (backlog P-97): the launch answer and every token answer carry the public
/// app-token key set of now, so a rotated key reaches a run that lives, at every replica; a
/// driver without the keys names none; and the pod itself does not promise the file (the
/// supervisor sets the variable once the file is there).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_gets_the_app_token_keys_and_their_rotation() {
    use ruum_core::apps::workload_tokens::Ed25519Key;
    use ruum_core::runtime::AppKeys;
    use ruum_supervisor::protocol::{Launch, TokenAnswer};
    let w = world(false).await;
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let d = w.driver_with(w.cfg.clone(), shared.clone());
    let (old, new) = (Ed25519Key::generate(), Ed25519Key::generate());
    let keys = Arc::new(AppKeys::new("https://ruum.test", &[old.jwks()]).unwrap());
    assert!(d.set_app_keys(keys.clone()));
    assert!(!d.set_app_keys(keys.clone()), "once per driver");
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(identity(), None)).await.unwrap();
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod).await;
    let (tok, ip) = w.pod_token(&pod);
    let raw = launch_when_ready(&d, &tok, ip).await.expect("the launch");
    let launch: Launch = serde_json::from_slice(&raw).unwrap();
    assert_eq!(launch.app_jwks.as_deref(), Some(&*keys.text()));
    assert!(launch.app_jwks.as_ref().unwrap().contains(&old.kid));
    assert!(
        !launch.values().contains(&keys.text().to_string()),
        "a public set is no value to redact"
    );
    let key = launch.token_key.clone();
    keys.set(&[new.jwks(), old.jwks()]).unwrap();
    let ask = async |d: &KubeDriver| {
        let raw = d.supervisor_token(&tok, ip, key.as_deref()).await.unwrap();
        serde_json::from_slice::<TokenAnswer>(&raw)
            .unwrap()
            .app_jwks
    };
    let now = ask(&d).await.expect("the keys of now");
    assert_eq!(now, *keys.text());
    assert!(now.contains(&new.kid));
    let bare = w.driver_with(w.cfg.clone(), shared.clone());
    assert_eq!(ask(&bare).await, None);
    let sample = ruum_runtime::kube::sample_pod(&w.cfg).to_string();
    assert!(!sample.contains("APP_JWKS"));
}

/// Card APP-ENV: the launch answer says which visitor token the run accepts (its issuer, audience and
/// environment), for the live app and a preview, not as a value to redact. An instance that was
/// started without them (by the release before) gets them at its wake.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_names_the_visitor_tokens_the_run_accepts() {
    use ruum_core::runtime::AppKeys;
    use ruum_supervisor::protocol::Launch;
    let w = world(false).await;
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let launch = async |d: &KubeDriver, id, run| {
        let pod = ruum_runtime::kube::pod_name(id, run);
        wait_pod_ip(&w, &pod).await;
        let (tok, ip) = w.pod_token(&pod);
        let raw = launch_when_ready(d, &tok, ip).await.expect("the launch");
        serde_json::from_slice::<Launch>(&raw).unwrap()
    };
    let want = |id: &WorkloadIdentity| {
        let (aud, env) = match id.environment {
            Environment::Live => (format!("app:{}", id.app.0), "live"),
            Environment::Preview => (
                format!("app:{}/preview/{}", id.app.0, id.deployment),
                "preview",
            ),
        };
        vec![
            ("RUUM_ISSUER".to_owned(), "https://ruum.test".to_owned()),
            ("RUUM_AUDIENCE".to_owned(), aud),
            ("RUUM_ENV".to_owned(), env.to_owned()),
        ]
    };
    let new_release = || {
        let key = ruum_core::apps::workload_tokens::Ed25519Key::generate();
        let d = w.driver_with(w.cfg.clone(), shared.clone());
        let keys = AppKeys::new("https://ruum.test/", &[key.jwks()]).unwrap();
        assert!(d.set_app_keys(Arc::new(keys)));
        d
    };

    // The release before: no names in the launch.
    let old = w.driver(Arc::new(MemoryUsage::new()));
    let id = identity();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let spec = w.service(id, Some(Duration::from_secs(1)));
    let s = old.start(spec).await.unwrap();
    assert!(launch(&old, s.id, 1).await.visitor_env.is_empty());
    wait_state(&old, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    drop(old);
    let d = new_release();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    d.wake(id.tenant, s.id).await.unwrap();
    let woken = launch(&d, s.id, 2).await;
    assert_eq!(woken.visitor_env, want(&id));
    assert!(!woken.values().iter().any(|v| v == "live"));

    let preview = WorkloadIdentity {
        environment: Environment::Preview,
        ..id
    };
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(preview, None)).await.unwrap();
    assert_eq!(launch(&d, s.id, 1).await.visitor_env, want(&preview));
}

/// RUNTIME-3: the caller of a launch goes away while the record write waits, and the write then
/// surely fails. The launch still ends its work and gives its claim back, so the supervisor's
/// next ask gets the launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_whose_caller_went_away_gives_its_claim_back() {
    let w = world(false).await;
    let d = w.quiet_driver();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    *w.fake.hold_config_map_put_once.lock().unwrap() = Some(503);
    let caller = {
        let (d, tok) = (d.clone(), tok.clone());
        tokio::spawn(async move { launch_when_ready(&d, &tok, ip).await })
    };
    tokio::time::timeout(Duration::from_secs(10), w.fake.put_held.notified())
        .await
        .expect("the launch did not write the record");
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    w.fake.put_release.notify_one();
    // The launch without a caller ends its work.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        launch_when_ready(&d, &tok, ip).await.is_ok(),
        "the claim of a launch without a caller was kept"
    );
}

/// A ledger whose claims never answer (a database that hangs).
#[derive(Default)]
struct HangingClaims {
    marks: ruum_runtime::kube::ledger::MemoryLedger,
    claims: AtomicUsize,
    released: AtomicBool,
}

#[async_trait]
impl ruum_runtime::kube::ledger::SealLedger for HangingClaims {
    async fn observe(
        &self,
        r: &ruum_runtime::kube::ledger::RecordRef,
        generation: u64,
    ) -> Result<bool, RuntimeError> {
        self.marks.observe(r, generation).await
    }
    async fn claim_launch(
        &self,
        _: &ruum_runtime::kube::ledger::RecordRef,
        _: &str,
    ) -> Result<bool, RuntimeError> {
        self.claims.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
    async fn claim_age(
        &self,
        _: &ruum_runtime::kube::ledger::RecordRef,
        _: &str,
    ) -> Result<Option<Duration>, RuntimeError> {
        Ok(None)
    }
    async fn release(
        &self,
        _: &ruum_runtime::kube::ledger::RecordRef,
        _: &str,
    ) -> Result<(), RuntimeError> {
        self.released.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn forget(&self, r: &ruum_runtime::kube::ledger::RecordRef) -> Result<(), RuntimeError> {
        self.marks.forget(r).await
    }
}

/// RUNTIME-3 (Kimi review of SANDBOX-2, finding 3): a ledger that hangs does not hold a launch
/// for ever, and a claim whose answer is not known is not released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ledger_that_hangs_does_not_hold_a_launch() {
    let w = world(false).await;
    let ledger = Arc::new(HangingClaims::default());
    let d = w.driver_with(w.cfg.clone(), ledger.clone());
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    let within = ruum_runtime::kube::LAUNCH_CLAIM_WITHIN + Duration::from_secs(5);
    let answer = tokio::time::timeout(within, d.supervisor_launch(&tok, ip))
        .await
        .expect("the launch hangs with its ledger");
    assert_eq!(answer.unwrap_err(), LaunchRefusal::NotReady);
    assert!(
        !ledger.released.load(Ordering::SeqCst),
        "a claim that is not known was released: it can be another request's"
    );
}

/// Independent Kimi review of SANDBOX-2, finding 1: launches that hang (here at the ledger) stay
/// within their tenant's share of the places, so another tenant's launch still gets one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_tenants_slow_launches_leave_places_for_the_others() {
    let mut w = world(false).await;
    w.cfg.launches_at_once = 2;
    w.cfg.tenant_launches_at_once = 1;
    w.cfg.unknown_launches_at_once = 1;
    let ledger = Arc::new(HangingClaims::default());
    let d = w.driver_with(w.cfg.clone(), ledger.clone());
    let a = identity();
    let a2 = WorkloadIdentity {
        tenant: a.tenant,
        ..identity()
    };
    let mut pods = Vec::new();
    for id in [a, a2, identity()] {
        w.fake.skip_launch_once.store(true, Ordering::SeqCst);
        let s = d.start(w.service(id, None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        wait_pod_ip(&w, &pod_n).await;
        pods.push(w.pod_token(&pod_n));
    }
    let hang = |n: usize| {
        let (d, (tok, ip)) = (d.clone(), pods[n].clone());
        tokio::spawn(async move { launch_when_ready(&d, &tok, ip).await })
    };
    let claims = |n: usize| {
        let ledger = ledger.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while ledger.claims.load(Ordering::SeqCst) < n {
                assert!(Instant::now() < deadline, "launch {n} did not get a place");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    let first = hang(0);
    claims(1).await;
    // The same tenant again: its share is taken.
    let (tok, ip) = &pods[1];
    let again = tokio::time::timeout(Duration::from_secs(5), launch_when_ready(&d, tok, *ip))
        .await
        .expect("a launch past its tenant's share went on");
    assert_eq!(again.unwrap_err(), LaunchRefusal::TooMany);
    // Another tenant has a place.
    let other = hang(2);
    claims(2).await;
    first.abort();
    other.abort();
}

/// A ledger whose releases wait until the test lets them go (a slow database).
#[derive(Default)]
struct SlowReleases {
    inner: ruum_runtime::kube::ledger::MemoryLedger,
    entered: tokio::sync::Notify,
    go: tokio::sync::Notify,
    /// Every claim looks this much older.
    older: Mutex<Duration>,
}

#[async_trait]
impl ruum_runtime::kube::ledger::SealLedger for SlowReleases {
    async fn observe(
        &self,
        r: &ruum_runtime::kube::ledger::RecordRef,
        generation: u64,
    ) -> Result<bool, RuntimeError> {
        self.inner.observe(r, generation).await
    }
    async fn claim_launch(
        &self,
        r: &ruum_runtime::kube::ledger::RecordRef,
        pod_uid: &str,
    ) -> Result<bool, RuntimeError> {
        self.inner.claim_launch(r, pod_uid).await
    }
    async fn claim_age(
        &self,
        r: &ruum_runtime::kube::ledger::RecordRef,
        pod_uid: &str,
    ) -> Result<Option<Duration>, RuntimeError> {
        let older = *self.older.lock().unwrap();
        Ok(self.inner.claim_age(r, pod_uid).await?.map(|a| a + older))
    }
    async fn release(
        &self,
        r: &ruum_runtime::kube::ledger::RecordRef,
        pod_uid: &str,
    ) -> Result<(), RuntimeError> {
        self.entered.notify_one();
        self.go.notified().await;
        self.inner.release(r, pod_uid).await
    }
    async fn forget(&self, r: &ruum_runtime::kube::ledger::RecordRef) -> Result<(), RuntimeError> {
        self.inner.forget(r).await
    }
}

/// Independent Kimi review of SANDBOX-2, finding 3: a launch whose write surely failed gives its
/// claim back slowly, and the supervisor asks again meanwhile, at another replica. It is told to
/// ask again (`503`), not refused for ever, and gets the launch after the release. A claim that is
/// too old to be in work is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_while_a_claim_is_given_back_is_told_to_ask_again() {
    let w = world(false).await;
    let ledger = Arc::new(SlowReleases::default());
    let one = w.driver_with(w.cfg.clone(), ledger.clone());
    let two = w.driver_with(w.cfg.clone(), ledger.clone());
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = one.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    // The first seal is written; from here the next sealed write is the launch's.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !w.record(s.id)["data"]["record"]
        .as_str()
        .is_some_and(|t| t.contains("\"sealed\":\"v1."))
    {
        assert!(Instant::now() < deadline, "the run was not sealed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    *w.fake.fail_config_map_put_once.lock().unwrap() = Some(503);
    let first = {
        let (d, tok) = (one.clone(), tok.clone());
        tokio::spawn(async move { launch_when_ready(&d, &tok, ip).await })
    };
    tokio::time::timeout(Duration::from_secs(10), ledger.entered.notified())
        .await
        .expect("no claim was given back");
    first.abort();
    for d in [&two, &one] {
        assert_eq!(
            d.supervisor_launch(&tok, ip).await.unwrap_err(),
            LaunchRefusal::NotReady,
            "a retry while the claim is given back"
        );
    }
    // 18 s for the write and twice 5 s for the clean-ups (cards SANDBOX-2 and EGRESS-1): a claim of
    // 24 s can still be given back (Kimi's re-check of run 44).
    *ledger.older.lock().unwrap() = Duration::from_secs(24);
    assert_eq!(
        two.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::NotReady,
        "a claim whose clean-ups can still be in work"
    );
    // Too old to be in work: final.
    *ledger.older.lock().unwrap() = Duration::from_secs(60);
    assert_eq!(
        two.supervisor_launch(&tok, ip).await.unwrap_err(),
        LaunchRefusal::Forbidden,
        "an old claim"
    );
    *ledger.older.lock().unwrap() = Duration::ZERO;
    ledger.go.notify_one();
    assert!(
        launch_when_ready(&two, &tok, ip).await.is_ok(),
        "the launch after the release"
    );
}

/// Independent Kimi review of SANDBOX-2, finding 5: the sweep finds pods by the extra labels of its
/// process. A pod made with other ones gets no new token, as before the seal held the pod: it
/// would run on, and nothing would end it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pod_with_other_extra_labels_gets_no_token() {
    let w = world(false).await;
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let old = w.driver_with(w.cfg.clone(), shared.clone());
    let s = old.start(w.service(identity(), None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let mut cfg = w.cfg.clone();
    cfg.extra_labels = BTreeMap::from([("ruum.test".into(), "other".into())]);
    let new = w.driver_with(cfg, shared);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok).expect("the supervisor's token key");
    assert!(old.supervisor_token(&tok, ip, Some(&key)).await.is_ok());
    assert_eq!(
        new.supervisor_token(&tok, ip, Some(&key))
            .await
            .unwrap_err(),
        LaunchRefusal::Forbidden
    );
}

/// Independent Kimi review of SANDBOX-2, finding 6: the copy of the pod in the seal repeats the
/// plain environment. An instance whose record fits its ConfigMap only without the copy (it
/// started before this card) still starts, launches, sleeps and wakes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_without_room_for_the_copy_of_its_pod_still_starts_and_wakes() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.service(id, Some(Duration::from_secs(1)));
    // 480 KiB of plain values: in the record once, and in the copy (a third larger as base64).
    spec.env = (0..30)
        .map(|i| EnvVar::plain(format!("P{i}"), "p".repeat(16 * 1024)))
        .collect();
    let s = d.start(spec).await.expect("a start without the copy");
    assert_eq!(
        wait_launched(&w, &ruum_runtime::kube::pod_name(s.id, 1)).await,
        200
    );
    wait_running(&d, id.tenant, s.id).await;
    wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    d.wake(id.tenant, s.id).await.expect("the wake");
    assert_eq!(
        wait_launched(&w, &ruum_runtime::kube::pod_name(s.id, 2)).await,
        200
    );
}

/// RUNTIME-2: a pod that ended before it took its launch data never ran the app: the platform
/// ended the run (`killed`), whatever the exit code. The same code of a launched pod is the
/// app's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exit_before_the_launch_is_not_the_apps() {
    let w = world(false).await;
    let d = w.quiet_driver();
    for (launched, oom) in [(false, false), (true, false), (false, true), (true, true)] {
        w.fake.skip_launch_once.store(!launched, Ordering::SeqCst);
        let id = identity();
        let s = d.start(w.service(id, None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        wait_pod_ip(&w, &pod_n).await;
        if launched {
            assert_eq!(wait_launched(&w, &pod_n).await, 200);
        }
        w.fake.edit_pod_status(NS, &pod_n, |st| {
            st["phase"] = serde_json::json!("Failed");
            st["containerStatuses"] = serde_json::json!([{ "name": "app", "ready": false,
                "state": { "terminated": { "exitCode": if oom { 137 } else { 125 },
                    "reason": if oom { "OOMKilled" } else { "Error" } } } }]);
        });
        match d.status(id.tenant, s.id).await.unwrap().state {
            InstanceState::Exited(e) if launched && oom => {
                assert_eq!(e.reason, ExitReason::OutOfMemory);
            }
            InstanceState::Exited(e) if launched => {
                assert_eq!((e.reason, e.code), (ExitReason::Completed, Some(125)));
            }
            InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
            other => panic!("the state is {}", other.name()),
        }
    }
}

/// RUNTIME-2: a node drain deletes the pod of a running service. Its app ends on the `SIGTERM`
/// with a code of its own, which the pod shows before it goes: the platform ended the run, so no
/// automatic rollback counts a crash.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exit_of_a_pod_being_deleted_is_not_the_apps() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    w.fake.edit_pod(NS, &pod_n, |p| {
        p["metadata"]["deletionTimestamp"] = serde_json::json!(rfc3339_in(10));
        p["status"]["phase"] = serde_json::json!("Failed");
        p["status"]["containerStatuses"] = serde_json::json!([{ "name": "app", "ready": false,
            "state": { "terminated": { "exitCode": 143, "reason": "Error" } } }]);
    });
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
}

/// Independent Kimi review of SANDBOX-2, finding 2: an app that crashed before the delete of its
/// pod came is a crash, also when nobody looked in between; an end after the delete, or in the
/// same second, is the platform's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_before_the_delete_of_its_pod_stays_a_crash() {
    let w = world(false).await;
    let d = w.quiet_driver();
    // The delete came 20 s ago, with 30 s of grace.
    let gone = time::OffsetDateTime::now_utc().unix_timestamp() + 10;
    let at = |t: i64| {
        time::OffsetDateTime::from_unix_timestamp(t)
            .unwrap()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    };
    for (after_the_delete, want) in [
        (-5, ExitReason::Completed),
        (0, ExitReason::Killed),
        (3, ExitReason::Killed),
    ] {
        let id = identity();
        let s = d.start(w.service(id, None)).await.unwrap();
        let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod_n).await, 200);
        w.fake.edit_pod(NS, &pod_n, |p| {
            p["metadata"]["deletionTimestamp"] = serde_json::json!(at(gone));
            p["metadata"]["deletionGracePeriodSeconds"] = serde_json::json!(30);
            p["status"]["phase"] = serde_json::json!("Failed");
            p["status"]["containerStatuses"] = serde_json::json!([{ "name": "app", "ready": false,
                "state": { "terminated": { "exitCode": 1, "reason": "Error",
                    "finishedAt": at(gone - 30 + after_the_delete) } } }]);
        });
        match d.status(id.tenant, s.id).await.unwrap().state {
            InstanceState::Exited(e) => assert_eq!(e.reason, want, "{after_the_delete} s"),
            other => panic!("the state is {}", other.name()),
        }
    }
}

/// RUNTIME-2: the pod of a node that does not answer stays in the API, being deleted. A minute
/// after it should have gone its run ends as killed, its egress registration first, so that
/// another instance can serve; before that time the run stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pod_that_does_not_go_ends_its_run() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    wait_state(d.as_ref(), id.tenant, s.id, |x| {
        *x == InstanceState::Running
    })
    .await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    // An instance can read as running a moment before its supervisor asks for the launch. A pod
    // that is deleted in that moment gets no launch and ends at once, rightly; this test is about
    // a pod whose app runs.
    assert_eq!(wait_launched(&w, &pod).await, 200);
    let deleted = |at: String| {
        move |p: &mut serde_json::Value| {
            p["metadata"]["deletionTimestamp"] = serde_json::json!(at);
        }
    };
    w.fake.edit_pod(NS, &pod, deleted(rfc3339_in(-20)));
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::Running,
        "within the margin"
    );
    assert_eq!(d.upstream(s.id), None, "no address of a pod being deleted");
    w.fake.edit_pod(NS, &pod, deleted(rfc3339_in(-90)));
    match d.status(id.tenant, s.id).await.unwrap().state {
        InstanceState::Exited(e) => assert_eq!(e.reason, ExitReason::Killed),
        other => panic!("the state is {}", other.name()),
    }
    assert_unregistered(&w, &pod).await;
}

/// RUNTIME-2: a wake whose pod surely was not made (a shared service does not resolve for a
/// moment) changes nothing: the instance stays scaled to zero and the next wake runs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_that_makes_no_pod_leaves_the_instance_asleep() {
    let w = world(false).await;
    let shared: Arc<dyn ruum_runtime::kube::ledger::SealLedger> =
        Arc::new(ruum_runtime::kube::ledger::MemoryLedger::new());
    let mut broken = w.cfg.clone();
    if let Some(s) = broken.routes.get_mut(&Route::EgressProxy) {
        // Never resolves (RFC 6761).
        s.address = "ruum-egress.invalid".into();
    }
    let b = w.driver_with(broken, shared.clone());
    let d = w.driver_with(w.cfg.clone(), shared);
    let id = identity();
    let s = d
        .start(w.service(id, Some(Duration::from_secs(1))))
        .await
        .unwrap();
    wait_running(&d, id.tenant, s.id).await;
    wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
    let err = b.wake(id.tenant, s.id).await.unwrap_err();
    assert_eq!(err.code(), "runtime_unavailable", "{err}");
    assert_eq!(
        d.status(id.tenant, s.id).await.unwrap().state,
        InstanceState::ScaledToZero
    );
    d.wake(id.tenant, s.id).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
}

/// RUNTIME-4: the log follower of a pod that waits long asks less and less often.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_log_follower_of_a_waiting_pod_asks_less_and_less() {
    let w = world(false).await;
    let d = w.quiet_driver();
    w.fake.log_never_ready.store(true, Ordering::SeqCst);
    d.start(w.service(identity(), None)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let asked = w
        .fake
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, _, r)| r == "pods/log")
        .count();
    // At 0, 0.1, 0.3, 0.7, 1.5 and 3.1 s; a fixed pause of 100 ms asks about 30 times.
    assert!((2..=6).contains(&asked), "{asked} log requests in 3 s");
}

/// Backlog T-106: the API server answers `404` to the first log requests of a pod that exists. The
/// follower asks again, and the line of the run still arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_that_is_not_found_at_first_is_still_followed() {
    let w = world(false).await;
    let d = w.quiet_driver();
    w.fake.log_gone.store(2, Ordering::SeqCst);
    let id = identity();
    let s = d
        .start(w.spec(id, &[Step::Print("boot".into()), Step::Serve]))
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = d.logs(id.tenant, s.id, None, 100).await.unwrap();
        if lines.iter().any(|l| l.text.contains("boot")) {
            break;
        }
        assert!(Instant::now() < deadline, "the line never came: {lines:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(w.fake.log_gone_answers.load(Ordering::SeqCst), 2);
}

// ------------------------------------------------------------------- RT-TOKEN

/// The token source of the tests on `d`, with a clock the test moves (milliseconds since the
/// Unix epoch, starting at a fixed time); the driver's token ages read the same clock.
fn run_tokens(
    d: &KubeDriver,
) -> (
    Arc<std::sync::atomic::AtomicI64>,
    Arc<ruum_core::runtime::run_tokens::TestRunTokens>,
) {
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(1_800_000_000_000));
    let tokens = Arc::new(ruum_core::runtime::run_tokens::TestRunTokens::new(
        clock.clone(),
    ));
    assert!(d.set_run_tokens(tokens.clone()));
    assert!(!d.set_run_tokens(tokens.clone()), "set once");
    let c = clock.clone();
    d.set_token_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    (clock, tokens)
}

fn token_of(answer: &[u8]) -> String {
    let v: serde_json::Value = serde_json::from_slice(answer).unwrap();
    v["token"].as_str().expect("a token").to_owned()
}

const LIFETIME_MS: i64 = 15 * 60 * 1000;

/// Card RT-TOKEN (backlog T-277, found on staging): a run that starts long after its instance
/// was made (a wake 16 minutes later) gets a token made at its launch, not the token stored
/// with the instance, and the launch redacts the tokens it replaced. The first run's launch
/// gets a fresh token too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_woken_long_after_the_start_gets_a_fresh_token() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let (clock, tokens) = run_tokens(&d);
    let id = identity();
    let spec = w.service(id, Some(Duration::from_secs(1)));
    let stored = spec.workload_token.expose().to_owned();
    let s = d.start(spec).await.unwrap();
    assert_eq!(
        wait_launched(&w, &ruum_runtime::kube::pod_name(s.id, 1)).await,
        200
    );
    let first = tokens.minted();
    assert_eq!(
        first.len(),
        1,
        "the first launch takes a token of the source"
    );
    let st = wait_state(&d, id.tenant, s.id, |x| {
        matches!(x, InstanceState::ScaledToZero | InstanceState::Exited(_))
    })
    .await;
    assert_eq!(st, InstanceState::ScaledToZero);
    // 16 minutes later: every token made so far has expired.
    let now = clock.fetch_add(16 * 60 * 1000, Ordering::SeqCst) + 16 * 60 * 1000;
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    d.wake(id.tenant, s.id).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 2);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    let answer = launch_when_ready(&d, &tok, ip).await.expect("the launch");
    let token = token_of(&answer);
    let minted = tokens.minted();
    assert_eq!(minted.len(), 2, "one fresh token per run");
    assert_eq!(token, minted[1]);
    assert_ne!(token, stored);
    assert_eq!(
        ruum_core::runtime::run_tokens::TestRunTokens::made_ms(&token),
        Some(now),
        "the woken run's token is made at its launch"
    );
    let v: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    let redact: Vec<String> = serde_json::from_value(v["redact"].clone()).unwrap();
    assert!(
        redact.contains(&stored) && redact.contains(&first[0]),
        "the replaced tokens are redacted"
    );
    // The seal holds it: the run's token request answers the same token (not due).
    let again = d
        .supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
        .await
        .expect("the token");
    assert_eq!(token_of(&again), token);
    assert_eq!(tokens.minted().len(), 2);
    d.stop(id.tenant, s.id).await.unwrap();
}

/// Card RT-TOKEN: a sandbox older than the token's life keeps a valid token. The supervisor
/// asks every 30 s (here at the asks around each renewal over 20 minutes of the test clock);
/// each answer is valid at that time, and the token changes only when it is due (every 5
/// minutes).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_older_than_the_token_life_keeps_a_valid_token() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (clock, tokens) = run_tokens(&d);
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let (tok, ip) = w.pod_token(&pod_n);
    let start = clock.load(Ordering::SeqCst);
    let mut distinct: Vec<String> = Vec::new();
    // The steps around each renewal (the listener allows 30 requests per address in 10 s).
    for step in [0i64, 1, 9, 10, 11, 19, 20, 21, 29, 30, 31, 39, 40] {
        let now = start + step * 30_000;
        clock.store(now, Ordering::SeqCst);
        let answer = d
            .supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .expect("the token");
        let token = token_of(&answer);
        let made = ruum_core::runtime::run_tokens::TestRunTokens::made_ms(&token)
            .expect("a token of the source");
        assert!(
            now - made < LIFETIME_MS && made <= now,
            "at {} s the token was made at {} s",
            (now - start) / 1000,
            (made - start) / 1000
        );
        if distinct.last() != Some(&token) {
            distinct.push(token);
        }
    }
    // The launch's token and a renewal at 5, 10, 15 and 20 minutes.
    assert_eq!(distinct.len(), 5, "{distinct:?}");
    assert_eq!(tokens.minted(), distinct);
    d.stop(id.tenant, s.id).await.unwrap();
}

/// Card RT-TOKEN, the bound: a run of a deployment that no longer serves gets no new token (it
/// keeps the old one until it expires), a failing source answers the sealed token, and a
/// stopped run gets no token at all. After a failed or empty ask, the requests of the next 30 s
/// answer the sealed token without asking the source (review of RT-TOKEN, required change 2:
/// the supervisor and the app could otherwise turn every request into store reads).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_run_or_a_retired_deployment_gets_no_new_token() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (clock, tokens) = run_tokens(&d);
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok);
    assert!(key.is_some(), "the launch gave the supervisor a token key");
    let ask = || async { d.supervisor_token(&tok, ip, key.as_deref()).await };
    let asked = || tokens.asked.load(Ordering::SeqCst);
    let launched = token_of(&ask().await.unwrap());
    assert_eq!(tokens.minted(), vec![launched.clone()]);
    // Due, but the source fails: the sealed token.
    clock.fetch_add(6 * 60 * 1000, Ordering::SeqCst);
    tokens.failing.store(true, Ordering::SeqCst);
    let n = asked();
    assert_eq!(token_of(&ask().await.unwrap()), launched);
    assert_eq!(asked(), n + 1);
    tokens.failing.store(false, Ordering::SeqCst);
    // Within 30 s: no new ask of the source.
    clock.fetch_add(29 * 1000, Ordering::SeqCst);
    assert_eq!(token_of(&ask().await.unwrap()), launched);
    assert_eq!(asked(), n + 1, "the source was asked again within 30 s");
    // Due, but the deployment no longer serves: no new token, and again no ask for 30 s.
    clock.fetch_add(2 * 1000, Ordering::SeqCst);
    tokens.serving.store(false, Ordering::SeqCst);
    assert_eq!(token_of(&ask().await.unwrap()), launched);
    assert_eq!(asked(), n + 2);
    for _ in 0..3 {
        assert_eq!(token_of(&ask().await.unwrap()), launched);
    }
    clock.fetch_add(29 * 1000, Ordering::SeqCst);
    assert_eq!(token_of(&ask().await.unwrap()), launched);
    assert_eq!(
        asked(),
        n + 2,
        "a retired deployment's run asked the source within 30 s"
    );
    assert_eq!(tokens.minted().len(), 1);
    // Serving again, 30 s later: renewed.
    clock.fetch_add(2 * 1000, Ordering::SeqCst);
    tokens.serving.store(true, Ordering::SeqCst);
    let renewed = token_of(&ask().await.unwrap());
    assert_ne!(renewed, launched);
    assert_eq!(tokens.minted().len(), 2);
    // Stopped: its pod asks no more, and is refused.
    d.stop(id.tenant, s.id).await.unwrap();
    clock.fetch_add(6 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(ask().await.unwrap_err(), LaunchRefusal::Forbidden);
    assert_eq!(tokens.minted().len(), 2, "a stopped run renews nothing");
}

/// Independent Kimi review of RT-TOKEN, finding 1: the app can present its pod's projected
/// token too, but a token request without the run's token key (only the supervisor holds it)
/// gets nothing, so it can never fetch a new token before its supervisor redacts it. A wrong
/// key is refused the same way, and the app's request does not renew either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_request_without_the_supervisors_key_is_refused() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (clock, tokens) = run_tokens(&d);
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok).expect("the supervisor's token key");
    let launched = token_of(&d.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    clock.fetch_add(6 * 60 * 1000, Ordering::SeqCst);
    let wrong = "0".repeat(64);
    for bad in [
        None,
        Some(wrong.as_str()),
        Some("not-a-key"),
        Some(&key[..63]),
    ] {
        assert_eq!(
            d.supervisor_token(&tok, ip, bad).await.unwrap_err(),
            LaunchRefusal::Forbidden,
            "a token request without the run's key"
        );
    }
    assert_eq!(tokens.minted(), vec![launched.clone()], "the app renewed");
    let renewed = token_of(&d.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    assert_ne!(renewed, launched);
    let raw = w.fake.raw_log(NS, &pod_n);
    assert!(!raw.contains(&key), "the key reached the pod's log");
    d.stop(id.tenant, s.id).await.unwrap();
}

/// Independent Kimi review of RT-TOKEN, finding 5: a request that waited for the rotation lock
/// while another process renewed, and then finds the run stopped, gets `403`, not the
/// winner's new token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_waited_gets_no_token_of_a_stopped_run() {
    let w = world(false).await;
    let a = w.quiet_driver();
    let (clock, tokens) = run_tokens(&a);
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let b = w.quiet_driver();
    share_run_tokens(&b, &clock, &tokens);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok).expect("the supervisor's token key");
    let launched = token_of(&a.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    // Two intervals old: the other process may renew too.
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    let waits = a.renewal_lock_waits();
    // The first request on the follower holds the rotation lock (its source waits) ...
    tokens.hold_next.store(true, Ordering::SeqCst);
    let first = {
        let (a, tok, key) = (a.clone(), tok.clone(), key.clone());
        tokio::spawn(async move { a.supervisor_token(&tok, ip, Some(&key)).await })
    };
    while tokens.asked.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // ... the second passed every check and waits for the lock ...
    let second = {
        let (a, tok, key) = (a.clone(), tok.clone(), key.clone());
        tokio::spawn(async move { a.supervisor_token(&tok, ip, Some(&key)).await })
    };
    while a.renewal_lock_waits() < waits + 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // ... another process renews (the winner), then the run is stopped.
    let winner = token_of(&b.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    assert_ne!(winner, launched);
    a.stop(id.tenant, s.id).await.unwrap();
    tokens.release.notify_one();
    assert_eq!(
        second.await.unwrap().unwrap_err(),
        LaunchRefusal::Forbidden,
        "the waiting request of a stopped run"
    );
    if let Ok(answer) = first.await.unwrap() {
        assert_eq!(token_of(&answer), launched, "the first request's token");
    }
}

/// Review of RT-TOKEN, required change 2, and the independent Kimi re-check, findings 3 and 4:
/// the 30 s without asking the source start when a failed renewal ends (not when it began),
/// and the sweep drops the retries that passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_renewal_retry_counts_from_the_failure_and_the_sweep_drops_it() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (clock, tokens) = run_tokens(&d);
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok).expect("the supervisor's token key");
    let launched = token_of(&d.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    clock.fetch_add(6 * 60 * 1000, Ordering::SeqCst);
    // A renewal whose source fails after 40 s of the token clock.
    tokens.failing.store(true, Ordering::SeqCst);
    tokens.hold_next.store(true, Ordering::SeqCst);
    let n = tokens.asked.load(Ordering::SeqCst);
    let slow = {
        let (d, tok, key) = (d.clone(), tok.clone(), key.clone());
        tokio::spawn(async move { d.supervisor_token(&tok, ip, Some(&key)).await })
    };
    while tokens.asked.load(Ordering::SeqCst) < n + 1 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    clock.fetch_add(40 * 1000, Ordering::SeqCst);
    tokens.release.notify_one();
    assert_eq!(token_of(&slow.await.unwrap().unwrap()), launched);
    tokens.failing.store(false, Ordering::SeqCst);
    assert_eq!(d.renewal_backoffs(), 1);
    // Right after the failure and 29 s later: no new ask.
    for step in [0, 29 * 1000] {
        clock.fetch_add(step, Ordering::SeqCst);
        assert_eq!(
            token_of(&d.supervisor_token(&tok, ip, Some(&key)).await.unwrap()),
            launched
        );
        assert_eq!(tokens.asked.load(Ordering::SeqCst), n + 1, "asked again");
    }
    // The sweep keeps a retry that has not passed, and drops it once it passed.
    d.sweep().await;
    assert_eq!(d.renewal_backoffs(), 1);
    clock.fetch_add(2 * 1000, Ordering::SeqCst);
    d.sweep().await;
    assert_eq!(
        d.renewal_backoffs(),
        0,
        "the sweep kept a retry that passed"
    );
    let renewed = token_of(&d.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    assert_ne!(renewed, launched);
    d.stop(id.tenant, s.id).await.unwrap();
}

/// Independent Kimi review of RT-TOKEN, findings 2 and 4: quick wakes keep a token made less
/// than two minutes before (each launch still asks the source), so the tokens that are still
/// valid never pass the kept tokens; and a wake of a deployment that no longer serves gets no
/// launch at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quick_wakes_keep_the_fresh_token_and_a_retired_deployment_starts_no_run() {
    let w = world(false).await;
    let d = w.driver(Arc::new(MemoryUsage::new()));
    let (clock, tokens) = run_tokens(&d);
    let id = identity();
    let spec = w.service(id, Some(Duration::from_secs(1)));
    let stored = spec.workload_token.expose().to_owned();
    let s = d.start(spec).await.unwrap();
    assert_eq!(
        wait_launched(&w, &ruum_runtime::kube::pod_name(s.id, 1)).await,
        200
    );
    let first = tokens.minted();
    assert_eq!(first.len(), 1);
    let given = [stored, first[0].clone()];
    // Three wakes, 30 s apart: each asks the source, each keeps the first run's token. The
    // woken pod's supervisor (the fake kubelet's) takes the launch.
    let (wr, sid) = (&w, s.id);
    let mut run = 1;
    let mut wake = {
        let (d, tokens) = (d.clone(), tokens.clone());
        move |serving: bool| {
            run += 1;
            let (d, tokens) = (d.clone(), tokens.clone());
            let pod_n = ruum_runtime::kube::pod_name(sid, run);
            async move {
                wait_state(&d, id.tenant, sid, |x| {
                    matches!(x, InstanceState::ScaledToZero | InstanceState::Exited(_))
                })
                .await;
                tokens.serving.store(serving, Ordering::SeqCst);
                d.wake(id.tenant, sid).await.unwrap();
                let code = wait_launched(wr, &pod_n).await;
                tokens.serving.store(true, Ordering::SeqCst);
                let answer = kube_fake::launch_answer(&wr.pod_token(&pod_n).0);
                (code, answer)
            }
        }
    };
    for _ in 0..3 {
        clock.fetch_add(30 * 1000, Ordering::SeqCst);
        let n = tokens.asked.load(Ordering::SeqCst);
        let (code, answer) = wake(true).await;
        assert_eq!(code, 200);
        assert_eq!(
            tokens.asked.load(Ordering::SeqCst),
            n + 1,
            "each launch asks"
        );
        assert_eq!(
            token_of(&answer.expect("the launch answer")),
            first[0],
            "a fresh token stays"
        );
    }
    // Three minutes on: a new token, and every token given before is redacted.
    clock.fetch_add(3 * 60 * 1000, Ordering::SeqCst);
    let (code, answer) = wake(true).await;
    assert_eq!(code, 200);
    let answer = answer.expect("the launch answer");
    let fresh = token_of(&answer);
    assert_ne!(fresh, first[0]);
    let v: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    let redact: Vec<String> = serde_json::from_value(v["redact"].clone()).unwrap();
    for t in &given {
        assert!(redact.contains(t), "a token given before is not redacted");
    }
    // A deployment that no longer serves: its woken pod gets no launch data.
    clock.fetch_add(3 * 60 * 1000, Ordering::SeqCst);
    let n = tokens.minted().len();
    let (code, answer) = wake(false).await;
    assert_eq!(code, 403, "a launch of a deployment that no longer serves");
    assert!(answer.is_none());
    assert_eq!(tokens.minted().len(), n);
    d.stop(id.tenant, s.id).await.unwrap();
}

/// Review of RT-TOKEN, required change 1: the server's own log redaction knows every renewed
/// token before a line can carry it. (a) The process that follows the run's log renews: it
/// redacts the new token before the answer. (b) Another process renews (two intervals old): the
/// follower learns the token at its next sweep. A line that holds the token past the
/// supervisor (a value it did not know) is redacted in `logs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renewed_token_is_redacted_in_the_followed_log() {
    let w = world(false).await;
    let a = w.quiet_driver();
    let (clock, tokens) = run_tokens(&a);
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let b = w.quiet_driver();
    share_run_tokens(&b, &clock, &tokens);
    let (tok, ip) = w.pod_token(&pod_n);
    let key = kube_fake::key_for(&tok).expect("the supervisor's token key");
    // The line `marker <token>` reaches `logs` with the token redacted.
    let leak_and_check = |marker: &'static str, token: String| {
        let (w, a, pod_n) = (&w, a.clone(), pod_n.clone());
        async move {
            w.fake
                .write_past_supervisor(NS, &pod_n, &format!("{marker} {token}"));
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let logs = a.logs(id.tenant, s.id, None, 1000).await.unwrap();
                assert!(
                    logs.iter().all(|l| !l.text.contains(&token)),
                    "{marker}: a renewed token in the followed log"
                );
                if logs.iter().any(|l| l.text.starts_with(marker)) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{marker}: the line did not arrive"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    // (a) The follower renews.
    clock.fetch_add(6 * 60 * 1000, Ordering::SeqCst);
    let renewed = token_of(&a.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    assert_eq!(tokens.minted().len(), 2, "the follower renewed");
    leak_and_check("follower-renewal", renewed).await;
    // (b) Another process renews; the follower's next sweep learns the token.
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    let late = token_of(&b.supervisor_token(&tok, ip, Some(&key)).await.unwrap());
    assert_eq!(tokens.minted().len(), 3, "the other process renewed");
    a.sweep().await;
    leak_and_check("other-renewal", late).await;
    a.stop(id.tenant, s.id).await.unwrap();
}

/// Card RT-TOKEN: a launch whose token cannot be made waits (`503`, the supervisor asks
/// again) and claims nothing; the next ask launches with a fresh token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_waits_for_its_fresh_token() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let (_clock, tokens) = run_tokens(&d);
    let id = identity();
    w.fake.skip_launch_once.store(true, Ordering::SeqCst);
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    wait_pod_ip(&w, &pod_n).await;
    let (tok, ip) = w.pod_token(&pod_n);
    tokens.failing.store(true, Ordering::SeqCst);
    // The run is sealed once the start returned and the pod has its address: each ask reaches
    // the source and waits.
    for _ in 0..5 {
        assert_eq!(
            d.supervisor_launch(&tok, ip).await.unwrap_err(),
            LaunchRefusal::NotReady
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(tokens.minted().is_empty());
    tokens.failing.store(false, Ordering::SeqCst);
    let answer = launch_when_ready(&d, &tok, ip).await.expect("the launch");
    assert_eq!(vec![token_of(&answer)], tokens.minted());
    d.stop(id.tenant, s.id).await.unwrap();
}

/// Gives `d` the same token source and clock as another driver (another server process).
fn share_run_tokens(
    d: &KubeDriver,
    clock: &Arc<std::sync::atomic::AtomicI64>,
    tokens: &Arc<ruum_core::runtime::run_tokens::TestRunTokens>,
) {
    assert!(d.set_run_tokens(tokens.clone()));
    let c = clock.clone();
    d.set_token_clock(Arc::new(move || c.load(Ordering::SeqCst)));
}

/// Card RT-TOKEN, Kimi review findings 1 and 2: the process that follows the run's log renews
/// (it redacts the new token before the answer); another process renews only once the token is
/// two intervals old (no follower renewed it). Requests at the same time renew once: every
/// answer is the old token or the one that won, and the seal keeps the winner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_follower_renews_and_another_process_only_late() {
    let w = world(false).await;
    let a = w.quiet_driver();
    let (clock, tokens) = run_tokens(&a);
    let id = identity();
    let s = a.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    // Another server process (the listener's driver from now on).
    let b = w.quiet_driver();
    share_run_tokens(&b, &clock, &tokens);
    let (tok, ip) = w.pod_token(&pod_n);
    let launched = token_of(
        &a.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .unwrap(),
    );
    // Due (6 minutes): the other process answers the sealed token, the follower renews.
    clock.fetch_add(6 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(
        token_of(
            &b.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
                .await
                .unwrap()
        ),
        launched
    );
    assert_eq!(tokens.minted().len(), 1);
    let renewed = token_of(
        &a.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .unwrap(),
    );
    assert_ne!(renewed, launched);
    assert_eq!(
        token_of(
            &b.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
                .await
                .unwrap()
        ),
        renewed
    );
    // Two intervals old (the follower missed it, or there is none): the other process renews.
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    let late = token_of(
        &b.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .unwrap(),
    );
    assert_ne!(late, renewed);
    assert_eq!(tokens.minted().len(), 3);
    // Eight requests at once on each process, both processes together (two intervals old, so
    // both may renew): one renewal wins.
    clock.fetch_add(11 * 60 * 1000, Ordering::SeqCst);
    let n = tokens.minted().len();
    let start = Arc::new(tokio::sync::Barrier::new(16));
    let mut tasks = Vec::new();
    for d in [a.clone(), b.clone()] {
        for _ in 0..8 {
            let (d, tok, start) = (d.clone(), tok.clone(), start.clone());
            tasks.push(tokio::spawn(async move {
                start.wait().await;
                token_of(
                    &d.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
                        .await
                        .unwrap(),
                )
            }));
        }
    }
    let mut answers = Vec::new();
    for t in tasks {
        answers.push(t.await.unwrap());
    }
    let current = token_of(
        &a.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
            .await
            .unwrap(),
    );
    let minted = tokens.minted();
    assert!(minted.len() > n, "nothing renewed");
    assert!(minted[n..].contains(&current), "the seal keeps a new token");
    assert!(
        answers.iter().all(|t| *t == current || *t == minted[n - 1]),
        "an answer that is neither the old token nor the winner"
    );
    a.stop(id.tenant, s.id).await.unwrap();
}

/// The server's tokens over the real issuer and clock (card RT-TOKEN, Kimi finding 5): with a
/// 3 s token life and a 1 s renewal, a sandbox several token lives old still holds a token that
/// passes the runtime API's check (`WorkloadTokenIssuer::verify`, as the core's internal routes
/// for the runtime API), at every supervisor ask.
struct IssuerTokens(Arc<ruum_core::apps::workload_tokens::WorkloadTokenIssuer>);

#[async_trait]
impl ruum_core::runtime::RunTokens for IssuerTokens {
    async fn mint(&self, identity: &WorkloadIdentity) -> Result<Option<SecretValue>, RuntimeError> {
        self.0
            .issue(identity)
            .map(Some)
            .map_err(|e| RuntimeError::Internal {
                reason: e.to_string(),
            })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_older_than_the_token_life_passes_the_runtime_api_check() {
    let w = world(false).await;
    let mut cfg = w.cfg.clone();
    cfg.sweep_every = Duration::from_secs(3600);
    cfg.token_renew_after = Duration::from_secs(1);
    let d = Arc::new(KubeDriver::new(cfg, w.egress.clone(), Arc::new(MemoryUsage::new())).unwrap());
    *w.listener.lock().unwrap() = Some(d.clone());
    let issuer = Arc::new(
        ruum_core::apps::workload_tokens::WorkloadTokenIssuer::generate("https://ruum.test")
            .with_lifetime(Duration::from_secs(3)),
    );
    assert!(d.set_run_tokens(Arc::new(IssuerTokens(issuer.clone()))));
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod_n = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod_n).await, 200);
    let (tok, ip) = w.pod_token(&pod_n);
    let until = Instant::now() + Duration::from_secs(8);
    let mut distinct: Vec<String> = Vec::new();
    while Instant::now() < until {
        let token = token_of(
            &d.supervisor_token(&tok, ip, kube_fake::key_for(&tok).as_deref())
                .await
                .expect("the token"),
        );
        let cred = issuer
            .verify(&token, false)
            .unwrap_or_else(|e| panic!("the runtime API refuses the token: {e:?}"));
        assert_eq!(cred.workload().deployment, id.deployment);
        if distinct.last() != Some(&token) {
            distinct.push(token);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(distinct.len() >= 4, "renewed {} times", distinct.len());
    d.stop(id.tenant, s.id).await.unwrap();
}

// ------------------------------------------------------------------ the internet (EGRESS-1)

/// The proxy variables in the launch data of `pod`: the one value they all have.
fn launched_proxy(w: &World, pod: &str) -> String {
    let answer = kube_fake::launch_answer(&w.pod_token(pod).0).expect("a launch");
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    let mut values: Vec<String> = answer["env"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e[0].as_str().unwrap().eq_ignore_ascii_case("https_proxy"))
        .map(|e| e[1].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(values.len(), 2, "HTTPS_PROXY and https_proxy");
    values.dedup();
    assert_eq!(values.len(), 1);
    values.remove(0)
}

fn sha256_hex(s: &str) -> String {
    OciDigest::of(s.as_bytes())
        .as_str()
        .trim_start_matches("sha256:")
        .to_owned()
}

/// Backlog I6-17: every run has its own credential at the egress proxy. The pod gets it with
/// its launch data and nowhere else, the proxy gets its digest before the app runs, and a new
/// run never has the one of the run before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_run_has_its_own_egress_credential() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.service(id, Some(Duration::from_secs(1)));
    spec.egress_allow = Some(vec!["api.example.com".into()]);
    let s = d.start(spec).await.unwrap();
    let mut digests = Vec::new();
    for run in 1..=2 {
        let pod = ruum_runtime::kube::pod_name(s.id, run);
        assert_eq!(wait_launched(&w, &pod).await, 200);
        // The launch registered it: nothing observed the instance since.
        let digest = w.egress.credential(&pod).expect("registered at the launch");
        let url = launched_proxy(&w, &pod);
        let secret = url
            .strip_prefix("http://ruum:")
            .and_then(|u| u.strip_suffix("@ruum-egress:3128"))
            .unwrap_or_else(|| panic!("the proxy variable is {url}"))
            .to_owned();
        assert_eq!(sha256_hex(&secret), digest);
        // Nobody who reads the API sees it.
        for o in w.fake.pods().into_iter().chain(w.fake.config_maps()) {
            assert!(!o.to_string().contains(&secret), "the API holds it");
        }
        wait_running(&d, id.tenant, s.id).await;
        assert_eq!(
            w.egress.credential(&pod),
            Some(digest.clone()),
            "always one"
        );
        digests.push(digest);
        if run == 1 {
            wait_state(&d, id.tenant, s.id, |x| *x == InstanceState::ScaledToZero).await;
            d.wake(id.tenant, s.id).await.unwrap();
        }
    }
    assert_ne!(digests[0], digests[1]);
    let seen = w.egress.seen.lock().unwrap();
    assert!(
        seen.iter()
            .all(|n| n.allow == Some(vec!["api.example.com".to_owned()])),
        "the app's list goes with every registration"
    );
}

/// A stop while the registration of a launch is in flight leaves no registration behind: the
/// launch then fails, and takes back what it registered after the end of the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_that_lost_its_run_takes_its_registration_back() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    w.egress.hold.store(true, Ordering::SeqCst);
    let s = d.start(w.service(id, None)).await.unwrap();
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    tokio::time::timeout(Duration::from_secs(10), w.egress.held.notified())
        .await
        .expect("the launch registers the pod");
    d.stop(id.tenant, s.id).await.unwrap();
    w.egress.release.notify_one();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let events = w.egress.of(&pod);
        let at = events.iter().position(|e| e.starts_with("register "));
        if at.is_some_and(|i| events[i..].contains(&format!("unregister {pod}"))) {
            break;
        }
        assert!(Instant::now() < deadline, "it stays: {events:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_unregistered(&w, &pod).await;
}

/// The list of hosts is one of the fixed fields of a record: a writer of ConfigMaps who drops it
/// gets no run with a wider internet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_without_its_allow_list_launches_nothing() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let mut spec = w.service(id, None);
    spec.egress_allow = Some(Vec::new());
    let s = d.start(spec).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    w.change_record(s.id, |r| {
        assert_eq!(r["egress_allow"], serde_json::json!([]));
        r.as_object_mut().unwrap().remove("egress_allow");
    })
    .await;
    let (token, ip) = w.pod_token(&pod);
    let key = kube_fake::key_for(&token);
    let r = d.supervisor_token(&token, ip, key.as_deref()).await;
    assert!(r.is_err(), "the changed record still serves the run");
}

/// Kimi review of EGRESS-1, finding 3: a writer of ConfigMaps changes the app, the tenant or the
/// list of a young run and sets it back to starting. No observation and no sweep registers the pod
/// from such a record, although a run gets a minute before a bad seal ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_record_registers_nothing() {
    let w = world(false).await;
    let d = w.quiet_driver();
    for (what, field, value) in [
        ("the list", "egress_allow", serde_json::json!(null)),
        (
            "the deployment",
            "identity/deployment",
            serde_json::json!(uuid::Uuid::now_v7()),
        ),
    ] {
        let id = identity();
        let mut spec = w.service(id, None);
        spec.egress_allow = Some(vec!["api.example.com".into()]);
        let s = d.start(spec).await.unwrap();
        wait_running(&d, id.tenant, s.id).await;
        let pod = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod).await, 200);
        let before = w.egress.of(&pod).len();
        for state in ["starting", "running"] {
            w.change_record(s.id, |r| {
                *r.pointer_mut(&format!("/{field}")).unwrap() = value.clone();
                r["state"] = serde_json::json!({ "state": state });
            })
            .await;
            // The record reads (a broken one would prove nothing), and its run goes on for now.
            let st = d.status(id.tenant, s.id).await.unwrap().state;
            assert_eq!(st.name(), state, "{what}");
            // Past `reregister_every`.
            tokio::time::sleep(Duration::from_millis(400)).await;
            d.sweep().await;
            let events = w.egress.of(&pod);
            assert_eq!(events.len(), before, "{what}, {state}: {events:?}");
        }
    }
}

/// Backlog S-103: an observation from a record that names an earlier run's registration removes
/// that one only, never the one another process made for the current pod.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_record_removes_only_the_old_registration() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let id = identity();
    let s = d.start(w.service(id, None)).await.unwrap();
    wait_running(&d, id.tenant, s.id).await;
    let pod = ruum_runtime::kube::pod_name(s.id, 1);
    let old = ruum_runtime::kube::pod_name(s.id, 9);
    assert_eq!(wait_launched(&w, &pod).await, 200);
    w.change_record(s.id, |r| r["registered"] = serde_json::json!(old))
        .await;
    d.status(id.tenant, s.id).await.unwrap();
    assert_eq!(w.egress.of(&old), [format!("unregister {old}")]);
    let of = w.egress.of(&pod);
    assert!(of.iter().all(|e| e.starts_with("register ")), "{of:?}");
    // Every removal names the tenant (S-102).
    d.stop(id.tenant, s.id).await.unwrap();
    let removals = w.egress.removals.lock().unwrap();
    assert!(
        removals.iter().all(|(_, t)| *t == Some(id.tenant)),
        "{removals:?}"
    );
}

/// A proxy that started again knows nobody: the next sweep registers every running pod, not
/// only after `reregister_every`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_proxy_gets_every_registration_at_once() {
    let mut w = world(false).await;
    w.cfg.reregister_every = Duration::from_secs(3600);
    let d = w.quiet_driver();
    let mut pods = Vec::new();
    for _ in 0..3 {
        let id = identity();
        let s = d.start(w.service(id, None)).await.unwrap();
        wait_running(&d, id.tenant, s.id).await;
        let pod = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod).await, 200);
        pods.push(pod);
    }
    let count = |pod: &str| w.egress.of(pod).len();
    let before: Vec<usize> = pods.iter().map(|p| count(p)).collect();
    d.sweep().await;
    let same: Vec<usize> = pods.iter().map(|p| count(p)).collect();
    assert_eq!(before, same, "not due yet");
    w.egress.restarted.store(true, Ordering::SeqCst);
    d.sweep().await;
    for (pod, n) in pods.iter().zip(before) {
        assert_eq!(count(pod), n + 1, "{pod}");
    }
}

/// A registration that the proxy refuses holds up nobody else: the rest of the round goes on, so
/// one tenant's app never lets the leases of the others run out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_registration_does_not_stop_the_others() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let mut pods = Vec::new();
    let mut tenants = Vec::new();
    for _ in 0..4 {
        let id = identity();
        let s = d.start(w.service(id, None)).await.unwrap();
        wait_running(&d, id.tenant, s.id).await;
        let pod = ruum_runtime::kube::pod_name(s.id, 1);
        assert_eq!(wait_launched(&w, &pod).await, 200);
        pods.push(pod);
        tenants.push(id.tenant);
    }
    for (i, tenant) in tenants.iter().enumerate() {
        *w.egress.reject.lock().unwrap() = Some(*tenant);
        // Past `reregister_every`.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let before: Vec<usize> = pods.iter().map(|p| w.egress.of(p).len()).collect();
        d.sweep().await;
        for (k, pod) in pods.iter().enumerate() {
            let new = w.egress.of(pod).len() - before[k];
            assert_eq!(new, usize::from(k != i), "tenant {i} refused, pod {k}");
        }
    }
}

/// RUNTIME-5: an egress control listener that hangs does not hold up the sweep. Twenty pods of
/// one tenant wait for their unregistration, and an idle service of another tenant still scales
/// to zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hanging_egress_listener_does_not_stop_the_sweep() {
    let w = world(false).await;
    let d = w.quiet_driver();
    let busy = identity();
    let mut stuck = Vec::new();
    for _ in 0..20 {
        let s = d.start(w.service(busy, None)).await.unwrap();
        wait_running(&d, busy.tenant, s.id).await;
        stuck.push(s.id);
    }
    // Their runs ended, and the proxy did not take the unregistrations.
    w.egress.refuse.store(true, Ordering::SeqCst);
    for s in &stuck {
        d.stop(busy.tenant, *s).await.unwrap_err();
    }
    w.egress.refuse.store(false, Ordering::SeqCst);
    let id = identity();
    let mut spec = w.service(id, Some(Duration::from_millis(1)));
    spec.routes = Vec::new();
    let idle = d.start(spec).await.unwrap();
    // One call that hangs costs a second here (the client's limit in production is 5 s).
    w.egress.hang_ms.store(1000, Ordering::SeqCst);
    let calls = w.egress.removals.lock().unwrap().len();
    let begun = Instant::now();
    let state = |s: &serde_json::Value| {
        s["data"]["record"]
            .as_str()
            .unwrap()
            .contains("scaled_to_zero")
    };
    while !state(&w.record(idle.id)) {
        d.sweep().await;
        assert!(
            begun.elapsed() < Duration::from_secs(15),
            "the idle service still runs"
        );
    }
    let calls = w.egress.removals.lock().unwrap().len() - calls;
    assert!(
        begun.elapsed() < Duration::from_secs(8),
        "the sweeps took {:?} ({calls} calls)",
        begun.elapsed()
    );
    // Once the listener answers, everything goes.
    w.egress.hang_ms.store(0, Ordering::SeqCst);
    let until = Instant::now() + Duration::from_secs(20);
    while !w.fake.pods().is_empty() {
        assert!(Instant::now() < until, "{} pods stay", w.fake.pods().len());
        tokio::time::sleep(Duration::from_millis(200)).await;
        d.sweep().await;
    }
}

/// An app that is released again and again on a node with room for one of its pods (card LR-4):
/// the app directory over this driver, asked by a visitor all the time.
struct SmallNode {
    w: World,
    store: Arc<ruum_core::apps::store::memory::MemoryAppStore>,
    ctx: ruum_core::Context,
    app: NodeId,
    live: Option<ruum_core::apps::store::DeploymentRow>,
}

impl SmallNode {
    async fn new() -> Self {
        use ruum_core::apps::{settings::AppSettings, store::AppStore, store::NewApp};
        let w = world(false).await;
        w.fake.room.store(1, Ordering::SeqCst);
        let store = Arc::new(ruum_core::apps::store::memory::MemoryAppStore::new(None));
        let ctx = ruum_core::Context {
            tenant: TenantId::new(),
            actor: ruum_core::Actor::user(ruum_core::ids::UserId::new()),
            scope: None,
            idempotency_key: None,
        };
        let app = NodeId::new();
        let new = NewApp {
            node_id: app,
            slug: "small-node".into(),
            settings: AppSettings::default(),
        };
        store.insert_app(&ctx, new).await.unwrap().unwrap();
        Self {
            w,
            store,
            ctx,
            app,
            live: None,
        }
    }

    fn directory(&self) -> ruum_core::apps::sandboxes::SandboxDirectory {
        use ruum_core::apps::sandboxes::{SandboxDirectory, SpecMaker, Upstream};
        let specs = self.w.service(self.identity(uuid::Uuid::nil()), None);
        let spec: SpecMaker = Arc::new(move |row| {
            let mut spec = specs.clone();
            spec.identity.deployment = row.id;
            Box::pin(async move { Some(spec) })
        });
        SandboxDirectory::new(
            ruum_core::apps::run_gate::RunGate::uncapped(self.store.clone()),
            self.w.driver(Arc::new(MemoryUsage::new())),
            Arc::new(|_| {
                Some(Upstream {
                    host: "sandbox.internal".into(),
                    port: 8080,
                })
            }),
        )
        .with_spec_maker(spec)
    }

    fn identity(&self, deployment: uuid::Uuid) -> WorkloadIdentity {
        WorkloadIdentity {
            tenant: self.ctx.tenant,
            app: self.app,
            deployment,
            environment: Environment::Live,
        }
    }

    /// The next version goes live: the deployment that it replaced, and the new one.
    async fn publish(&mut self) -> (Option<uuid::Uuid>, ruum_core::apps::store::DeploymentRow) {
        use ruum_core::apps::store::{
            AppStore, Archive, DeploymentSource, DeploymentState, Environment, NewDeployment,
            Release, ReleaseKind,
        };
        let old = self.live.as_ref().map(|d| d.id);
        let id = uuid::Uuid::now_v7();
        let new = NewDeployment {
            id,
            app_node_id: self.app,
            environment: Environment::Live,
            state: DeploymentState::Live,
            short_id: id.simple().to_string()[24..].to_owned(),
            label: None,
            draft: None,
            source: DeploymentSource {
                kind: "folder".into(),
                node_id: None,
                version_id: None,
                files: None,
            },
            archive: Archive {
                content_hash: [7; 32],
                size: 1,
                chunks: Vec::new(),
            },
            manifest: Some(serde_json::json!({ "runtime": "node22" })),
            stages: serde_json::json!([]),
            migrations: serde_json::json!([]),
            published_from: None,
            expires_at: None,
            image_digest: None,
            new_chunks: Vec::new(),
        };
        let release = Release {
            kind: ReleaseKind::Publish,
            expected_live: old,
            restored_from: None,
            rollback_of: None,
            approval_id: None,
            migrations_applied: 0,
            rollback: None,
        };
        let done = self.store.release(&self.ctx, new, release).await.unwrap();
        self.live = Some(done.deployment.clone());
        (old, done.deployment)
    }

    /// Asks for `row` until it answers.
    async fn visit(
        &self,
        d: &ruum_core::apps::sandboxes::SandboxDirectory,
        row: &ruum_core::apps::store::DeploymentRow,
    ) {
        use ruum_core::identity::app_sign_in::{AppEnv, wire::UpstreamAnswer, wire::UpstreamQuery};
        let q = UpstreamQuery {
            tenant_id: row.tenant_id,
            app_id: row.app_node_id,
            deployment_id: row.id,
            environment: AppEnv::Live,
        };
        let begun = Instant::now();
        while !matches!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Ready { .. }) {
            assert!(
                begun.elapsed() < Duration::from_secs(90),
                "it never came up"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// How long the app is down after a publish. `sweep`: as before card LR-4, where only a sweep
    /// stopped the old instance, that long after the publish (`d` then has no drain).
    async fn down(
        &mut self,
        d: &ruum_core::apps::sandboxes::SandboxDirectory,
        sweep: Option<Duration>,
    ) -> Duration {
        use ruum_core::apps::deployments::SandboxReleaseNotice;
        let (old, live) = self.publish().await;
        let begun = Instant::now();
        if sweep.is_none()
            && let Some(old) = old
        {
            d.released(old, live.clone());
        }
        tokio::join!(self.visit(d, &live), async {
            if let Some(after) = sweep {
                tokio::time::sleep(after).await;
                d.sweep().await;
            }
        });
        begun.elapsed()
    }
}

/// Card LR-4: on a node without room for a second pod the old one makes room for the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_on_a_full_node_does_not_wait_for_the_drain() {
    let mut n = SmallNode::new().await;
    let d = n
        .directory()
        .with_release_drain(Duration::from_secs(60), Duration::from_secs(1));
    n.down(&d, None).await;
    let down = n.down(&d, None).await;
    assert!(down >= Duration::from_millis(900), "{down:?}");
    assert!(down < Duration::from_secs(20), "{down:?}");
}

/// The times of card LR-4, before and now:
/// `cargo test -p ruum-runtime --test kube -- --ignored --nocapture down_time_on_a_full_node`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement of about two minutes"]
async fn down_time_on_a_full_node() {
    let mut n = SmallNode::new().await;
    let d = n
        .directory()
        .with_release_drain(Duration::ZERO, Duration::ZERO);
    n.down(&d, None).await;
    for after in [0, 15, 30] {
        let down = n.down(&d, Some(Duration::from_secs(after))).await;
        println!("before, a sweep {after} s after the publish: down for {down:.1?}");
    }
    let d = n.directory();
    for _ in 0..2 {
        println!("now: down for {:.1?}", n.down(&d, None).await);
    }
    n.w.fake.room.store(0, Ordering::SeqCst);
    println!(
        "now, with room for two: down for {:.1?}",
        n.down(&d, None).await
    );
}
