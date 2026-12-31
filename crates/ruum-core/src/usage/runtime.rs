//! From the runtime's records to usage events (card I-8). The runtime driver, the builder and
//! the egress proxy know a workload, not who pays. [`RuntimeMeter`] keeps their records in
//! memory, and [`super::service::UsageService`] finds the payer: a live workload is charged to
//! the app, a preview and a build to the deployer of the deployment.
//!
//! A record of a run says how long it has run so far. The store remembers per run what it has
//! counted ([`super::store::UsageStore::add_runs`]) and adds only the difference. So a run that
//! goes on for days counts while it runs, and a record that comes again, from any replica,
//! adds nothing (Kimi review 2 of I-8, finding 3).

use super::quota::Quota;
use super::store::{Counter, Payer};
use super::{Meter, hour_of};
use crate::error::Result;
use crate::ids::NodeId;
use crate::runtime::{InstanceId, RuntimeUsage, RuntimeUsageSink, WorkloadIdentity};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// A run is split over at most this many hours (a month and a day); the rest goes into the
/// first of them.
const MAX_SPLIT: i64 = 32 * 24;

/// One run of an instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunKey {
    pub identity: WorkloadIdentity,
    pub instance: InstanceId,
    pub started: OffsetDateTime,
}

/// How long a run had run at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunSoFar {
    pub seconds: i64,
    pub until: OffsetDateTime,
    pub memory_mb: i64,
}

/// A run with who pays for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunUse {
    pub instance: InstanceId,
    pub started: OffsetDateTime,
    pub app: NodeId,
    pub payer: Payer,
    pub live: bool,
    pub so_far: RunSoFar,
}

impl RunUse {
    /// Adds to `out` the counters of the seconds after the first `counted` ones, each in the
    /// hour in which the run was running.
    pub(super) fn count_after(&self, counted: i64, out: &mut BTreeMap<Counter, i64>) {
        let new = self.so_far.seconds.saturating_sub(counted);
        for (hour, seconds) in split(self.so_far.until, new) {
            let mut add = |meter, quantity: i64| {
                let c = Counter {
                    hour,
                    app: self.app,
                    meter,
                    payer: self.payer,
                };
                let v = out.entry(c).or_insert(0);
                *v = v.saturating_add(quantity);
            };
            if self.live {
                add(Meter::InstanceSeconds, seconds);
                let mb = seconds.saturating_mul(self.so_far.memory_mb);
                add(Meter::MemoryMbSeconds, mb);
            } else {
                add(Meter::PreviewInstanceSeconds, seconds);
            }
        }
    }
}

/// One build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildRun {
    pub identity: WorkloadIdentity,
    pub seconds: i64,
    pub at: OffsetDateTime,
}

/// What waits for its payer. Bounded per tenant and in all; over it use is lost, with an error
/// in the log.
#[derive(Default)]
pub struct Waiting {
    pub runs: HashMap<RunKey, RunSoFar>,
    pub builds: Vec<BuildRun>,
    quota: Quota,
}

/// The bytes that a workload sent and received through the egress proxy in one hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EgressHour {
    pub identity: WorkloadIdentity,
    pub hour: OffsetDateTime,
    pub bytes: i64,
}

/// What the egress proxy counted since its last batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressBatch {
    pub id: Uuid,
    pub made_at: OffsetDateTime,
    pub hours: Vec<EgressHour>,
}

/// The counters of the egress proxy. It keeps a batch, with its ID and content, until somebody
/// confirms the ID, and gives the same batch to every server process that asks. The store adds
/// a batch once, so neither a lost answer nor two processes change a count (Kimi review of I-8,
/// finding 5).
#[async_trait]
pub trait EgressUsage: Send + Sync {
    /// Confirms the batch `stored`, and gives the next one (without hours: nothing was counted).
    async fn next(&self, stored: Option<Uuid>) -> Result<EgressBatch>;
}

/// The egress proxies that run now. Each one has its own counters and its own batches, so a
/// batch is confirmed only at the proxy that gave it (cards I-8 and EGRESS-1: in a rollout two
/// proxies run).
#[async_trait]
pub trait EgressProxies: Send + Sync {
    async fn proxies(&self) -> Result<Vec<Arc<dyn EgressUsage>>>;

    /// Those that say that they stop: what they count from now on is lost unless somebody takes
    /// it before they end.
    async fn stopping(&self) -> Result<Vec<Arc<dyn EgressUsage>>> {
        Ok(Vec::new())
    }
}

