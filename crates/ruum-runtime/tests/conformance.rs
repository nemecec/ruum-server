//! `ruum_core::runtime::conformance::run`, unchanged, against the Docker driver (card R-2a,
//! acceptance 1). `RUUM_RUNTIME_DRIVER=docker` (default) runs it with runc,
//! `RUUM_RUNTIME_DRIVER=runsc` with gVisor: then the engine must have the runtime `runsc`, or
//! the driver does not start and the test fails (never skips).

mod common;

use async_trait::async_trait;
use common::{Harness, LABEL, docker, engine_or_skip, new_usage, show};
use ruum_core::runtime::conformance::{self, DriverFixture, Outcome, Report, Timing};
use ruum_core::runtime::{ExitStatus, ImageRef, MemoryUsage, RuntimeDriver, WorkloadIdentity};
use std::sync::Arc;
use std::time::Duration;

struct Docker {
    harness: Harness,
    driver: Arc<dyn RuntimeDriver>,
    usage: Arc<MemoryUsage>,
}

#[async_trait]
impl DriverFixture for Docker {
    fn driver(&self) -> Arc<dyn RuntimeDriver> {
        self.driver.clone()
    }
    fn usage(&self) -> Arc<MemoryUsage> {
        self.usage.clone()
    }
    async fn program_image(&self, identity: &WorkloadIdentity) -> Result<ImageRef, String> {
        self.harness.push(identity)
    }
    fn timing(&self) -> Timing {
        Timing {
            idle_timeout: Duration::from_secs(4),
            health_interval: Duration::from_millis(500),
            job_timeout: Duration::from_secs(3),
            wait: Duration::from_secs(45),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_docker_driver_passes_the_conformance_suite() {
    if !engine_or_skip("conformance") {
        return;
    }
    let harness = Harness::start();
    let usage = new_usage();
    let driver = harness.driver(usage.clone()).await;
    let f = Docker {
        harness,
        driver,
        usage,
    };
    let report = run_suite(&f).await;
    show(&format!(
        "conformance [{}]\n{}",
        f.driver.name(),
        report.summary()
    ));
    report.assert_ok();
}

/// The memory case, by name.
const MEMORY_CASE: &str = "memory_limit_enforced";

/// Runs of the memory case before it fails (backlog T-281; the same rule as `sandbox.rs`
/// `MEMORY_RUNS`, card REL-1, backlog T-75).
const MEMORY_RUNS: usize = 3;

/// Every driver case of [`conformance::DRIVER_CASES`], in its order, with one difference: the
/// memory case follows the engine rule of `sandbox.rs` (backlog T-75, T-281). Docker on the
/// GitHub runner now and then ends a cgroup out-of-memory kill without its OOM flag and without
/// its `oom` event, so the driver can only see `Completed(137)`. The engine's `oom` events of
/// the tests decide such a run:
/// - the case passes: it passes (it checks the over-limit job AND the job within the limit);
/// - it fails with exactly `Completed(137)` for the job over its limit, and the engine sent an
///   `oom` event: it fails at once (the engine reported the kill and the driver missed it);
/// - the same failure without any `oom` event is the engine's lost report: the case runs again,
///   at most `MEMORY_RUNS` times, with a note each time;
/// - any other outcome is the case's outcome.
async fn run_suite(f: &dyn DriverFixture) -> Report {
    let at = conformance::DRIVER_CASES
        .iter()
        .position(|n| *n == MEMORY_CASE)
        .expect("the suite has the memory case");
    let mut report = conformance::run_cases(f, &conformance::DRIVER_CASES[..at]).await;
    report.cases.push(memory_case(f).await);
    let after = conformance::run_cases(f, &conformance::DRIVER_CASES[at + 1..]).await;
    report.cases.extend(after.cases);
    report
}

async fn memory_case(f: &dyn DriverFixture) -> conformance::CaseReport {
    // The case's own message for the lost report (`conformance.rs`, memory_limit_enforced). Any
    // change of that text makes every such run fail at once: the rule fails closed.
    let lost = format!(
        "a job over its memory limit ended with {:?}",
        ExitStatus::completed(137)
    );
    for run in 1..=MEMORY_RUNS {
        let since = unix_now().saturating_sub(1);
        let mut r = conformance::run_cases(f, &[MEMORY_CASE]).await;
        let mut case = r.cases.pop().expect("the memory case ran");
        if !matches!(&case.outcome, Outcome::Failed(m) if *m == lost) {
            return case;
        }
        // The engine logs the event right after it sets the flag, or late: wait a little.
        let mut events = oom_events(since);
        for _ in 0..5 {
            if matches!(&events, Ok(e) if !e.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            events = oom_events(since);
        }
        match events {
            Err(e) => {
                case.outcome = Outcome::Failed(format!(
                    "{lost}, run {run}: the engine's events could not be read: {e}"
                ));
                return case;
            }
            Ok(found) if !found.is_empty() => {
                case.outcome = Outcome::Failed(format!(
                    "{lost}, run {run}: the engine sent its oom event ({found}), the driver missed it"
                ));
                return case;
            }
            Ok(_) => show(&format!(
                "note: {MEMORY_CASE} run {run} of {MEMORY_RUNS} ended with exit 137 and no oom \
                 event of the engine: the engine lost its report of the kill (T-75, T-281); the \
                 case runs again"
            )),
        }
        if run == MEMORY_RUNS {
            case.outcome = Outcome::Failed(format!(
                "all {MEMORY_RUNS} runs ended with exit 137 and no oom event of the engine"
            ));
            return case;
        }
    }
    unreachable!("the last run returns")
}

/// The engine's `oom` events of the tests' containers since `since` (unix seconds). This test
/// binary holds the only test, and the memory case the only job over its limit, so an event in
/// the window is that job's.
fn oom_events(since: u64) -> Result<String, String> {
    docker(&[
        "events",
        "--since",
        &since.to_string(),
        "--until",
        &(unix_now() + 1).to_string(),
        "--filter",
        "event=oom",
        "--filter",
        &format!("label={LABEL}"),
        "--format",
        "{{.TimeNano}}",
    ])
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
