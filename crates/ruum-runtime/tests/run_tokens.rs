//! The workload token of each run on the Docker driver (card RT-TOKEN, backlog T-277): the
//! first start and a wake write a token made now before the container starts, a running service
//! gets a new token before its token is old, a run that scaled to zero, a stopped run and a run
//! of a deployment that no longer serves get none, and a deployment that no longer serves
//! starts no run. The token file on the engine's host is the one the
//! sandbox reads (`/var/run/ruum/token`, a read-only bind of it).

mod common;

use common::{Harness, engine_or_skip, new_usage};
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::program::{self, Step, token_sha};
use ruum_core::runtime::redact::REDACTED;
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

/// The tests of this file one at a time: each harness removes every test container at its start.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

/// Every line of the log holds no token of `tokens`, and the program's raw token lines
/// ([`Step::Token`]) are there as the redaction marker (independent Kimi review of RT-TOKEN,
/// finding 6: the program prints the token itself, not only its hash).
async fn assert_redacted(
    d: &DockerDriver,
    tenant: TenantId,
    id: InstanceId,
    tokens: &[String],
    markers: usize,
) {
    let logs = d.logs(tenant, id, None, 10_000).await.expect("logs");
    for t in tokens {
        assert!(
            logs.iter().all(|l| !l.text.contains(t.as_str())),
            "a token in the log"
        );
    }
    let seen = logs.iter().filter(|l| l.text == REDACTED).count();
    assert!(
        seen >= markers,
        "{seen} redacted token lines, want {markers}"
    );
}

