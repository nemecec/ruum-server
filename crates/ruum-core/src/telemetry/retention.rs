//! How long an app's log records stay (backlog T-323, card CONSENT-1): the plan's
//! `AppPlanLimits.telemetry_days`. The paragraph that an app's owner copies into a privacy notice
//! names these days, so they must hold.
//!
//! Once a day for each tenant, [`LogRetention::sweep`] deletes the records that are **one day
//! younger** than the limit: a record is then at most `telemetry_days` old when it goes, also just
//! before the next sweep. The browser's records are logs. Metrics (counts and times, without a
//! person) and traces end with the retention that the stores have for all tenants.

use super::TelemetryStore;
use crate::apps::plan::AppPlanLimits;
use crate::error::Result;
use crate::ids::TenantId;
use crate::tenants::Plan;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use time::{Date, Duration, OffsetDateTime};

/// How long no tenant is swept after the store failed, so that a store that hangs does not hold
/// up the worker that also runs the erasures. Provisional.
pub const AFTER_FAILURE: Duration = Duration::minutes(10);

/// Deletes old log records, once per tenant and day (UTC). A restart, and each replica, asks the
/// store once more, which changes nothing.
pub struct LogRetention {
    store: Arc<dyn TelemetryStore>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    done: HashMap<TenantId, (Date, u32)>,
    failed_at: Option<OffsetDateTime>,
}

/// The time before which a tenant on `plan` keeps no log record.
pub fn keeps_from(plan: Plan, now: OffsetDateTime) -> OffsetDateTime {
    let days = AppPlanLimits::of(plan).telemetry_days;
    now - Duration::days(i64::from(days.saturating_sub(1).max(1)))
}

/// How long after a report the encrypted copies of its records can still be there on `plan`: the
/// copies are in the log records, which are up to a day old when the report is made
/// (`issues::app_reports::VISIT_WINDOW`). A hold for longer would promise what is gone.
pub fn holds_for(plan: Plan) -> Duration {
    let days = AppPlanLimits::of(plan).telemetry_days;
    Duration::days(i64::from(days.saturating_sub(2).max(1)))
}

impl LogRetention {
    pub fn new(store: Arc<dyn TelemetryStore>) -> Self {
        Self {
            store,
            state: Mutex::default(),
        }
    }

