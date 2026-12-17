//! The workload token of each run on the Docker driver (card RT-TOKEN, backlog T-277): a wake
//! writes a token made now before the container starts again, a running service gets a new
//! token before its token is old, and a run that scaled to zero, a stopped run and a run of a
//! deployment that no longer serves get none. The token file on the engine's host is the one the
//! sandbox reads (`/var/run/ruum/token`, a read-only bind of it).

mod common;

use common::{Harness, engine_or_skip, new_usage};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::program::{self, Step, token_sha};
use ruum_core::runtime::run_tokens::TestRunTokens;
use ruum_core::runtime::{
    Environment, InstanceId, InstanceState, Limits, RuntimeDriver, SecretValue, ServiceSpec,
    WorkloadIdentity, WorkloadKind, WorkloadSpec,
};
use ruum_runtime::{DockerDriver, NoEgress};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

const RENEW: Duration = Duration::from_secs(2);

fn token_file(h: &Harness, id: InstanceId) -> String {
    std::fs::read_to_string(h.state_dir.join(id.0.simple().to_string()).join("token"))
        .expect("the token file")
}

async fn wait_state(d: &DockerDriver, tenant: TenantId, id: InstanceId, want: InstanceState) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let s = d.status(tenant, id).await.expect("status").state;
        if s == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the state stayed {s:?}, want {want:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until the log holds `line`.
async fn wait_line(d: &DockerDriver, tenant: TenantId, id: InstanceId, line: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let logs = d.logs(tenant, id, None, 10_000).await.expect("logs");
        if logs.iter().any(|l| l.text == line) {
            return;
        }
        assert!(Instant::now() < deadline, "no line {line}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Touches the service for `how_long` (keeps it awake past its idle time).
async fn keep_awake(d: &DockerDriver, tenant: TenantId, id: InstanceId, how_long: Duration) {
    let until = Instant::now() + how_long;
    while Instant::now() < until {
        d.touch(tenant, id).await.expect("touch");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_run_gets_a_fresh_token_and_only_a_live_run_renews() {
    if !engine_or_skip("run tokens") {
        return;
    }
    let harness = Harness::start();
    let mut cfg = harness.config();
    cfg.token_renew_after = RENEW;
    let driver = harness
        .driver_with(cfg, new_usage(), Arc::new(NoEgress))
        .await;
    let clock = Arc::new(AtomicI64::new(1_000));
    let tokens = Arc::new(TestRunTokens::new(clock));
    assert!(driver.set_run_tokens(tokens.clone()));
    let identity = WorkloadIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: uuid::Uuid::now_v7(),
        environment: Environment::Live,
    };
    let tenant = identity.tenant;
    let stored = format!("wt_{}", uuid::Uuid::now_v7().simple());
    let spec = WorkloadSpec {
        identity,
        kind: WorkloadKind::Service(ServiceSpec {
            port: 8080,
            health: None,
            idle_timeout: Some(Duration::from_secs(5)),
        }),
        image: harness.push(&identity).expect("fixture image"),
        command: program::command(&[Step::TokenSha, Step::Serve]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new(stored.clone()),
        limits: Limits {
            cpu_millis: 500,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 16 * 1024 * 1024,
        },
        routes: Vec::new(),
    };
    let s = driver.start(spec).await.expect("start");
    wait_line(&driver, tenant, s.id, &token_sha(&stored)).await;

    // A live run: a new token once its token is RENEW old (kept awake past its idle time).
    keep_awake(&driver, tenant, s.id, RENEW * 3).await;
    let renewed = tokens.minted();
    assert!(!renewed.is_empty(), "a live run renewed no token");
    assert_eq!(token_file(&harness, s.id), *renewed.last().unwrap());

    // A run of a deployment that no longer serves gets none: the file keeps its token.
    tokens.serving.store(false, Ordering::SeqCst);
    let kept = token_file(&harness, s.id);
    keep_awake(&driver, tenant, s.id, RENEW * 2).await;
    assert_eq!(token_file(&harness, s.id), kept);
    assert_eq!(tokens.minted().len(), renewed.len());
    tokens.serving.store(true, Ordering::SeqCst);

    // Scaled to zero: no run, no renewal.
    wait_state(&driver, tenant, s.id, InstanceState::ScaledToZero).await;
    let parked = tokens.minted().len();
    tokio::time::sleep(RENEW * 2).await;
    assert_eq!(
        tokens.minted().len(),
        parked,
        "a run that scaled to zero renewed"
    );

    // The wake: a fresh token in the file before the program reads it, redacted in the log.
    driver.wake(tenant, s.id).await.expect("wake");
    let minted = tokens.minted();
    assert_eq!(minted.len(), parked + 1, "one fresh token for the new run");
    let fresh = minted.last().unwrap().clone();
    wait_line(&driver, tenant, s.id, &token_sha(&fresh)).await;
    let logs = driver.logs(tenant, s.id, None, 10_000).await.expect("logs");
    for t in std::iter::once(&stored).chain(minted.iter()) {
        assert!(
            logs.iter().all(|l| !l.text.contains(t.as_str())),
            "a token in the log"
        );
    }

    // Stopped: no renewal any more.
    driver.stop(tenant, s.id).await.expect("stop");
    let stopped = tokens.minted().len();
    tokio::time::sleep(RENEW * 2).await;
    assert_eq!(tokens.minted().len(), stopped, "a stopped run renewed");
}
