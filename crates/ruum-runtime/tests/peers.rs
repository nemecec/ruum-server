//! The Docker driver's record of its sandboxes' addresses (card RT-GATE, backlog T-252), on a
//! real engine: the runtime API's caller network check asks it (through the core) which sandbox
//! a peer address belongs to.
//!
//! - Each running container answers with its own tenant, app, deployment, environment and
//!   instance, at the address the engine gave it on its app network; another address is
//!   unknown.
//! - The race of card RT-GATE 3: an ended run leaves the record **before** its address can be
//!   given to another sandbox. While a stop runs, every time the engine already reports the
//!   container stopped (or gone), the record no longer holds its address. A scale to zero is
//!   the same.

mod common;

use common::{Harness, docker, engine_or_skip, new_usage};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::program::{self, Step};
use ruum_core::runtime::{
    Environment, InstanceId, InstanceState, Limits, PeerBook, PeerLookup, RuntimeDriver,
    SecretValue, ServiceSpec, WorkloadIdentity, WorkloadKind, WorkloadSpec,
};
use ruum_runtime::DockerDriver;
use std::net::IpAddr;
use std::time::{Duration, Instant};

fn identity() -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
        environment: Environment::Live,
    }
}

fn spec(h: &Harness, identity: WorkloadIdentity, idle: Option<Duration>) -> WorkloadSpec {
    WorkloadSpec {
        identity,
        kind: WorkloadKind::Service(ServiceSpec {
            port: 8080,
            health: None,
            idle_timeout: idle,
        }),
        image: h.push(&identity).expect("fixture image"),
        command: program::command(&[Step::Serve]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new(format!("wt_{}", uuid::Uuid::now_v7().simple())),
        limits: Limits {
            cpu_millis: 500,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 16 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
    }
}

/// The harness removes every test container at its start and end, so the tests of this file run
/// one at a time (held for the whole test; the harness drops before the guard).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn wait_state(d: &DockerDriver, tenant: TenantId, id: InstanceId, want: InstanceState) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let s = d.status(tenant, id).await.expect("status").state;
        if s == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "never {want:?}: still {s:?} after 60 s"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The engine's view of a container: whether it runs, and its address on its one network.
fn engine_view(container: &str) -> (bool, Option<IpAddr>) {
    match docker(&[
        "inspect",
        "--format",
        "{{.State.Running}} {{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
        container,
    ]) {
        Ok(out) => {
            let mut parts = out.split_whitespace();
            let running = parts.next() == Some("true");
            let ip = parts.next().and_then(|a| a.parse().ok());
            (running, ip)
        }
        // Gone: not running, no address.
        Err(_) => (false, None),
    }
}

/// The address the engine gave a running instance, waiting for the driver to record it.
async fn address_of(d: &DockerDriver, id: InstanceId) -> IpAddr {
    let c = d.container_of(id).expect("a container");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let (true, Some(ip)) = engine_view(&c)
            && matches!(d.recorded_peer(ip), PeerLookup::Sandbox(p) if p.instance == id)
        {
            return ip;
        }
        assert!(
            Instant::now() < deadline,
            "the driver did not record the address of a running container"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Polls while `ending` runs: whenever the engine reports the container not running (or gone),
/// the driver's record must already be without its address. Returns how many such reads there
/// were (the test needs at least one to say anything).
async fn record_leaves_first(
    d: &DockerDriver,
    container: &str,
    ip: IpAddr,
    ending: tokio::task::JoinHandle<()>,
) -> usize {
    let mut checked = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        // The engine first, then the record: the record is read after the engine said
        // "stopped", so an entry here means the driver removed it later than the stop.
        let (running, _) = engine_view(container);
        let recorded = d.recorded_peer(ip);
        if !running {
            checked += 1;
            assert_eq!(
                recorded,
                PeerLookup::Unknown,
                "the engine already stopped the container, but the driver still records its address"
            );
            assert_eq!(d.peer(ip).await.expect("lookup"), PeerLookup::Unknown);
        }
        if ending.is_finished() && !running {
            break;
        }
        assert!(Instant::now() < deadline, "the run did not end within 60 s");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    ending.await.expect("the end of the run");
    checked
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_sandbox_answers_with_its_own_identity_and_leaves_before_its_address_goes() {
    if !engine_or_skip("peers") {
        return;
    }
    let _serial = SERIAL.lock().await;
    let h = Harness::start();
    let d = h.driver(new_usage()).await;
    let (ia, ib) = (identity(), identity());
    let a = d.start(spec(&h, ia, None)).await.expect("start A");
    let b = d.start(spec(&h, ib, None)).await.expect("start B");
    wait_state(&d, ia.tenant, a.id, InstanceState::Running).await;
    wait_state(&d, ib.tenant, b.id, InstanceState::Running).await;
    let (ip_a, ip_b) = (address_of(&d, a.id).await, address_of(&d, b.id).await);
    assert_ne!(ip_a, ip_b, "two apps never share an address");

    // Each address answers its own sandbox (the engine agrees), nothing else.
    for (ip, id, inst) in [(ip_a, ia, a.id), (ip_b, ib, b.id)] {
        match d.peer(ip).await.expect("lookup") {
            PeerLookup::Sandbox(p) => {
                assert_eq!(p.identity, id);
                assert_eq!(p.instance, inst);
            }
            other => panic!("the address of a running sandbox: {other:?}"),
        }
    }
    let nobody: IpAddr = "192.0.2.77".parse().unwrap();
    assert_eq!(d.peer(nobody).await.expect("lookup"), PeerLookup::Unknown);

    // The stop of A: the record leaves before the engine stops the container.
    let ca = d.container_of(a.id).expect("A's container");
    let stopping = {
        let d = d.clone();
        tokio::spawn(async move { d.stop(ia.tenant, a.id).await.expect("stop A") })
    };
    let reads = record_leaves_first(&d, &ca, ip_a, stopping).await;
    assert!(reads > 0, "the engine never showed A stopped");
    assert_eq!(d.peer(ip_a).await.expect("lookup"), PeerLookup::Unknown);
    // B is not touched.
    assert!(matches!(
        d.peer(ip_b).await.expect("lookup"),
        PeerLookup::Sandbox(p) if p.instance == b.id
    ));
    d.stop(ib.tenant, b.id).await.expect("stop B");
    assert_eq!(d.peer(ip_b).await.expect("lookup"), PeerLookup::Unknown);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_that_scales_to_zero_leaves_the_record_first() {
    if !engine_or_skip("peers") {
        return;
    }
    let _serial = SERIAL.lock().await;
    let h = Harness::start();
    let d = h.driver(new_usage()).await;
    let id = identity();
    let s = d
        .start(spec(&h, id, Some(Duration::from_secs(2))))
        .await
        .expect("start");
    wait_state(&d, id.tenant, s.id, InstanceState::Running).await;
    let ip = address_of(&d, s.id).await;
    let c = d.container_of(s.id).expect("a container");
    let scaling = {
        let d = d.clone();
        tokio::spawn(
            async move { wait_state(&d, id.tenant, s.id, InstanceState::ScaledToZero).await },
        )
    };
    let reads = record_leaves_first(&d, &c, ip, scaling).await;
    assert!(reads > 0, "the engine never showed the container stopped");
    // A wake records the (new) address of the new run again.
    d.wake(id.tenant, s.id).await.expect("wake");
    let again = address_of(&d, s.id).await;
    assert!(matches!(
        d.peer(again).await.expect("lookup"),
        PeerLookup::Sandbox(p) if p.instance == s.id && p.identity == id
    ));
    d.stop(id.tenant, s.id).await.expect("stop");
    assert_eq!(d.peer(again).await.expect("lookup"), PeerLookup::Unknown);
}