    /// Deletes what is too old, unless this already ran today with the same limit or the store
    /// failed a moment ago. Whether it ran.
    pub async fn sweep(&self, tenant: TenantId, plan: Plan, now: OffsetDateTime) -> Result<bool> {
        let today = (now.date(), AppPlanLimits::of(plan).telemetry_days);
        {
            let state = self.state.lock().expect("retention lock");
            let waits = state.failed_at.is_some_and(|t| now - t < AFTER_FAILURE);
            if waits || state.done.get(&tenant) == Some(&today) {
                return Ok(false);
            }
        }
        let answer = self.store.expire_logs(tenant, keeps_from(plan, now)).await;
        let mut state = self.state.lock().expect("retention lock");
        match answer {
            Ok(()) => {
                state.failed_at = None;
                state.done.insert(tenant, today);
                Ok(true)
            }
            Err(e) => {
                state.failed_at = Some(now);
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::NodeId;
    use crate::runtime::Environment;
    use crate::telemetry::memory::MemoryTelemetryStore;
    use crate::telemetry::{ClassifiedBatch, Severity, SourceIdentity, StoredLog, TelemetryFilter};

    #[tokio::test]
    async fn a_log_record_goes_before_it_is_older_than_the_plan_allows() {
        let store = Arc::new(MemoryTelemetryStore::new());
        let logs = LogRetention::new(store.clone());
        let now = crate::now();
        let (free, team) = (TenantId::new(), TenantId::new());
        let ages = [1, 5, 7, 20, 29, 31];
        for tenant in [free, team] {
            let source = SourceIdentity {
                tenant,
                app: NodeId::new(),
                deployment: uuid::Uuid::now_v7(),
                environment: Environment::Live,
            };
            let log = |days: &i64| StoredLog {
                source,
                time: now - Duration::days(*days),
                severity: Severity::Error,
                template: Some("Cannot save".into()),
                text: None,
                fields: vec![],
                attributes: vec![],
            };
            let batch = ClassifiedBatch {
                logs: ages.iter().map(log).collect(),
                ..Default::default()
            };
            store.write(&source, batch).await.unwrap();
        }
        let left = async |tenant| {
            let f = TelemetryFilter::default();
            store.read(tenant, &f).await.unwrap().logs.len()
        };
        assert!(logs.sweep(free, Plan::Free, now).await.unwrap());
        // 7 days: what is 5 days old stays, and what is 7 days old is gone. Only this tenant's.
        assert_eq!((left(free).await, left(team).await), (2, 6));
        assert!(logs.sweep(team, Plan::Team, now).await.unwrap());
        // 30 days: what is 29 days old stays until tomorrow.
        assert_eq!(left(team).await, 5);
        // Once a day, and at once when the plan's days change.
        assert!(!logs.sweep(team, Plan::Team, now).await.unwrap());
        assert!(logs.sweep(team, Plan::Free, now).await.unwrap());
        assert_eq!(left(team).await, 2);
        let tomorrow = now + Duration::days(1);
        assert!(logs.sweep(free, Plan::Free, tomorrow).await.unwrap());
    }

    /// A store that fails, then works.
    #[derive(Default)]
    struct Shaky(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl TelemetryStore for Shaky {
        async fn write(&self, _: &SourceIdentity, _: ClassifiedBatch) -> Result<()> {
            unreachable!()
        }
        async fn raw_record(
            &self,
            _: TenantId,
            _: NodeId,
            _: &crate::telemetry::raw_copy::RecordId,
        ) -> Result<Option<String>> {
            unreachable!()
        }
        async fn raw_record_source(
            &self,
            _: TenantId,
            _: NodeId,
            _: &crate::telemetry::raw_copy::RecordId,
        ) -> Result<Option<SourceIdentity>> {
            unreachable!()
        }
        async fn read(&self, _: TenantId, _: &TelemetryFilter) -> Result<ClassifiedBatch> {
            unreachable!()
        }
        async fn expire_logs(&self, _: TenantId, _: OffsetDateTime) -> Result<()> {
            match self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Err(crate::error::Error::Internal("no store".into())),
                _ => Ok(()),
            }
        }
    }

    #[tokio::test]
    async fn after_a_failure_the_store_is_left_alone_and_then_asked_again() {
        let store = Arc::new(Shaky::default());
        let logs = LogRetention::new(store.clone());
        let (a, b, now) = (TenantId::new(), TenantId::new(), crate::now());
        assert!(logs.sweep(a, Plan::Free, now).await.is_err());
        for t in [a, b] {
            assert!(!logs.sweep(t, Plan::Free, now).await.unwrap());
        }
        assert_eq!(store.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        for t in [a, b] {
            assert!(
                logs.sweep(t, Plan::Free, now + AFTER_FAILURE)
                    .await
                    .unwrap()
            );
        }
    }

    /// A record of the oldest age that a report takes is there until the hold ends.
    #[test]
    fn a_hold_never_outlives_the_records() {
        let window = crate::issues::app_reports::VISIT_WINDOW;
        for plan in [Plan::Free, Plan::Personal, Plan::Team] {
            let filed = crate::now();
            let last_sweep = filed + holds_for(plan);
            assert!(filed - window >= keeps_from(plan, last_sweep));
        }
    }

    /// A daily sweep just before midnight and one just after leave nothing past the limit.
    #[test]
    fn a_daily_sweep_keeps_the_promise_of_the_notice() {
        for plan in [Plan::Free, Plan::Personal, Plan::Team] {
            let days = i64::from(AppPlanLimits::of(plan).telemetry_days);
            let now = crate::now();
            let oldest_kept = keeps_from(plan, now);
            assert!(now + Duration::days(1) - oldest_kept <= Duration::days(days));
        }
    }
}
