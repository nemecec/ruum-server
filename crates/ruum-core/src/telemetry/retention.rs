//! How long an app's telemetry stays (backlog T-323 and T-512; cards CONSENT-1 and TELE-KEEP): the
//! plan's `AppPlanLimits.telemetry_days`. The paragraph that an app's owner copies into a privacy
//! notice names these days for the logs, so they must hold.
//!
//! - **Reads**: no read shows a record older than [`readable_from`], whatever the store still
//!   holds: logs, metrics, traces and the values of a report. The events of an issue and the
//!   records that a report shows have fixed windows that fit every plan.
//! - **Logs** (the browser's records too): once a day for each tenant, [`LogRetention::sweep`]
//!   deletes the records that are **one day younger** than the limit: a record is then at most
//!   `telemetry_days` old when it goes, also just before the next sweep. No switch.
//! - **Metrics and traces** (counts and times, without a person): the same sweep only counts what
//!   is past the limit and logs it. With
//!   [`LogRetention::with_metrics_and_traces_delete`] (`RUUM_METRICS_TRACES_RETENTION_DELETE=on`)
//!   it deletes them where the store can do that for one tenant. Mimir and Tempo cannot: they need
//!   override files of their own (T-512, card TELE-STG), and until then their one time for all
//!   tenants ends the records. A failure here never stops the deletion of the logs.

use super::{OldRecords, TelemetryStore};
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

/// Deletes old log records, and counts (or deletes) old metrics and traces, once per tenant and day
/// (UTC). A restart, and each replica, asks the store once more, which changes nothing.
pub struct LogRetention {
    store: Arc<dyn TelemetryStore>,
    delete_metrics_and_traces: bool,
    logs: Mutex<State>,
    metrics_and_traces: Mutex<State>,
}

#[derive(Default)]
struct State {
    done: HashMap<TenantId, (Date, u32)>,
    failed_at: Option<OffsetDateTime>,
}

impl State {
    /// Whether `tenant` is to be swept now: not done today with the same limit, and the store did
    /// not fail a moment ago.
    fn due(&self, tenant: TenantId, today: (Date, u32), now: OffsetDateTime) -> bool {
        let waits = self.failed_at.is_some_and(|t| now - t < AFTER_FAILURE);
        !waits && self.done.get(&tenant) != Some(&today)
    }
}

/// What one sweep of metrics and traces did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetricsAndTraces {
    /// Whether the records are gone. False: they were only counted.
    pub deleted: bool,
    pub found: OldRecords,
}

/// The oldest time that a read shows to a tenant on `plan`. A record of exactly this time is shown.
pub fn readable_from(plan: Plan, now: OffsetDateTime) -> OffsetDateTime {
    now - Duration::days(i64::from(AppPlanLimits::of(plan).telemetry_days))
}

