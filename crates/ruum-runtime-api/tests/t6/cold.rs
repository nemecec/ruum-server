//! Card INT-COLD: the internal gateway holds a call while the called app wakes. A call to a
//! called app that scaled to zero wakes it through the core's sandbox directory (the same wake
//! as the app gateway's) and is held until the app listens, within the call's deadline; the
//! call keeps one audit record and one telemetry row. A wake past the deadline gives the error
//! of an earlier release, with no audit record and no row. The held calls of one tenant are
//! bounded; a call over the bound gets its error at once, and other tenants are not touched.

use super::calls::{
    api_binding, call_rows, hops, read_head, refused_with, refused_with_hint, targeting,
};
use super::support::*;
use async_trait::async_trait;
use ruum_core::TenantId;
use ruum_core::apps::sandboxes::{Locator, SandboxDirectory, SpecMaker, Upstream};
use ruum_core::apps::store::{
    Archive, DeploymentRow, DeploymentSource, DeploymentState, Environment as RecordEnv,
    NewDeployment,
};
use ruum_core::runtime::{
    Environment, ImageRef, InstanceId, InstanceState, InstanceStatus, Limits, LogLine,
    MemoryDriver, MemoryRegistry, MemoryUsage, OciDigest, RuntimeDriver, RuntimeError, SecretValue,
    ServiceSpec, WorkloadIdentity, WorkloadKind, WorkloadSpec,
};
use ruum_runtime_api::limits::Caps;
use ruum_testkit::gateway::{Binding, BindingKind, Env, Req, RuntimeApiWorld};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

/// How long the core's sandbox directory waits for a wake before it answers `starting`
/// (production: 4 s), so a slow wake gives `starting` answers.
const CORE_WAIT: Duration = Duration::from_millis(300);
/// The idle time after which an instance of the world scales to zero.
const IDLE: Duration = Duration::from_millis(800);

pub(super) fn image() -> OciDigest {
    OciDigest::of(b"int-cold node22 image")
}

fn identity_of(row: &DeploymentRow) -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: row.tenant_id,
        app: row.app_node_id,
        deployment: row.id,
        environment: match row.environment {
            RecordEnv::Live => Environment::Live,
            RecordEnv::Preview => Environment::Preview,
        },
    }
}

/// The workload of a sandbox deployment: it serves, and scales to zero after [`IDLE`].
fn spec_of(identity: WorkloadIdentity) -> WorkloadSpec {
    WorkloadSpec {
        identity,
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: None,
            idle_timeout: Some(IDLE),
        }),
        image: ImageRef::Oci(image()),
        command: Vec::new(),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new(format!("int-cold-{}", Uuid::now_v7().simple())),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 64 << 20,
            disk_bytes: 64 << 20,
        },
        routes: Vec::new(),
        egress_allow: None,
    }
}

/// The memory driver with a delay before each start and wake, counting the wakes.
pub(super) struct SlowDriver {
    inner: MemoryDriver,
    wakes: AtomicUsize,
    delay: Mutex<Duration>,
    last: Mutex<Option<(TenantId, InstanceId)>>,
}

impl SlowDriver {
    fn new(registry: Arc<MemoryRegistry>) -> Self {
        Self {
            inner: MemoryDriver::new(registry, Arc::new(MemoryUsage::new())),
            wakes: AtomicUsize::new(0),
            delay: Mutex::new(Duration::ZERO),
            last: Mutex::new(None),
        }
    }

    pub(super) fn set_delay(&self, d: Duration) {
        *self.delay.lock().unwrap() = d;
    }

    pub(super) fn wakes(&self) -> usize {
        self.wakes.load(Ordering::SeqCst)
    }

    async fn pause(&self) {
        let d = *self.delay.lock().unwrap();
        if !d.is_zero() {
            tokio::time::sleep(d).await;
        }
    }

    fn started(
        &self,
        r: Result<InstanceStatus, RuntimeError>,
    ) -> Result<InstanceStatus, RuntimeError> {
        if let Ok(st) = &r {
            *self.last.lock().unwrap() = Some((st.identity.tenant, st.id));
        }
        r
    }
}

#[async_trait]
impl RuntimeDriver for SlowDriver {
    fn name(&self) -> &str {
        "slow-memory"
    }
    async fn start(&self, spec: WorkloadSpec) -> Result<InstanceStatus, RuntimeError> {
        self.pause().await;
        let r = self.inner.start(spec).await;
        self.started(r)
    }
    async fn start_as(
        &self,
        spec: WorkloadSpec,
        id: InstanceId,
    ) -> Result<InstanceStatus, RuntimeError> {
        self.pause().await;
        let r = self.inner.start_as(spec, id).await;
        self.started(r)
    }
    async fn status(&self, t: TenantId, i: InstanceId) -> Result<InstanceStatus, RuntimeError> {
        self.inner.status(t, i).await
    }
    async fn stop(&self, t: TenantId, i: InstanceId) -> Result<(), RuntimeError> {
        self.inner.stop(t, i).await
    }
    async fn instances_of(
        &self,
        identity: &WorkloadIdentity,
    ) -> Result<Vec<InstanceId>, RuntimeError> {
        self.inner.instances_of(identity).await
    }
    async fn touch(&self, t: TenantId, i: InstanceId) -> Result<(), RuntimeError> {
        self.inner.touch(t, i).await
    }
    async fn wake(&self, t: TenantId, i: InstanceId) -> Result<InstanceStatus, RuntimeError> {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        self.pause().await;
        self.inner.wake(t, i).await
    }
    async fn logs(
        &self,
        t: TenantId,
        i: InstanceId,
        after: Option<u64>,
        limit: usize,
    ) -> Result<Vec<LogLine>, RuntimeError> {
        self.inner.logs(t, i, after, limit).await
    }
    async fn rotate_token(
        &self,
        t: TenantId,
        i: InstanceId,
        token: SecretValue,
    ) -> Result<(), RuntimeError> {
        self.inner.rotate_token(t, i, token).await
    }
}

