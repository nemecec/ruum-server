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

/// Deletes old log records, once per tenant and day (UTC). A restart, and each replica, asks the
/// store once more, which changes nothing.
pub struct LogRetention {
    store: Arc<dyn TelemetryStore>,
    done: Mutex<HashMap<TenantId, (Date, u32)>>,
}

/// The time before which a tenant on `plan` keeps no log record.
pub fn keeps_from(plan: Plan, now: OffsetDateTime) -> OffsetDateTime {
    let days = AppPlanLimits::of(plan).telemetry_days;
    now - Duration::days(i64::from(days.saturating_sub(1).max(1)))
}

impl LogRetention {
    pub fn new(store: Arc<dyn TelemetryStore>) -> Self {
        Self {
            store,
            done: Mutex::default(),
        }
    }

    /// Deletes what is too old, unless this already ran today with the same limit. Whether it ran.
    pub async fn sweep(&self, tenant: TenantId, plan: Plan, now: OffsetDateTime) -> Result<bool> {
        let today = (now.date(), AppPlanLimits::of(plan).telemetry_days);
        let done = |d: &HashMap<_, _>| d.get(&tenant) == Some(&today);
        if done(&self.done.lock().expect("retention lock")) {
            return Ok(false);
        }
        self.store
            .expire_logs(tenant, keeps_from(plan, now))
            .await?;
        self.done
            .lock()
            .expect("retention lock")
            .insert(tenant, today);
        Ok(true)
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