/// The [`RuntimeUsageSink`] of a server process.
#[derive(Default)]
pub struct RuntimeMeter {
    waiting: Mutex<Waiting>,
}

/// Whole seconds, rounded up: a short run counts.
fn seconds(d: Duration) -> i64 {
    i64::try_from(d.as_secs() + u64::from(d.subsec_nanos() > 0)).unwrap_or(i64::MAX)
}

/// Splits the last `total` seconds before `end` over their hours.
fn split(end: OffsetDateTime, total: i64) -> Vec<(OffsetDateTime, i64)> {
    let mut out = Vec::new();
    let (mut hour, mut left) = (hour_of(end), total);
    let mut here = (end - hour).whole_seconds();
    if here == 0 {
        // On the hour: the seconds before it belong to the hour before.
        hour -= time::Duration::hours(1);
        here = 3600;
    }
    while left > 0 {
        let part = if out.len() as i64 + 1 >= MAX_SPLIT {
            left
        } else {
            left.min(here)
        };
        out.push((hour, part));
        left -= part;
        hour -= time::Duration::hours(1);
        here = 3600;
    }
    out
}

impl RuntimeMeter {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes everything that waits.
    pub fn take(&self) -> Waiting {
        std::mem::take(&mut *self.lock())
    }

    /// Keeps a record of a run (also one that could not be charged and waits again): the longest
    /// one counts.
    pub fn add_run(&self, run: RunKey, so_far: RunSoFar) {
        let mut w = self.lock();
        if let Some(v) = w.runs.get_mut(&run) {
            if so_far.seconds > v.seconds {
                *v = so_far;
            }
            return;
        }
        let WorkloadIdentity { tenant, app, .. } = run.identity;
        if !w.quota.take(tenant, 1) {
            drop(w);
            tracing::error!(target: "ruum::usage", %tenant, %app,
                "too much runtime usage waits; a run is left out until its next record");
            return;
        }
        w.runs.insert(run, so_far);
    }

    pub fn add_build(&self, b: BuildRun) {
        let mut w = self.lock();
        if !w.quota.take(b.identity.tenant, 1) {
            drop(w);
            tracing::error!(target: "ruum::usage", tenant = %b.identity.tenant,
                app = %b.identity.app, "too much runtime usage waits; a build is not counted");
            return;
        }
        w.builds.push(b);
    }

    pub(super) fn record_at(&self, usage: RuntimeUsage, now: OffsetDateTime) {
        match usage {
            RuntimeUsage::Instance {
                identity,
                instance,
                run_started,
                ran,
                memory_bytes,
            }
            | RuntimeUsage::Running {
                identity,
                instance,
                run_started,
                ran,
                memory_bytes,
            } => {
                let memory_mb = memory_bytes.div_ceil(1024 * 1024);
                let run = RunKey {
                    identity,
                    instance,
                    started: run_started,
                };
                let so_far = RunSoFar {
                    seconds: seconds(ran),
                    until: now,
                    memory_mb: i64::try_from(memory_mb).unwrap_or(i64::MAX),
                };
                self.add_run(run, so_far);
            }
            RuntimeUsage::Build { identity, took } => self.add_build(BuildRun {
                identity,
                seconds: seconds(took),
                at: now,
            }),
        }
    }
}

impl RuntimeUsageSink for RuntimeMeter {
    fn record(&self, usage: RuntimeUsage) {
        self.record_at(usage, crate::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn a_run_is_split_over_its_hours() {
        let end = datetime!(2026-12-01 01:00:10 UTC);
        assert_eq!(
            split(end, 3700),
            [
                (datetime!(2026-12-01 01:00 UTC), 10),
                (datetime!(2026-12-01 00:00 UTC), 3600),
                (datetime!(2026-11-30 23:00 UTC), 90),
            ]
        );
        // On the hour (here also the month), nothing falls into the new one.
        let sharp = datetime!(2026-12-01 00:00 UTC);
        let before = datetime!(2026-11-30 23:00 UTC);
        assert_eq!(split(sharp, 60), [(before, 60)]);
        assert_eq!(split(end, 0), []);
        let long = split(end, 3600 * 24 * 365);
        assert_eq!(long.len() as i64, MAX_SPLIT);
        assert_eq!(long.iter().map(|x| x.1).sum::<i64>(), 3600 * 24 * 365);
        assert_eq!(seconds(Duration::from_millis(1)), 1);
        assert_eq!(seconds(Duration::from_secs(2)), 2);
    }
}