/// The time before which the daily sweep leaves nothing to a tenant on `plan`.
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
    /// Logs are deleted; metrics and traces are only counted.
    pub fn new(store: Arc<dyn TelemetryStore>) -> Self {
        Self {
            store,
            delete_metrics_and_traces: false,
            logs: Mutex::default(),
            metrics_and_traces: Mutex::default(),
        }
    }

    /// Whether metrics and traces past the limit are deleted too, where the store can.
    #[must_use]
    pub fn with_metrics_and_traces_delete(mut self, delete: bool) -> Self {
        self.delete_metrics_and_traces = delete;
        self
    }

    /// Deletes the logs that are too old, unless this already ran today with the same limit or
    /// the store failed a moment ago. Whether it ran. Then the metrics and traces, whose failure
    /// is only logged.
    pub async fn sweep(&self, tenant: TenantId, plan: Plan, now: OffsetDateTime) -> Result<bool> {
        let logs = self.sweep_logs(tenant, plan, now).await;
        if let Err(e) = self.sweep_metrics_and_traces(tenant, plan, now).await {
            tracing::warn!(%tenant, error = %e, "old metrics and traces could not be counted or deleted");
        }
        logs
    }

    async fn sweep_logs(&self, tenant: TenantId, plan: Plan, now: OffsetDateTime) -> Result<bool> {
        let today = (now.date(), AppPlanLimits::of(plan).telemetry_days);
        if !lock(&self.logs).due(tenant, today, now) {
            return Ok(false);
        }
        let answer = self.store.expire_logs(tenant, keeps_from(plan, now)).await;
        let mut state = lock(&self.logs);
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

    /// Counts the metrics and traces that are too old, or deletes them when that is on. `None`
    /// when it already ran today or the store failed a moment ago.
    pub async fn sweep_metrics_and_traces(
        &self,
        tenant: TenantId,
        plan: Plan,
        now: OffsetDateTime,
    ) -> Result<Option<MetricsAndTraces>> {
        let today = (now.date(), AppPlanLimits::of(plan).telemetry_days);
        if !lock(&self.metrics_and_traces).due(tenant, today, now) {
            return Ok(None);
        }
        let before = keeps_from(plan, now);
        let answer = async {
            if self.delete_metrics_and_traces
                && let Some(found) = self.store.expire_metrics_and_traces(tenant, before).await?
            {
                return Ok(MetricsAndTraces {
                    deleted: true,
                    found,
                });
            }
            Ok(MetricsAndTraces {
                deleted: false,
                found: self
                    .store
                    .count_old_metrics_and_traces(tenant, before)
                    .await?,
            })
        }
        .await;
        let mut state = lock(&self.metrics_and_traces);
        match answer {
            Ok(done) => {
                state.failed_at = None;
                state.done.insert(tenant, today);
                drop(state);
                let MetricsAndTraces { deleted, found } = done;
                if found.metrics + found.traces > 0 {
                    // `counted_from`: a store answers for a limited time only, and what is older
                    // than that is not in the numbers.
                    tracing::info!(
                        %tenant,
                        deleted,
                        delete_asked = self.delete_metrics_and_traces,
                        metric_points = found.metrics,
                        traces = found.traces,
                        counted_from = found.counted_from.map(tracing::field::display),
                        counted_to = %before,
                        "metrics and traces past the days of the plan"
                    );
                }
                Ok(Some(done))
            }
            Err(e) => {
                state.failed_at = Some(now);
                Err(e)
            }
        }
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().expect("retention lock")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::NodeId;
    use crate::runtime::Environment;
    use crate::telemetry::memory::MemoryTelemetryStore;
    use crate::telemetry::{
        ClassifiedBatch, MetricKind, Severity, SourceIdentity, SpanKind, StatusCode, StoredLog,
        StoredMetric, StoredSpan, TelemetryFilter,
    };

    /// A log, a metric point and a trace of each age in days.
    async fn seed(
        store: &MemoryTelemetryStore,
        tenant: TenantId,
        now: OffsetDateTime,
        ages: &[i64],
    ) {
        let source = SourceIdentity {
            tenant,
            app: NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Live,
        };
        let mut batch = ClassifiedBatch::default();
        for (i, days) in ages.iter().enumerate() {
            let time = now - Duration::days(*days);
            batch.logs.push(StoredLog {
                source,
                time,
                severity: Severity::Error,
                template: Some("Cannot save".into()),
                text: None,
                fields: vec![],
                attributes: vec![],
            });
            batch.metrics.push(StoredMetric {
                source,
                time,
                name: "http.server.requests".into(),
                kind: MetricKind::Counter,
                value: 1.0,
                labels: vec![],
            });
            batch.spans.push(StoredSpan {
                source,
                trace_id: format!("{:032x}", i + 1),
                span_id: format!("{:016x}", i + 1),
                parent_span_id: None,
                name: "GET /".into(),
                kind: SpanKind::Server,
                start: time,
                end: time + Duration::milliseconds(5),
                status: StatusCode::Ok,
                status_message: None,
                attributes: vec![],
                events: vec![],
                links: vec![],
            });
        }
        store.write(&source, batch).await.unwrap();
    }

    /// (logs, metrics, spans) that the store still holds.
    async fn left(store: &MemoryTelemetryStore, tenant: TenantId) -> (usize, usize, usize) {
        let b = store
            .read(tenant, &TelemetryFilter::default())
            .await
            .unwrap();
        (b.logs.len(), b.metrics.len(), b.spans.len())
    }

    /// Logs always go. Metrics and traces are counted until the setting deletes them, and only
    /// those of the tenant.
    #[tokio::test]
    async fn metrics_and_traces_are_only_counted_until_the_setting_is_on() {
        let store = Arc::new(MemoryTelemetryStore::new());
        let now = crate::now();
        let (tenant, other) = (TenantId::new(), TenantId::new());
        for t in [tenant, other] {
            seed(&store, t, now, &[1, 5, 7, 20]).await;
        }
        let counting = LogRetention::new(store.clone());
        assert!(counting.sweep(tenant, Plan::Free, now).await.unwrap());
        assert_eq!(left(&store, tenant).await, (2, 4, 4));
        let again = LogRetention::new(store.clone());
        let counted = again
            .sweep_metrics_and_traces(tenant, Plan::Free, now)
            .await
            .unwrap()
            .expect("the first sweep of the day");
        assert!(!counted.deleted);
        assert_eq!((counted.found.metrics, counted.found.traces), (2, 2));
        assert_eq!(counted.found.counted_from, None);
        // Once a day.
        let second = again
            .sweep_metrics_and_traces(tenant, Plan::Free, now)
            .await;
        assert_eq!(second.unwrap(), None);

        let deleting = LogRetention::new(store.clone()).with_metrics_and_traces_delete(true);
        let gone = deleting
            .sweep_metrics_and_traces(tenant, Plan::Free, now)
            .await
            .unwrap()
            .unwrap();
        assert!(gone.deleted);
        assert_eq!((gone.found.metrics, gone.found.traces), (2, 2));
        assert_eq!(left(&store, tenant).await, (2, 2, 2));
        assert_eq!(left(&store, other).await, (4, 4, 4));
    }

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
        async fn read_visit_logs(
            &self,
            _: TenantId,
            _: &crate::telemetry::VisitLogsQuery,
        ) -> Result<crate::telemetry::VisitLogs> {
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

    /// A store that refuses to count (Tempo or Mimir with a short `max_query_lookback`).
    struct NoCount(Arc<MemoryTelemetryStore>);

    #[async_trait::async_trait]
    impl TelemetryStore for NoCount {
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
        async fn read_visit_logs(
            &self,
            _: TenantId,
            _: &crate::telemetry::VisitLogsQuery,
        ) -> Result<crate::telemetry::VisitLogs> {
            unreachable!()
        }
        async fn expire_logs(&self, tenant: TenantId, before: OffsetDateTime) -> Result<()> {
            self.0.expire_logs(tenant, before).await
        }
        async fn count_old_metrics_and_traces(
            &self,
            _: TenantId,
            _: OffsetDateTime,
        ) -> Result<OldRecords> {
            Err(crate::error::Error::Internal(
                "the time range is too old".into(),
            ))
        }
    }

    #[tokio::test]
    async fn a_refused_count_never_stops_the_deletion_of_logs() {
        let store = Arc::new(MemoryTelemetryStore::new());
        let now = crate::now();
        let retention = LogRetention::new(Arc::new(NoCount(store.clone())));
        for _ in 0..2 {
            // The second tenant comes right after the refusal of the first.
            let tenant = TenantId::new();
            seed(&store, tenant, now, &[1, 20]).await;
            assert!(retention.sweep(tenant, Plan::Free, now).await.unwrap());
            assert_eq!(left(&store, tenant).await, (1, 2, 2));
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
            // And a read still shows it.
            assert!(filed - window >= readable_from(plan, last_sweep));
        }
    }

    /// The two reads that do not ask for the plan (the events of an issue, the records that a
    /// report shows its visitor) look back no further than the smallest plan keeps.
    #[test]
    fn fixed_read_windows_fit_every_plan() {
        let now = crate::now();
        for plan in [Plan::Free, Plan::Personal, Plan::Team] {
            for window in [
                crate::issues::app_reports::VISIT_WINDOW,
                crate::telemetry::query::DEFAULT_LOG_WINDOW,
            ] {
                assert!(now - window >= readable_from(plan, now));
            }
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
