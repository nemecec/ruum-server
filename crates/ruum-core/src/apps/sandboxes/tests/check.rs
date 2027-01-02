//! A start that is kept from visitors until it is healthy (card W-3f1, [`super::super::check`]), on
//! the memory store and on Postgres. What is recorded of it: `rollback/tests/start_check.rs`.

use super::trash::{Trash, in_memory, in_postgres, on_both};
use super::*;
use crate::apps::deployments::runs::Rounds;
use crate::apps::sandboxes::check::{HeldStart, Hold, LiveNow, Tried};

const WAIT: Duration = Duration::from_secs(20);
const SETTLED: Duration = Duration::from_millis(100);

/// Replica `n` whose instances run `steps` and have a health check. The lease is short, so a held
/// start asks the gate often.
fn replica(t: &Trash, n: usize, steps: &'static [&'static str]) -> SandboxDirectory {
    let spec: SpecMaker = Arc::new(move |row: DeploymentRow| {
        let spec = Some(checked_spec(identity_of(&row), steps));
        Box::pin(async move { spec })
    });
    t.r.replica_of(n, spec)
        .with_lease(Duration::from_secs(1))
        .with_wait(Duration::from_millis(50))
}

async fn hold(d: &SandboxDirectory, row: &DeploymentRow, rounds: &Rounds) -> Box<HeldStart> {
    let q = query(row, AppEnv::Preview);
    let LiveNow::Free(free) = d.live_now(&q, None).await.unwrap() else {
        panic!("something runs");
    };
    let working = rounds.begin().unwrap();
    match d.hold_start(&q, row.clone(), free, working).await {
        Hold::Held(held) => held,
        _ => panic!("the slot is not free"),
    }
}

async fn slot(t: &Trash, row: &DeploymentRow) -> SandboxSlot {
    t.r.stores[0]
        .sandbox_slot(t.r.tenant, row.id, RecordEnv::Preview)
        .await
        .unwrap()
        .unwrap()
}

async fn nothing_left(t: &Trash, row: &DeploymentRow, rounds: &Rounds) {
    rounds.idle().await;
    assert!(t.running(row).await.is_empty());
    let slot = slot(t, row).await;
    assert_eq!((slot.instance, slot.pending), (None, None));
}

/// Waits until the instance of a start runs.
async fn started(t: &Trash, row: &DeploymentRow) {
    while t.running(row).await.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Every replica answers `starting` while the start is held, a second check finds the slot taken, and
/// the same instance serves after it.
async fn a_held_start_serves_only_when_healthy(t: Trash) {
    let row = t.r.row().await;
    let q = query(&row, AppEnv::Preview);
    let (a, b) = (
        replica(&t, 0, &["sleep:1500", "serve"]),
        replica(&t, 1, &["serve"]),
    );
    let rounds = Rounds::default();
    let held = hold(&a, &row, &rounds).await;
    assert_eq!(b.live_now(&q, None).await.unwrap(), LiveNow::Busy);
    let run = tokio::spawn(held.run(WAIT, SETTLED));
    started(&t, &row).await;
    let made = t.running(&row).await;
    for d in [&a, &b] {
        assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::Starting);
        assert_eq!(slot(&t, &row).await.instance, None);
    }
    assert_eq!(run.await.unwrap(), Tried::Healthy);
    assert_eq!(slot(&t, &row).await.instance, Some(made[0].0));
    assert_eq!(
        b.live_now(&q, None).await.unwrap(),
        LiveNow::Healthy(made[0])
    );
    for d in [&a, &b] {
        while d.upstream(&q).await.unwrap() == UpstreamAnswer::Starting {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(matches!(
            d.upstream(&q).await.unwrap(),
            UpstreamAnswer::Ready { .. }
        ));
    }
    assert_eq!((t.running(&row).await, t.r.starts()), (made, 1));
}

/// An app that goes to the trash while the start runs: no result, and nothing is left.
async fn the_trash_ends_a_held_start(t: Trash) {
    let row = t.r.row().await;
    let d = replica(&t, 0, &["sleep:60000", "serve"]);
    let rounds = Rounds::default();
    let run = tokio::spawn(hold(&d, &row, &rounds).await.run(WAIT, SETTLED));
    started(&t, &row).await;
    t.trash().await;
    assert!(matches!(run.await.unwrap(), Tried::Lost(_)));
    nothing_left(&t, &row, &rounds).await;
    let q = query(&row, AppEnv::Preview);
    assert_eq!(d.live_now(&q, None).await.unwrap(), LiveNow::Busy);
}

/// A space that reaches its cap while the start runs.
async fn a_cap_ends_a_held_start(t: Trash) {
    let row = t.r.row().await;
    let d = replica(&t, 0, &["sleep:60000", "serve"]);
    let rounds = Rounds::default();
    let run = tokio::spawn(hold(&d, &row, &rounds).await.run(WAIT, SETTLED));
    started(&t, &row).await;
    t.cap(|_| true);
    assert_eq!(run.await.unwrap(), Tried::NoVerdict("over_cap"));
    nothing_left(&t, &row, &rounds).await;
    let q = query(&row, AppEnv::Preview);
    assert_eq!(d.live_now(&q, None).await.unwrap(), LiveNow::OverLimit);
}

/// A held start that is dropped, before or while it runs, gives everything back.
async fn a_dropped_start_leaves_nothing(t: Trash) {
    let row = t.r.row().await;
    let d = replica(&t, 0, &["sleep:60000", "serve"]);
    let rounds = Rounds::default();
    drop(hold(&d, &row, &rounds).await);
    nothing_left(&t, &row, &rounds).await;
    assert_eq!(t.r.starts(), 0);
    let run = tokio::spawn(hold(&d, &row, &rounds).await.run(WAIT, SETTLED));
    started(&t, &row).await;
    run.abort();
    let _ = run.await;
    nothing_left(&t, &row, &rounds).await;
}

on_both!(
    a_held_start_serves_only_when_healthy,
    the_trash_ends_a_held_start,
    a_cap_ends_a_held_start,
    a_dropped_start_leaves_nothing,
);

/// A start that is cut off while the runtime still makes the instance: the cleanup waits for the
/// runtime, and then stops what it made.
#[tokio::test]
async fn a_late_instance_is_stopped_too() {
    let t = in_memory().await;
    let row = t.r.row().await;
    let d = replica(&t, 0, &["serve"]);
    let rounds = Rounds::default();
    t.r.driver.hold_first.store(true, Ordering::SeqCst);
    let run = tokio::spawn(hold(&d, &row, &rounds).await.run(WAIT, SETTLED));
    t.r.driver.entered.notified().await;
    run.abort();
    let _ = run.await;
    assert!(slot(&t, &row).await.pending.is_some(), "freed too early");
    t.r.driver.release.notify_one();
    nothing_left(&t, &row, &rounds).await;
    assert_eq!(t.r.starts(), 1);
}

/// A request that waits for a start which another process holds longer than a flight lasts gets
/// `starting`, not `not_running`.
#[tokio::test]
async fn a_request_outlasts_a_held_start() {
    let t = in_memory().await;
    let row = t.r.row().await;
    let d = replica(&t, 0, &["sleep:60000", "serve"]);
    let rounds = Rounds::default();
    let held = hold(&d, &row, &rounds).await;
    let key = (t.r.tenant, row.id, Environment::Preview);
    let now = tokio::time::Instant::now();
    let (flight, started) = d.inner.acquire(key, None, &row, now).await;
    assert!(matches!(flight, Flight::Later));
    assert!(started.is_none());
    drop(held);
}