/// A port on 127.0.0.1 that nothing listens on: it refuses connections until its socket listens.
/// The socket stays bound meanwhile, so no server of another test gets the port (card R-5).
pub(super) fn held_port() -> (u16, tokio::net::TcpSocket) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    (socket.local_addr().unwrap().port(), socket)
}

/// After `delay`, listens on `socket` and answers each request `200 ok`, counting them in `hits`.
async fn serve_after(socket: tokio::net::TcpSocket, delay: Duration, hits: Arc<AtomicUsize>) {
    tokio::time::sleep(delay).await;
    let listener = socket.listen(1024).unwrap();
    while let Ok((mut s, _)) = listener.accept().await {
        let hits = hits.clone();
        tokio::spawn(async move {
            read_head(&mut s).await;
            hits.fetch_add(1, Ordering::SeqCst);
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });
    }
}

/// A called app on 127.0.0.1 that does not listen yet: its URL, and [`Later::listen_after`]
/// makes it listen.
struct Later {
    port: u16,
    socket: Mutex<Option<tokio::net::TcpSocket>>,
    hits: Arc<AtomicUsize>,
}

impl Later {
    fn new() -> Self {
        let (port, socket) = held_port();
        Self {
            port,
            socket: Mutex::new(Some(socket)),
            hits: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The app listens after `delay` from now.
    fn listen_after(&self, delay: Duration) {
        let socket = self.socket.lock().unwrap().take().expect("it listens once");
        tokio::spawn(serve_after(socket, delay, self.hits.clone()));
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

/// The address of the called app's running instance: a new port for each run, which listens
/// after the listen delay (an app that still boots), and goes away at [`Ports::close`].
#[derive(Default)]
pub(super) struct Ports {
    run: Mutex<Option<(u16, tokio::task::JoinHandle<()>)>>,
    listen_delay: Mutex<Duration>,
    hits: Arc<AtomicUsize>,
}

impl Ports {
    /// The next run of the app listens `delay` after it runs.
    pub(super) fn listen_after(&self, delay: Duration) {
        *self.listen_delay.lock().unwrap() = delay;
    }

    fn locate(&self, st: &InstanceStatus) -> Option<Upstream> {
        if st.state != InstanceState::Running {
            return None;
        }
        let mut run = self.run.lock().unwrap();
        if let Some((port, _)) = &*run {
            return Some(Upstream {
                host: "127.0.0.1".into(),
                port: *port,
            });
        }
        let (port, socket) = held_port();
        let delay = *self.listen_delay.lock().unwrap();
        let task = tokio::spawn(serve_after(socket, delay, self.hits.clone()));
        *run = Some((port, task));
        Some(Upstream {
            host: "127.0.0.1".into(),
            port,
        })
    }

    pub(super) fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    /// The run's address goes away (its listener is closed).
    async fn close(&self) {
        let run = self.run.lock().unwrap().take();
        if let Some((_, task)) = run {
            task.abort();
            let _ = task.await;
        }
    }
}

/// A world whose core runs sandboxes on [`SlowDriver`] (card G-1b's directory, the wake of the
/// app gateway).
pub(super) struct Cold {
    pub(super) w: World,
    pub(super) driver: Arc<SlowDriver>,
    pub(super) ports: Arc<Ports>,
    pub(super) registry: Arc<MemoryRegistry>,
}

pub(super) async fn cold_world(caps: Caps) -> Cold {
    cold_world_with(caps, CORE_WAIT).await
}

/// [`cold_world`] whose core waits `core_wait` for a wake before it answers `starting`.
async fn cold_world_with(caps: Caps, core_wait: Duration) -> Cold {
    let registry = MemoryRegistry::new();
    let driver = Arc::new(SlowDriver::new(registry.clone()));
    let ports = Arc::new(Ports::default());
    let (d, p) = (driver.clone(), ports.clone());
    let tweak: Tweak = Arc::new(move |s: &mut ruum_core::Services| {
        super::jobs::turn_on(s);
        let p = p.clone();
        let locator: Locator = Arc::new(move |st: &InstanceStatus| p.locate(st));
        let spec: SpecMaker = Arc::new(|row: DeploymentRow| {
            let spec = Some(spec_of(identity_of(&row)));
            Box::pin(async move { spec })
        });
        let driver: Arc<dyn RuntimeDriver> = d.clone();
        s.sandboxes = Some(Arc::new(
            SandboxDirectory::new(s.run_gate(), driver, locator)
                .with_spec_maker(spec)
                .with_wait(core_wait),
        ));
    });
    let w = World::with_services(
        Opts {
            caps: Some(caps),
            // For `deliveries.rs`; nothing else asks for it.
            events: true,
            ..Opts::default()
        },
        Some(tweak),
    )
    .await
    .unwrap();
    Cold {
        w,
        driver,
        ports,
        registry,
    }
}

/// `garden` of `acme` with the API binding `orders` to `orchard`, whose live deployment is a
/// sandbox (`node22`) of the world's driver. The caller, the called app and its live identity.
async fn sandbox_scene(c: &Cold) -> (AppSeed, AppSeed, WorkloadIdentity) {
    sandbox_scene_of(c, "acme").await
}

/// [`sandbox_scene`] in the tenant `tenant`.
async fn sandbox_scene_of(c: &Cold, tenant: &str) -> (AppSeed, AppSeed, WorkloadIdentity) {
    sandbox_scene_with(c, tenant, &[api_binding("orders", false)]).await
}

/// [`sandbox_scene_of`] where `garden` has the bindings `bindings`.
async fn sandbox_scene_with(
    c: &Cold,
    tenant: &str,
    bindings: &[Binding],
) -> (AppSeed, AppSeed, WorkloadIdentity) {
    let w = &c.w;
    let b = w.seed_app(tenant, "orchard", &[]).await.unwrap();
    let a = w.seed_app(tenant, "garden", bindings).await.unwrap();
    let (sa, sb) = (w.seed(&a).unwrap(), w.seed(&b).unwrap());
    // The called app's live deployment becomes a sandbox with the same API.
    let id = Uuid::now_v7();
    let manifest = serde_json::json!({
        "runtime": "node22",
        "start": "node server.js",
        "roles": {
            "member": { "description": "Member", "default": true },
            "approver": { "description": "Approver" },
        },
        "apis": {
            "api": {
                "visibility": "external",
                "protocol": "http",
                "spec": "events.yaml",
                "scopes": ["read", "write"],
                "preview_scopes": ["read"],
            }
        },
    });
    w.state
        .services
        .apps
        .store()
        .insert_deployment(
            &World::ctx(sb.tenant, sb.owner),
            NewDeployment {
                image_digest: None,
                id,
                app_node_id: sb.app,
                environment: RecordEnv::Live,
                state: DeploymentState::Live,
                short_id: ruum_core::apps::slugs::short_id(),
                label: None,
                draft: None,
                new_chunks: Vec::new(),
                source: DeploymentSource {
                    kind: "folder".into(),
                    node_id: None,
                    version_id: None,
                    files: Some(Vec::new()),
                },
                archive: Archive {
                    content_hash: [7u8; 32],
                    size: 1,
                    chunks: Vec::new(),
                },
                manifest: Some(manifest),
                stages: serde_json::json!([]),
                migrations: serde_json::json!([]),
                published_from: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    let identity = WorkloadIdentity {
        tenant: sb.tenant,
        app: sb.app,
        deployment: id,
        environment: Environment::Live,
    };
    c.registry.push(&identity, &image());
    (sa, sb, identity)
}

/// Waits until the called app's instance scaled to zero, then closes its address.
pub(super) async fn scaled_to_zero(c: &Cold) {
    let (tenant, id) = c.driver.last.lock().unwrap().expect("an instance ran");
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let st = c.driver.status(tenant, id).await.unwrap();
        if st.state == InstanceState::ScaledToZero {
            break;
        }
        assert!(Instant::now() < end, "the instance did not scale to zero");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    c.ports.close().await;
}

fn call(w: &World, caller: &AppSeed, path: &str) -> Req {
    let wt = w.token_for(caller, caller.live, Env::Live);
    Req::get(&format!("orders.api.{INTERNAL_HOST}"), path)
        .header("Authorization", &format!("Bearer {wt}"))
}

/// Card INT-COLD, item 2: a call to a called app that scaled to zero is held while the core
/// wakes it (`starting` answers first) and while the woken app does not listen yet, then
/// answers `200`. Two such calls at once cause one wake. Each call has one audit record and
/// one telemetry row with its status, and no held call stays counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_to_a_scaled_to_zero_app_is_held_and_answers_200() {
    let c = cold_world(Caps::default()).await;
    let (sa, sb, _) = sandbox_scene(&c).await;
    let w = &c.w;
    // Positive control: the first call starts the app and is answered.
    let r = w.send(call(w, &sa, "/first")).await.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.text(), "ok");
    assert_eq!(c.ports.hits(), 1);
    scaled_to_zero(&c).await;

    // The wake takes longer than the core's wait, and the woken app listens later still.
    c.driver.set_delay(Duration::from_millis(1500));
    *c.ports.listen_delay.lock().unwrap() = Duration::from_millis(600);
    let wakes = c.driver.wakes();
    let t = Instant::now();
    let (one, two) = tokio::join!(
        w.send(call(w, &sa, "/cold-1")),
        w.send(call(w, &sa, "/cold-2"))
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.status, 200, "{}", one.text());
    assert_eq!(two.status, 200, "{}", two.text());
    assert_eq!(one.text(), "ok");
    assert!(
        t.elapsed() >= Duration::from_millis(1900),
        "answered before the app woke and listened: {:?}",
        t.elapsed()
    );
    assert_eq!(c.driver.wakes() - wakes, 1, "one wake for both held calls");
    assert_eq!(c.ports.hits(), 3);
    assert_eq!(w.rt.limiter.held_calls(), 0, "a held call stays counted");
    // One row and one audit record per call, as before card INT-COLD.
    assert_eq!(
        call_rows(w, &sb, &sa).await,
        vec![Some(200), Some(200), Some(200)]
    );
    let all = hops(w, &sa, None).await;
    assert_eq!(targeting(&all, sb.app).len(), 3, "{all:?}");
}

/// Card INT-COLD, item 2: a wake that runs past the call's deadline gives the caller the
/// error of an earlier release (`503 unavailable`, "starting", `Retry-After`) at the deadline,
/// with no audit record, no telemetry row and no request to the called app. The wake goes on:
/// a later call is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_past_the_deadline_fails_cleanly() {
    let c = cold_world(Caps {
        call_deadline: Duration::from_secs(2),
        ..Caps::default()
    })
    .await;
    let (sa, sb, _) = sandbox_scene(&c).await;
    let w = &c.w;
    c.driver.set_delay(Duration::from_secs(5));
    let t = Instant::now();
    let r = w.send(call(w, &sa, "/slow")).await.unwrap();
    let took = t.elapsed();
    refused_with(&r, 503, "unavailable", "a wake past the deadline");
    assert!(r.text().contains("starting"), "{}", r.text());
    assert!(r.header("retry-after").is_some());
    assert!(
        took >= Duration::from_millis(1000) && took < Duration::from_millis(2600),
        "held {took:?} for a 2 s deadline"
    );
    assert_eq!(c.ports.hits(), 0);
    assert_eq!(w.rt.limiter.held_calls(), 0);
    assert!(call_rows(w, &sb, &sa).await.is_empty());
    assert!(targeting(&hops(w, &sa, None).await, sb.app).is_empty());
    // Positive control: the start goes on in the background; a later call is answered.
    let mut ok = false;
    for _ in 0..40 {
        let r = w.send(call(w, &sa, "/later")).await.unwrap();
        if r.status == 200 {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ok, "the app never came up");
}

/// Kimi review of INT-COLD, finding 1: a question to the core that is still waiting for the
/// wake at the call's deadline is cut there. The core waits 1.5 s before it answers `starting`;
/// with a 2 s deadline the second question would end at about 3.1 s. The caller gets the
/// `503` "starting" at the deadline, with no audit record, no telemetry row and no held call
/// left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_question_in_flight_ends_at_the_deadline() {
    let c = cold_world_with(
        Caps {
            call_deadline: Duration::from_secs(2),
            ..Caps::default()
        },
        Duration::from_millis(1500),
    )
    .await;
    let (sa, sb, _) = sandbox_scene(&c).await;
    let w = &c.w;
    c.driver.set_delay(Duration::from_secs(10));
    let t = Instant::now();
    let r = w.send(call(w, &sa, "/slow")).await.unwrap();
    let took = t.elapsed();
    refused_with(&r, 503, "unavailable", "a core question past the deadline");
    assert!(r.text().contains("starting"), "{}", r.text());
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_millis(2600),
        "held {took:?} for a 2 s deadline"
    );
    assert_eq!(c.ports.hits(), 0);
    assert_eq!(w.rt.limiter.held_calls(), 0);
    assert!(call_rows(w, &sb, &sa).await.is_empty());
    assert!(targeting(&hops(w, &sa, None).await, sb.app).is_empty());
}

/// Card INT-COLD, item 2: a called app that does not listen within the call's deadline gives
/// `504 unavailable` (`upstream_timeout`) at the deadline, with one audit record and one row of
/// status `504`; once it listens, calls are answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_that_does_not_listen_within_the_deadline_times_out() {
    let w = World::with(Opts {
        caps: Some(Caps {
            call_deadline: Duration::from_secs(1),
            ..Caps::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let app = Later::new();
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, &app.url()).await.unwrap();
    let a = w
        .seed_app("acme", "garden", &[api_binding("orders", false)])
        .await
        .unwrap();
    let (sa, sb) = (w.seed(&a).unwrap(), w.seed(&b).unwrap());
    app.listen_after(Duration::from_secs(3));
    let t = Instant::now();
    let r = w.send(call(&w, &sa, "/early")).await.unwrap();
    let took = t.elapsed();
    refused_with_hint(
        &r,
        504,
        "unavailable",
        "upstream_timeout",
        "an app that does not listen in time",
    );
    assert!(
        took >= Duration::from_millis(900) && took < Duration::from_millis(2500),
        "held {took:?} for a 1 s deadline"
    );
    assert_eq!(w.rt.limiter.held_calls(), 0);
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(504)]);
    assert_eq!(targeting(&hops(&w, &sa, None).await, sb.app).len(), 1);
    // Positive control: once the app listens, a call is answered.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let r = w.send(call(&w, &sa, "/later")).await.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(app.hits(), 1);
}

/// Card INT-COLD, item 2: at most `held_calls_per_tenant` calls of one tenant are held. A call
/// over the bound gets the error of an earlier release at once (`502` "did not answer"); a
/// held call of another tenant is not touched, and the held calls are answered once the app
/// listens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_calls_are_bounded_per_tenant() {
    let w = Arc::new(
        World::with(Opts {
            caps: Some(Caps {
                held_calls_per_tenant: 1,
                call_deadline: Duration::from_secs(10),
                ..Caps::default()
            }),
            ..Opts::default()
        })
        .await
        .unwrap(),
    );
    let app = Later::new();
    let mut callers = Vec::new();
    for tenant in ["acme", "beta"] {
        let b = w.seed_app(tenant, "orchard", &[]).await.unwrap();
        w.set_upstream(&b, &app.url()).await.unwrap();
        let a = w
            .seed_app(tenant, "garden", &[api_binding("orders", false)])
            .await
            .unwrap();
        callers.push(w.seed(&a).unwrap());
    }
    app.listen_after(Duration::from_millis(2000));
    let started = Instant::now();
    let (wa, ca) = (w.clone(), callers[0].clone());
    let held_a = tokio::spawn(async move { wa.send(call(&wa, &ca, "/a1")).await.unwrap() });
    // The first call of `acme` is held before the others come.
    let end = Instant::now() + Duration::from_secs(5);
    while w.rt.limiter.held_calls() < 1 {
        assert!(Instant::now() < end, "the first call was not held");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (wb, cb) = (w.clone(), callers[1].clone());
    let held_b = tokio::spawn(async move { wb.send(call(&wb, &cb, "/b1")).await.unwrap() });
    // A second call of `acme` is over the tenant's bound: refused at once.
    let t = Instant::now();
    let over = w.send(call(&w, &callers[0], "/a2")).await.unwrap();
    refused_with(&over, 502, "unavailable", "a call over the tenant's bound");
    assert!(over.text().contains("did not answer"), "{}", over.text());
    assert!(
        t.elapsed() < Duration::from_millis(1000),
        "the call over the bound waited {:?}",
        t.elapsed()
    );
    assert!(
        started.elapsed() < Duration::from_millis(2000),
        "the app listened before the check"
    );
    // The held calls of both tenants are answered once the app listens.
    let (a, b) = (held_a.await.unwrap(), held_b.await.unwrap());
    assert_eq!(a.status, 200, "{}", a.text());
    assert_eq!(b.status, 200, "{}", b.text());
    assert_eq!(app.hits(), 2);
    assert_eq!(w.rt.limiter.held_calls(), 0);
}

/// Review of INT-COLD, required change 1: the bound of held calls also holds while the core
/// wakes the called app (`starting` answers). With a bound of one, the first call of `acme` is
/// held during a slow start; a second call of `acme` gets `503 unavailable` "starting" with
/// `Retry-After` at once (one core wait, no hold), with no audit record and no row; a call of
/// `beta` is held, and both held calls answer `200`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_calls_are_bounded_per_tenant_while_the_app_wakes() {
    let c = Arc::new(
        cold_world(Caps {
            held_calls_per_tenant: 1,
            call_deadline: Duration::from_secs(10),
            ..Caps::default()
        })
        .await,
    );
    let (sa, sb, _) = sandbox_scene_of(&c, "acme").await;
    let (ta, _, _) = sandbox_scene_of(&c, "beta").await;
    // Each start takes 2.5 s, much longer than the core's wait (0.3 s): `starting` answers.
    c.driver.set_delay(Duration::from_millis(2500));
    let started = Instant::now();
    let (ca, a1) = (c.clone(), sa.clone());
    let held_a = tokio::spawn(async move { ca.w.send(call(&ca.w, &a1, "/a1")).await.unwrap() });
    // The first call of `acme` is held before the others come.
    let end = Instant::now() + Duration::from_secs(5);
    while c.w.rt.limiter.held_calls() < 1 {
        assert!(Instant::now() < end, "the first call was not held");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (cb, b1) = (c.clone(), ta.clone());
    let held_b = tokio::spawn(async move { cb.w.send(call(&cb.w, &b1, "/b1")).await.unwrap() });
    // A second call of `acme` is over the tenant's bound: refused after one core wait.
    let t = Instant::now();
    let over = c.w.send(call(&c.w, &sa, "/a2")).await.unwrap();
    let took = t.elapsed();
    refused_with(&over, 503, "unavailable", "a call over the tenant's bound");
    assert!(over.text().contains("starting"), "{}", over.text());
    assert!(over.header("retry-after").is_some());
    assert!(
        took < Duration::from_millis(1000),
        "the call over the bound waited {took:?}"
    );
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "the app started before the check"
    );
    // The held calls of both tenants are answered once the apps listen.
    let (a, b) = (held_a.await.unwrap(), held_b.await.unwrap());
    assert_eq!(a.status, 200, "{}", a.text());
    assert_eq!(b.status, 200, "{}", b.text());
    assert_eq!(c.ports.hits(), 2);
    assert_eq!(c.w.rt.limiter.held_calls(), 0);
    // The refused call has no audit record and no row: only the held call of `acme` has them.
    assert_eq!(call_rows(&c.w, &sb, &sa).await, vec![Some(200)]);
    assert_eq!(targeting(&hops(&c.w, &sa, None).await, sb.app).len(), 1);
}

/// The binding `stock` of `garden` to the API `api` of `pantry`, an app that is not a sandbox.
fn stock_binding() -> Binding {
    Binding {
        name: "stock".into(),
        kind: BindingKind::App {
            app_slug: "pantry".into(),
            api: "api".into(),
            tenant_slug: None,
        },
        on_behalf_of_user: false,
        delegate: false,
    }
}

/// Card LIMITS-3 (backlog T-312): the questions of a held call to the core count against the
/// caller's rate only once, at the first check. Sixteen held calls of `garden` (the tenant's
/// bound) wait during a 3 s start of `orchard`, asking the core again and again; meanwhile
/// `garden`'s calls to `pantry` (running) still pass. With a rate of 20 checks, the 16 held
/// calls and 4 other calls use exactly 20: all are answered, and the next call is `429`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_calls_do_not_use_up_the_callers_rate() {
    let c = Arc::new(
        cold_world(Caps {
            call_deadline: Duration::from_secs(20),
            ..Caps::default()
        })
        .await,
    );
    let w = &c.w;
    let pantry = Later::new();
    pantry.listen_after(Duration::ZERO);
    let p = w.seed_app("acme", "pantry", &[]).await.unwrap();
    w.set_upstream(&p, &pantry.url()).await.unwrap();
    let (sa, sb, _) =
        sandbox_scene_with(&c, "acme", &[api_binding("orders", false), stock_binding()]).await;
    let held = Caps::default().held_calls_per_tenant;
    assert_eq!(held, 16);
    let others = 4;
    w.state
        .services
        .app_calls
        .set_limit(u32::try_from(held + others).unwrap());
    // The first start takes 3 s, ten times the core's wait: many `starting` answers.
    c.driver.set_delay(Duration::from_secs(3));
    let mut calls = Vec::new();
    for i in 0..held {
        let (cc, a) = (c.clone(), sa.clone());
        calls.push(tokio::spawn(async move {
            cc.w.send(call(&cc.w, &a, &format!("/held-{i}")))
                .await
                .unwrap()
        }));
    }
    let end = Instant::now() + Duration::from_secs(5);
    while w.rt.limiter.held_calls() < held {
        assert!(
            Instant::now() < end,
            "only {} calls were held",
            w.rt.limiter.held_calls()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The caller's other calls pass while its held calls ask the core again.
    let wt = w.token_for(&sa, sa.live, Env::Live);
    for i in 0..others {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let r = w
            .send(
                Req::get(
                    &format!("stock.api.{INTERNAL_HOST}"),
                    &format!("/other-{i}"),
                )
                .header("Authorization", &format!("Bearer {wt}")),
            )
            .await
            .unwrap();
        assert_eq!(
            r.status,
            200,
            "other call {i} during the wake: {}",
            r.text()
        );
    }
    assert!(
        w.rt.limiter.held_calls() > 0,
        "the wake ended before the other calls: the test shows nothing"
    );
    for (i, h) in calls.into_iter().enumerate() {
        let r = h.await.unwrap();
        assert_eq!(r.status, 200, "held call {i}: {}", r.text());
    }
    assert_eq!(c.ports.hits(), held);
    assert_eq!(pantry.hits(), others);
    assert_eq!(w.rt.limiter.held_calls(), 0);
    assert_eq!(call_rows(w, &sb, &sa).await.len(), held);
    // The rate still holds: the 16 + 4 checks were all of it.
    let r = w
        .send(
            Req::get(&format!("stock.api.{INTERNAL_HOST}"), "/over")
                .header("Authorization", &format!("Bearer {wt}")),
        )
        .await
        .unwrap();
    refused_with(&r, 429, "rate_limited", "the 21st check of the minute");
    assert_eq!(pantry.hits(), others);
}

/// Card LIMITS-3 (backlog T-312; Kimi review of LIMITS-3, finding 2), the core's side: a
/// `starting` answer carries a held-call mark; a question with it does not count against the
/// rate and gets the next mark of the chain, also when the rate is used up. Each mark passes
/// once: a mark used again counts, and so do a forged mark and a mark used with another API.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_call_mark_counts_only_for_its_own_call() {
    use ruum_core::apps::call_rates::held::HeldCallMark;
    use ruum_core::apps::runtime_api::RuntimeApiService;
    use ruum_core::apps::runtime_api::wire::{ApiCallAnswer, ApiCallQuery, Caller};
    use ruum_core::identity::app_sign_in::AppEnv;
    let c = cold_world(Caps::default()).await;
    let (sa, _, _) = sandbox_scene(&c).await;
    let w = &c.w;
    w.state.services.app_calls.set_limit(4);
    c.driver.set_delay(Duration::from_secs(8));
    let core = RuntimeApiService::new(&w.state.services);
    let question = |held: Option<HeldCallMark>, api: &str| ApiCallQuery {
        caller: Caller {
            tenant_id: sa.tenant,
            app_id: sa.app,
            principal: sa.app.0,
            deployment_id: sa.live,
            environment: AppEnv::Live,
        },
        binding: "orders".into(),
        api: api.into(),
        delegation: None,
        status_after: true,
        held,
    };
    let starting = |a: ApiCallAnswer, what: &str| match a {
        ApiCallAnswer::Starting { held: Some(m) } => m,
        other => panic!("{what}: {other:?}"),
    };
    // The first check (1 of 4).
    let first = starting(
        core.call_api(&question(None, "api")).await.unwrap(),
        "the first question",
    );
    // The chain: no question counts, each gets a new mark.
    let mut mark = first.clone();
    for i in 0..5 {
        let next = starting(
            core.call_api(&question(Some(mark.clone()), "api"))
                .await
                .unwrap(),
            &format!("question {i} with the mark"),
        );
        assert!(next != mark, "question {i}: the same mark again");
        mark = next;
    }
    // A used mark counts (2 of 4).
    starting(
        core.call_api(&question(Some(first.clone()), "api"))
            .await
            .unwrap(),
        "a used mark",
    );
    // A forged mark (the last mark with a changed MAC) counts (3 of 4).
    let mut forged: Vec<char> = mark.0.chars().collect();
    forged[70] = if forged[70] == 'A' { 'B' } else { 'A' };
    let forged = HeldCallMark(forged.into_iter().collect());
    starting(
        core.call_api(&question(Some(forged.clone()), "api"))
            .await
            .unwrap(),
        "a forged mark",
    );
    // The last mark with another API counts (4 of 4); the binding has no such API.
    assert!(matches!(
        core.call_api(&question(Some(mark.clone()), "other"))
            .await
            .unwrap(),
        ApiCallAnswer::Denied
    ));
    // The rate is used up: a new call, a used mark and a forged mark are refused.
    for (q, what) in [
        (question(None, "api"), "a new call"),
        (question(Some(first), "api"), "a used mark"),
        (question(Some(forged), "api"), "a forged mark"),
    ] {
        let a = core.call_api(&q).await.unwrap();
        assert!(
            matches!(a, ApiCallAnswer::RateLimited { .. }),
            "{what} over the rate: {a:?}"
        );
    }
    // The held call goes on with its last mark.
    let last = core.call_api(&question(Some(mark), "api")).await.unwrap();
    assert!(
        matches!(
            last,
            ApiCallAnswer::Starting { .. } | ApiCallAnswer::Allowed { .. }
        ),
        "the held call with its mark: {last:?}"
    );
}

/// A space over its usage cap (card I-8): a call from one app to another answers `over_limit`
/// and wakes nothing, also before the called app has its `suspended` state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_usage_cap_stops_calls_between_apps() {
    use ruum_core::apps::runtime_api::RuntimeApiService;
    use ruum_core::apps::runtime_api::wire::{ApiCallAnswer, ApiCallQuery, Caller};
    use ruum_core::identity::app_sign_in::AppEnv;
    use ruum_core::usage::caps::{MeterCaps, UsageCaps};
    use ruum_core::usage::{UsageParts, UsageService};
    let c = cold_world(Caps::default()).await;
    let (sa, _, _) = sandbox_scene(&c).await;
    let mut services = c.w.state.services.clone();
    let question = ApiCallQuery {
        caller: Caller {
            tenant_id: sa.tenant,
            app_id: sa.app,
            principal: sa.app.0,
            deployment_id: sa.live,
            environment: AppEnv::Live,
        },
        binding: "orders".into(),
        api: "api".into(),
        delegation: None,
        status_after: true,
        held: None,
    };
    let store = services.usage.store().clone();
    let event = ruum_core::usage::UsageEvent {
        tenant: sa.tenant,
        app: sa.app,
        deployment: None,
        charged: ruum_core::usage::Charged::App,
        meter: ruum_core::usage::Meter::EgressBytes,
        quantity: 1,
        at: ruum_core::now(),
    };
    services.apps.usage().record(event).await.unwrap();
    services.usage.flush().await;
    let capped = UsageService::new(UsageParts::new(store), services.apps.clone()).with_caps(|_| {
        let space = MeterCaps {
            egress_bytes: Some(1),
            ..MeterCaps::OFF
        };
        UsageCaps {
            space,
            ..UsageCaps::OFF
        }
    });
    // Only the level: the state of the called app is put back, so the cap alone answers.
    capped.enforce(ruum_core::now()).await.unwrap();
    let open = services.usage.clone();
    open.enforce(ruum_core::now()).await.unwrap();
    services.usage = std::sync::Arc::new(capped);
    let core = RuntimeApiService::new(&services);
    let a = core.call_api(&question).await.unwrap();
    assert!(matches!(a, ApiCallAnswer::OverLimit), "{a:?}");
    // Nor does the calling app serve: it gets no token for its binding (card TRASHSTOP).
    assert!(core.serving(&question.caller).await.unwrap().is_none());
    services.usage = open;
    let core = RuntimeApiService::new(&services);
    let a = core.call_api(&question).await.unwrap();
    assert!(
        matches!(
            a,
            ApiCallAnswer::Starting { .. } | ApiCallAnswer::Allowed { .. }
        ),
        "{a:?}"
    );
}