/// A service spec of `identity` that prints its token and the token's hash, then serves.
fn spec_of(
    harness: &Harness,
    identity: WorkloadIdentity,
    stored: &str,
    idle: Duration,
) -> WorkloadSpec {
    WorkloadSpec {
        identity,
        kind: WorkloadKind::Service(ServiceSpec {
            port: 8080,
            health: None,
            idle_timeout: Some(idle),
        }),
        image: harness.push(&identity).expect("fixture image"),
        command: program::command(&[Step::Token, Step::TokenSha, Step::Serve]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new(stored.to_owned()),
        limits: Limits {
            cpu_millis: 500,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 16 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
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
    let _serial = SERIAL.lock().await;
    let harness = Harness::start();
    let mut cfg = harness.config();
    cfg.token_renew_after = RENEW;
    let driver = harness
        .driver_with(cfg, new_usage(), Arc::new(NoEgress))
        .await;
    let clock = Arc::new(AtomicI64::new(1_000));
    let tokens = Arc::new(TestRunTokens::new(clock));
    assert!(driver.set_run_tokens(tokens.clone()));
    let identity = identity();
    let tenant = identity.tenant;
    let stored = format!("wt_{}", uuid::Uuid::now_v7().simple());
    let s = driver
        .start(spec_of(&harness, identity, &stored, Duration::from_secs(5)))
        .await
        .expect("start");
    // The first run starts with a token made at its start, not the spec's (independent Kimi
    // review of RT-TOKEN, finding 3).
    let first = tokens.minted();
    assert_eq!(
        first.len(),
        1,
        "the first start takes a token of the source"
    );
    wait_line(&driver, tenant, s.id, &token_sha(&first[0])).await;
    assert_redacted(
        &driver,
        tenant,
        s.id,
        &[stored.clone(), first[0].clone()],
        1,
    )
    .await;

    // A live run: a new token once its token is RENEW old (kept awake past its idle time).
    keep_awake(&driver, tenant, s.id, RENEW * 3).await;
    let renewed = tokens.minted();
    assert!(renewed.len() > 1, "a live run renewed no token");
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

    // A wake while the deployment no longer serves starts no run (independent Kimi review of
    // RT-TOKEN, finding 4); the instance stays scaled to zero.
    tokens.serving.store(false, Ordering::SeqCst);
    assert!(
        driver.wake(tenant, s.id).await.is_err(),
        "a wake of a deployment that no longer serves"
    );
    assert_eq!(
        driver.status(tenant, s.id).await.expect("status").state,
        InstanceState::ScaledToZero
    );
    tokens.serving.store(true, Ordering::SeqCst);

    // The wake: a fresh token in the file before the program reads it, redacted in the log.
    driver.wake(tenant, s.id).await.expect("wake");
    let minted = tokens.minted();
    assert_eq!(minted.len(), parked + 1, "one fresh token for the new run");
    let fresh = minted.last().unwrap().clone();
    assert_eq!(token_file(&harness, s.id), fresh);
    wait_line(&driver, tenant, s.id, &token_sha(&fresh)).await;
    let all: Vec<String> = std::iter::once(stored.clone()).chain(minted).collect();
    assert_redacted(&driver, tenant, s.id, &all, 2).await;

    // Stopped: no renewal any more.
    driver.stop(tenant, s.id).await.expect("stop");
    let stopped = tokens.minted().len();
    tokio::time::sleep(RENEW * 2).await;
    assert_eq!(tokens.minted().len(), stopped, "a stopped run renewed");
}

/// A renewal of an earlier run that is still waiting for the source never holds up the next
/// run's renewals; the driver gives the source up after 10 s, and the end of that renewal
/// changes nothing for the next run (Kimi review of RT-TOKEN, finding 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_renewal_of_an_earlier_run_changes_nothing() {
    if !engine_or_skip("run tokens") {
        return;
    }
    let _serial = SERIAL.lock().await;
    let harness = Harness::start();
    let mut cfg = harness.config();
    cfg.token_renew_after = RENEW;
    let driver = harness
        .driver_with(cfg, new_usage(), Arc::new(NoEgress))
        .await;
    let tokens = Arc::new(TestRunTokens::new(Arc::new(AtomicI64::new(1_000))));
    assert!(driver.set_run_tokens(tokens.clone()));
    let identity = identity();
    let tenant = identity.tenant;
    let stored = format!("wt_{}", uuid::Uuid::now_v7().simple());
    let s = driver
        .start(spec_of(&harness, identity, &stored, Duration::from_secs(5)))
        .await
        .expect("start");
    let first = tokens.minted();
    assert_eq!(first.len(), 1, "the start's token");
    // The first run's renewal waits at the source.
    tokens.hold_next.store(true, Ordering::SeqCst);
    wait_line(&driver, tenant, s.id, &token_sha(&first[0])).await;
    keep_awake(&driver, tenant, s.id, RENEW * 2).await;
    assert_eq!(tokens.minted(), first, "the held mint answered");
    assert_eq!(token_file(&harness, s.id), first[0]);
    wait_state(&driver, tenant, s.id, InstanceState::ScaledToZero).await;
    // The second run: a fresh token, and its own renewals while the first run's still waits.
    driver.wake(tenant, s.id).await.expect("wake");
    assert_eq!(tokens.minted().len(), 2);
    keep_awake(&driver, tenant, s.id, RENEW * 3).await;
    let before = tokens.minted();
    assert!(
        before.len() >= 3,
        "the second run renewed nothing: {before:?}"
    );
    assert_eq!(token_file(&harness, s.id), *before.last().unwrap());
    // The first run's renewal ends (the driver gives the source 10 s): the second run's
    // renewals go on, and no token of the first run's renewal is ever written.
    let deadline = Instant::now() + Duration::from_secs(12) + RENEW * 2;
    while Instant::now() < deadline {
        d_touch(&driver, tenant, s.id).await;
        assert!(
            !token_file(&harness, s.id).contains("-held-"),
            "a token of the earlier run's renewal was written"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let after = tokens.minted();
    assert!(
        after.iter().all(|t| !t.contains("-held-")),
        "the held mint was not given up"
    );
    assert!(
        after.len() >= before.len() + 4,
        "the renewals of the second run stopped: {} then {}",
        before.len(),
        after.len()
    );
    tokens.release.notify_one();
    driver.stop(tenant, s.id).await.expect("stop");
}

async fn d_touch(d: &DockerDriver, tenant: TenantId, id: InstanceId) {
    d.touch(tenant, id).await.expect("touch");
}

/// Quick wakes keep a token made moments before (independent Kimi review of RT-TOKEN, finding
/// 2): the source is asked at each run start (a deployment that no longer serves starts no
/// run), but a token younger than the renewal interval stays, so wakes do not pile up valid
/// tokens past the ones the redactors keep. Every token the program saw stays redacted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quick_wake_keeps_the_fresh_token() {
    if !engine_or_skip("run tokens") {
        return;
    }
    let _serial = SERIAL.lock().await;
    let harness = Harness::start();
    let mut cfg = harness.config();
    cfg.token_renew_after = Duration::from_secs(60);
    let driver = harness
        .driver_with(cfg, new_usage(), Arc::new(NoEgress))
        .await;
    let tokens = Arc::new(TestRunTokens::new(Arc::new(AtomicI64::new(1_000))));
    assert!(driver.set_run_tokens(tokens.clone()));
    let identity = identity();
    let tenant = identity.tenant;
    let stored = format!("wt_{}", uuid::Uuid::now_v7().simple());
    let s = driver
        .start(spec_of(&harness, identity, &stored, Duration::from_secs(1)))
        .await
        .expect("start");
    let first = tokens.minted();
    assert_eq!(first.len(), 1);
    wait_line(&driver, tenant, s.id, &token_sha(&first[0])).await;
    for wake in 1..=3usize {
        wait_state(&driver, tenant, s.id, InstanceState::ScaledToZero).await;
        driver.wake(tenant, s.id).await.expect("wake");
        assert_eq!(
            tokens.minted().len(),
            1 + wake,
            "each start asks the source"
        );
        assert_eq!(
            token_file(&harness, s.id),
            first[0],
            "a token made moments before stays"
        );
    }
    let all: Vec<String> = std::iter::once(stored).chain(tokens.minted()).collect();
    assert_redacted(&driver, tenant, s.id, &all, 1).await;
    driver.stop(tenant, s.id).await.expect("stop");
}

/// Independent Kimi re-check of RT-TOKEN, finding 1: a wake whose token file cannot be written
/// fails and leaves the instance scaled to zero; the token it could not write does not count as
/// fresh, so the next wake writes a token of the source before the run starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_after_a_failed_token_write_writes_a_new_token() {
    use std::os::unix::fs::PermissionsExt;
    if !engine_or_skip("run tokens") {
        return;
    }
    if nix_is_root() {
        eprintln!("a_wake_after_a_failed_token_write_writes_a_new_token: not run as root");
        return;
    }
    let _serial = SERIAL.lock().await;
    let harness = Harness::start();
    let mut cfg = harness.config();
    cfg.token_renew_after = RENEW;
    let driver = harness
        .driver_with(cfg, new_usage(), Arc::new(NoEgress))
        .await;
    let tokens = Arc::new(TestRunTokens::new(Arc::new(AtomicI64::new(1_000))));
    assert!(driver.set_run_tokens(tokens.clone()));
    let identity = identity();
    let tenant = identity.tenant;
    let stored = format!("wt_{}", uuid::Uuid::now_v7().simple());
    let s = driver
        .start(spec_of(&harness, identity, &stored, Duration::from_secs(1)))
        .await
        .expect("start");
    let first = tokens.minted();
    wait_line(&driver, tenant, s.id, &token_sha(&first[0])).await;
    wait_state(&driver, tenant, s.id, InstanceState::ScaledToZero).await;
    // The token in the file is no longer fresh: a wake writes a new one.
    tokio::time::sleep(RENEW + Duration::from_secs(1)).await;
    let written = token_file(&harness, s.id);
    let file = harness
        .state_dir
        .join(s.id.0.simple().to_string())
        .join("token");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert!(
        driver.wake(tenant, s.id).await.is_err(),
        "a wake whose token was not written"
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        driver.status(tenant, s.id).await.expect("status").state,
        InstanceState::ScaledToZero
    );
    assert_eq!(token_file(&harness, s.id), written);
    let before = tokens.minted().len();
    driver.wake(tenant, s.id).await.expect("wake");
    let minted = tokens.minted();
    assert_eq!(minted.len(), before + 1, "this wake asked the source");
    let last = minted.last().unwrap().clone();
    assert_eq!(
        token_file(&harness, s.id),
        last,
        "the next wake writes a new token"
    );
    wait_line(&driver, tenant, s.id, &token_sha(&last)).await;
    driver.stop(tenant, s.id).await.expect("stop");
}

/// Whether the tests run as root (who can write a read-only file).
fn nix_is_root() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}
