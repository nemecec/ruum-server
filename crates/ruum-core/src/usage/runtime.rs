//! From the runtime's records to usage events (card I-8). The runtime driver, the builder and
//! the egress proxy know a workload, not who pays. [`RuntimeMeter`] adds their records up in
//! memory, and [`super::service::UsageService`] turns them into events: a live workload is
//! charged to the app, a preview and a build to the deployer of the deployment.

use super::hour_of;
use crate::error::Result;
use crate::runtime::{RuntimeUsage, RuntimeUsageSink, WorkloadIdentity};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use time::OffsetDateTime;

/// The most workload hours and builds that wait; more are lost, with an error in the log.
const MAX_WAITING: usize = 100_000;
/// A run is split over at most this many hours (a month and a day); the rest goes into the
/// first of them.
const MAX_SPLIT: i64 = 32 * 24;

/// Use of one workload in one hour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkloadHour {
    pub instance_seconds: i64,
    pub memory_mb_seconds: i64,
    pub egress_bytes: i64,
}

/// One build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildRun {
    pub identity: WorkloadIdentity,
    pub seconds: i64,
    pub at: OffsetDateTime,
}

/// What waits for its payer.
#[derive(Default)]
pub struct Waiting {
    pub hours: HashMap<(WorkloadIdentity, OffsetDateTime), WorkloadHour>,
    pub builds: Vec<BuildRun>,
}

/// The bytes that a workload sent and received through the egress proxy in one hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EgressHour {
    pub identity: WorkloadIdentity,
    pub hour: OffsetDateTime,
    pub bytes: i64,
}

/// The counters of the egress proxy. A call takes them: the next call gives only what was
/// counted after it, so several server processes may ask.
#[async_trait]
pub trait EgressUsage: Send + Sync {
    async fn take(&self) -> Result<Vec<EgressHour>>;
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

/// Splits a run of `total` seconds that ended at `end` over the hours it ran in.
fn split(end: OffsetDateTime, total: i64) -> Vec<(OffsetDateTime, i64)> {
    let mut out = Vec::new();
    let (mut hour, mut left) = (hour_of(end), total);
    let mut here = (end - hour).whole_seconds().max(1);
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

    /// Adds to a workload hour (also one that could not be charged and waits again).
    pub fn add(&self, identity: WorkloadIdentity, hour: OffsetDateTime, h: WorkloadHour) {
        let mut w = self.lock();
        let full = w.hours.len() + w.builds.len() >= MAX_WAITING;
        if full && !w.hours.contains_key(&(identity, hour)) {
            drop(w);
            tracing::error!(target: "ruum::usage", tenant = %identity.tenant, app = %identity.app,
                "too much runtime usage waits; an hour of a workload is not counted");
            return;
        }
        let v = w.hours.entry((identity, hour)).or_default();
        v.instance_seconds = v.instance_seconds.saturating_add(h.instance_seconds);
        v.memory_mb_seconds = v.memory_mb_seconds.saturating_add(h.memory_mb_seconds);
        v.egress_bytes = v.egress_bytes.saturating_add(h.egress_bytes);
    }

    pub fn add_build(&self, b: BuildRun) {
        let mut w = self.lock();
        if w.hours.len() + w.builds.len() >= MAX_WAITING {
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
                ran,
                memory_bytes,
                ..
            } => {
                let mb = i64::try_from(memory_bytes.div_ceil(1024 * 1024)).unwrap_or(i64::MAX);
                for (hour, secs) in split(now, seconds(ran)) {
                    let h = WorkloadHour {
                        instance_seconds: secs,
                        memory_mb_seconds: secs.saturating_mul(mb),
                        egress_bytes: 0,
                    };
                    self.add(identity, hour, h);
                }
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
        assert_eq!(split(end, 0), []);
        let long = split(end, 3600 * 24 * 365);
        assert_eq!(long.len() as i64, MAX_SPLIT);
        assert_eq!(long.iter().map(|x| x.1).sum::<i64>(), 3600 * 24 * 365);
        assert_eq!(seconds(Duration::from_millis(1)), 1);
        assert_eq!(seconds(Duration::from_secs(2)), 2);
    }
}