/// Two core replicas (Kimi review of LIMITS-3, round 3, finding 2): the runtime API's
/// questions of one held call may reach either replica. Both read the same stores and tenant
/// keys, and each has its own rate windows and taken marks (as two processes). The call's
/// questions alternate between the replicas, with a rate of 1 per replica: only the first
/// question counts. Both replicas give the same next mark for a mark, each takes a mark once,
/// and a mark taken on both counts on both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_call_goes_on_across_core_replicas() {
    use ruum_core::apps::call_rates::AppCallLimiter;
    use ruum_core::apps::call_rates::held::HeldCallMark;
    use ruum_core::apps::runtime_api::RuntimeApiService;
    use ruum_core::apps::runtime_api::wire::{ApiCallAnswer, ApiCallQuery, Caller};
    use ruum_core::identity::app_sign_in::AppEnv;
    let c = cold_world(Caps::default()).await;
    let (sa, _, _) = sandbox_scene(&c).await;
    let w = &c.w;
    c.driver.set_delay(Duration::from_secs(30));
    let mut sa_services = w.state.services.clone();
    sa_services.app_calls = Arc::new(AppCallLimiter::new(1));
    let mut sb_services = w.state.services.clone();
    sb_services.app_calls = Arc::new(AppCallLimiter::new(1));
    let a = RuntimeApiService::new(&sa_services);
    let b = RuntimeApiService::new(&sb_services);
    let question = |held: Option<HeldCallMark>| ApiCallQuery {
        caller: Caller {
            tenant_id: sa.tenant,
            app_id: sa.app,
            principal: sa.app.0,
            deployment_id: sa.live,
            environment: AppEnv::Live,
        },
        binding: "orders".into(),
        api: "api".into(),
        delegation: None,
        status_after: true,
        held,
    };
    let starting = |a: ApiCallAnswer, what: &str| match a {
        ApiCallAnswer::Starting { held: Some(m) } => m,
        other => panic!("{what}: {other:?}"),
    };
    // The first check counts on replica a (1 of 1).
    let first = starting(a.call_api(&question(None)).await.unwrap(), "the first");
    // The chain alternates b, a, b, a, b: no question counts on either replica.
    let mut marks = vec![first.clone()];
    for i in 0..5 {
        let core = if i % 2 == 0 { &b } else { &a };
        let last = marks.last().unwrap().clone();
        let next = starting(
            core.call_api(&question(Some(last))).await.unwrap(),
            &format!("question {i} with the mark"),
        );
        marks.push(next);
    }
    // Replica a never took the first mark: it takes it once and gives the same next mark as
    // replica b gave.
    let again = starting(
        a.call_api(&question(Some(first.clone()))).await.unwrap(),
        "the first mark on a",
    );
    assert!(again == marks[1], "both replicas give the same next mark");
    // Taken on both replicas: it counts on each, and both rates are used up.
    let a2 = a.call_api(&question(Some(first.clone()))).await.unwrap();
    assert!(
        matches!(a2, ApiCallAnswer::RateLimited { .. }),
        "the first mark again on a: {a2:?}"
    );
    starting(
        b.call_api(&question(Some(first.clone()))).await.unwrap(),
        "the first mark again on b (counts: 1 of 1)",
    );
    let b2 = b.call_api(&question(Some(first))).await.unwrap();
    assert!(
        matches!(b2, ApiCallAnswer::RateLimited { .. }),
        "the first mark a third time on b: {b2:?}"
    );
    // The held call goes on with its last mark on either replica.
    let last = marks.last().unwrap().clone();
    starting(
        a.call_api(&question(Some(last))).await.unwrap(),
        "the held call on a with its last mark",
    );
}

/// Card SBX-2 (finding S-6): a held call connects only to an address that the core gave a moment
/// ago. The called app's sandbox runs at an address that does not listen; it ends, the app runs
/// again at another address, and the old address goes to a sandbox of another tenant that
/// listens. The call reaches the app's new address and never the stranger, which would get its
/// body and its `Ruum-User`. One audit record and one row, as for any call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_call_never_connects_to_an_address_that_moved() {
    let c = cold_world(Caps::default()).await;
    let (sa, sb, _) = sandbox_scene(&c).await;
    let w = &c.w;
    // Bound, so no other server of the tests gets the port, but it refuses connections until it
    // listens.
    let old = tokio::net::TcpSocket::new_v4().unwrap();
    old.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let old_port = old.local_addr().unwrap().port();
    *c.ports.run.lock().unwrap() = Some((old_port, tokio::spawn(async {})));
    let moved = async {
        // Held at the old address.
        let end = Instant::now() + Duration::from_secs(10);
        while w.rt.limiter.held_calls() < 1 {
            assert!(Instant::now() < end, "the call was not held");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (new, port) = accepting(c.ports.hits.clone()).await;
        *c.ports.run.lock().unwrap() = Some((port, new));
        // Past the time for which an answer of the core counts, the stranger listens.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let strangers = Arc::new(AtomicUsize::new(0));
        let l = old.listen(16).unwrap();
        let n = strangers.clone();
        let task = tokio::spawn(async move {
            while l.accept().await.is_ok() {
                n.fetch_add(1, Ordering::SeqCst);
            }
        });
        tokio::time::sleep(Duration::from_millis(700)).await;
        task.abort();
        strangers.load(Ordering::SeqCst)
    };
    let (r, strangers) = tokio::join!(w.send(call(w, &sa, "/moved")), moved);
    let r = r.unwrap();
    assert_eq!(
        strangers, 0,
        "a call went to the address of another sandbox"
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(c.ports.hits(), 1);
    assert_eq!(w.rt.limiter.held_calls(), 0);
    assert_eq!(call_rows(w, &sb, &sa).await, vec![Some(200)]);
    assert_eq!(targeting(&hops(w, &sa, None).await, sb.app).len(), 1);
}

/// Card SBX-2 (finding S-6): also the first connection of a call. The core gives the address
/// before the gateway reads the caller's body, and the caller decides how long that takes: here
/// the app's address moves meanwhile, and the old one listens as another sandbox.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_with_a_slow_body_never_connects_to_an_address_that_moved() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let c = cold_world(Caps::default()).await;
    let (sa, _, _) = sandbox_scene(&c).await;
    let w = &c.w;
    let strangers = Arc::new(AtomicUsize::new(0));
    let (old, old_port) = accepting(strangers.clone()).await;
    *c.ports.run.lock().unwrap() = Some((old_port, tokio::spawn(async {})));
    let token = w.token_for(&sa, sa.live, Env::Live);
    let from = w.source_for(&token).expect("the caller's sandbox address");
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(std::net::SocketAddr::new(from, 0)).unwrap();
    let mut s = socket.connect(w.runtime).await.unwrap();
    s.write_all(
        format!(
            "POST /slow HTTP/1.1\r\nhost: orders.api.{INTERNAL_HOST}\r\nauthorization: Bearer {token}\r\n\
             content-length: 4\r\nconnection: close\r\n\r\nab"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (new, port) = accepting(c.ports.hits.clone()).await;
    *c.ports.run.lock().unwrap() = Some((port, new));
    tokio::time::sleep(Duration::from_millis(900)).await;
    s.write_all(b"cd").await.unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).await.unwrap();
    old.abort();
    assert_eq!(
        strangers.load(Ordering::SeqCst),
        0,
        "a call went to the address of another sandbox"
    );
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert_eq!(c.ports.hits(), 1);
}

/// Card SBX-2 (finding S-6, its review): the address of an ended sandbox is usually silent, it does
/// not refuse. One try to connect must not wait there until the address is another tenant's: the
/// call's first try starts while the old address drops every SYN; the app moves, and 2.5 s later
/// the old address takes connections as a stranger's. The call gives the try up after a second,
/// asks the core again and reaches the app; the stranger gets no request.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_call_does_not_wait_for_a_silent_address_that_moved() {
    use tokio::io::AsyncReadExt;
    let c = cold_world(Caps::default()).await;
    let (sa, sb, _) = sandbox_scene(&c).await;
    let w = &c.w;
    // A listener with a full queue: the kernel drops each new SYN.
    let old = tokio::net::TcpSocket::new_v4().unwrap();
    old.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let old_addr = old.local_addr().unwrap();
    let l = old.listen(1).unwrap();
    let mut fill = Vec::new();
    while let Ok(s) = tokio::time::timeout(
        Duration::from_millis(300),
        tokio::net::TcpStream::connect(old_addr),
    )
    .await
    {
        fill.push(s.unwrap());
        assert!(fill.len() < 16, "the queue does not fill");
    }
    *c.ports.run.lock().unwrap() = Some((old_addr.port(), tokio::spawn(async {})));
    let moved = async {
        // The call's own try is on its way to the old address.
        let end = Instant::now() + Duration::from_secs(10);
        while !connecting_to(old_addr.port()) {
            assert!(Instant::now() < end, "the call did not try the old address");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (new, port) = accepting(c.ports.hits.clone()).await;
        *c.ports.run.lock().unwrap() = Some((port, new));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        // The stranger takes connections; the filling ones send nothing.
        drop(fill);
        let requests = Arc::new(AtomicUsize::new(0));
        let n = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let n = n.clone();
                tokio::spawn(async move {
                    if s.read(&mut [0u8; 1]).await.is_ok_and(|got| got > 0) {
                        n.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        // Longer than the kernel's next tries of a SYN that still waits (after 3 s in all).
        tokio::time::sleep(Duration::from_millis(2000)).await;
        task.abort();
        requests.load(Ordering::SeqCst)
    };
    let (r, strangers) = tokio::join!(w.send(call(w, &sa, "/silent")), moved);
    assert_eq!(
        strangers, 0,
        "a call went to the address of another sandbox"
    );
    let r = r.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(c.ports.hits(), 1);
    assert_eq!(w.rt.limiter.held_calls(), 0);
    assert_eq!(call_rows(w, &sb, &sa).await, vec![Some(200)]);
}

/// Whether a socket of this network namespace waits for the answer to its SYN to
/// 127.0.0.1:`port` (`/proc/net/tcp`, state 02).
#[cfg(target_os = "linux")]
fn connecting_to(port: u16) -> bool {
    let to = format!("0100007F:{port:04X}");
    std::fs::read_to_string("/proc/net/tcp")
        .unwrap()
        .lines()
        .any(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() > 3 && f[2] == to && f[3] == "02"
        })
}

/// A server on a port of its own that answers each request `200 ok`, counting the connections in
/// `hits`; its task and its port.
async fn accepting(hits: Arc<AtomicUsize>) -> (tokio::task::JoinHandle<()>, u16) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            hits.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });
    (task, port)
}
