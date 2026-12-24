//! How long an app's telemetry records stay (backlog T-323, T-512, card CONSENT-1, TELE-KEEP):
//! the plan's `AppPlanLimits.telemetry_days`. The paragraph that an app's owner copies into a
//! privacy notice names these days, so they must hold across logs, metrics and traces.
//!
//! Two layers enforce the limit:
//!
//! 1. **Reads** (always on, no switch): every read clamps its start time to [`readable_from`]
//!    (`now - telemetry_days`) and drops any record older than that, in every store (memory, Loki,
//!    Mimir, Tempo) and for every signal (logs, metrics, traces).
//! 2. **Stored deletion** (off by default: dry run that counts): once a day for each tenant,
//!    [`LogRetention::sweep`] counts records older than [`keeps_from`] (**one day younger** than
//!    the limit, so a record is at most `telemetry_days` old just before the next sweep). Only
//!    when deletion is turned on (`LogRetention::with_delete(true)`,
//!    `RUUM_TELEMETRY_RETENTION_DELETE=on`) does it delete stored records and write per-tenant
//!    retention override files for Mimir (`compactor_blocks_retention_period`) and Tempo
//!    (`block_retention`).

use super::{RetentionCounts, TelemetryStore};
use crate::apps::plan::AppPlanLimits;
use crate::error::Result;
use crate::ids::TenantId;
use crate::tenants::Plan;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use time::{Date, Duration, OffsetDateTime};

/// How long no tenant is swept after the store failed, so that a store that hangs does not hold
/// up the worker that also runs the erasures. Provisional.
pub const AFTER_FAILURE: Duration = Duration::minutes(10);

/// Result of one tenant's retention sweep ([`LogRetention::sweep_with_report`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SweepOutcome {
    /// Whether the sweep ran for this tenant on this call.
    pub ran: bool,
    /// Whether real deletion was enabled (false = dry run that only counted).
    pub deleted: bool,
    /// Records counted (dry run) or deleted (memory store).
    pub counts: RetentionCounts,
}

/// Counts or deletes old telemetry records, once per tenant and day (UTC). Deletion is **off**
/// by default (dry run that counts), because the owner decides when real deletion starts.
/// A restart, and each replica, asks the store once more, which changes nothing.
pub struct LogRetention {
    store: Arc<dyn TelemetryStore>,
    delete: bool,
    mimir_overrides: Option<PathBuf>,
    tempo_overrides: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    done: HashMap<TenantId, (Date, u32)>,
    plans: BTreeMap<TenantId, Plan>,
    failed_at: Option<OffsetDateTime>,
}

/// The oldest record time a read for `plan` may show at `now`: `now - telemetry_days`.
/// A record strictly older than this (`t < readable_from(plan, now)`) is hidden from every read.
pub fn readable_from(plan: Plan, now: OffsetDateTime) -> OffsetDateTime {
    let days = AppPlanLimits::of(plan).telemetry_days;
    now - Duration::days(i64::from(days))
}

/// The retention period in whole days passed to Mimir (`compactor_blocks_retention_period`) and
/// Tempo (`block_retention`) for `plan`: one day less than `telemetry_days` (at least 1 day),
/// matching [`keeps_from`] so blocks expire before exceeding the plan's days.
pub fn retention_days(plan: Plan) -> u32 {
    AppPlanLimits::of(plan).telemetry_days.saturating_sub(1).max(1)
}

/// The time before which a tenant on `plan` keeps no telemetry record when deletion runs.
pub fn keeps_from(plan: Plan, now: OffsetDateTime) -> OffsetDateTime {
    now - Duration::days(i64::from(retention_days(plan)))
}

/// How long after a report the encrypted copies of its records can still be there on `plan`: the
/// copies are in the log records, which are up to a day old when the report is made
/// (`issues::app_reports::VISIT_WINDOW`). A hold for longer would promise what is gone.
pub fn holds_for(plan: Plan) -> Duration {
    let days = AppPlanLimits::of(plan).telemetry_days;
    Duration::days(i64::from(days.saturating_sub(2).max(1)))
}

/// Renders Mimir's `runtime_config` overrides YAML for per-tenant block retention (T-512).
/// Entries are sorted by tenant UUID so the file is deterministic.
pub fn render_mimir_overrides(tenants: &BTreeMap<TenantId, Plan>) -> String {
    let mut out = String::from("overrides:\n");
    for (tenant, plan) in tenants {
        let hours = u64::from(retention_days(*plan)) * 24;
        out.push_str(&format!(
            "  \"{}\":\n    compactor_blocks_retention_period: {}h\n",
            tenant.as_uuid().hyphenated(),
            hours
        ));
    }
    out
}

/// Renders Tempo's `per_tenant_override_config` YAML for per-tenant block retention (T-512).
/// Entries are sorted by tenant UUID so the file is deterministic.
pub fn render_tempo_overrides(tenants: &BTreeMap<TenantId, Plan>) -> String {
    let mut out = String::from("overrides:\n");
    for (tenant, plan) in tenants {
        let hours = u64::from(retention_days(*plan)) * 24;
        out.push_str(&format!(
            "  \"{}\":\n    block_retention: {}h\n",
            tenant.as_uuid().hyphenated(),
            hours
        ));
    }
    out
}

async fn write_atomic(path: &Path, contents: String) -> Result<()> {
    let tmp = path.with_extension("tmp");
    tokio::fs::write(&tmp, contents.as_bytes())
        .await
        .map_err(|e| crate::Error::Internal(format!("retention overrides write: {e}")))?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| crate::Error::Internal(format!("retention overrides rename: {e}")))
}

impl LogRetention {
    /// Creates a retention runner with deletion **off** (dry run that counts).
    pub fn new(store: Arc<dyn TelemetryStore>) -> Self {
        Self {
            store,
            delete: false,
            mimir_overrides: None,
            tempo_overrides: None,
            state: Mutex::default(),
        }
    }

    /// Enables (`true`) or disables (`false`, the default dry run) real deletion of stored
    /// records and writing of Mimir/Tempo override files.
    #[must_use]
    pub fn with_delete(mut self, delete: bool) -> Self {
        self.delete = delete;
        self
    }

    /// Optional path to write Mimir's `runtime_config` YAML when deletion is enabled.
    #[must_use]
    pub fn with_mimir_overrides(mut self, path: Option<PathBuf>) -> Self {
        self.mimir_overrides = path;
        self
    }

    /// Optional path to write Tempo's `per_tenant_override_config` YAML when deletion is enabled.
    #[must_use]
    pub fn with_tempo_overrides(mut self, path: Option<PathBuf>) -> Self {
        self.tempo_overrides = path;
        self
    }

    pub fn delete_enabled(&self) -> bool {
        self.delete
    }

    /// Counts (dry run) or deletes what is too old, unless this already ran today with the same
    /// limit or the store failed a moment ago. Returns whether it ran.
    pub async fn sweep(&self, tenant: TenantId, plan: Plan, now: OffsetDateTime) -> Result<bool> {
        Ok(self.sweep_with_report(tenant, plan, now).await?.ran)
    }

    /// Like [`Self::sweep`], returning the dry-run or deletion counts.
    pub async fn sweep_with_report(
        &self,
        tenant: TenantId,
        plan: Plan,
        now: OffsetDateTime,
    ) -> Result<SweepOutcome> {
        let today = (now.date(), AppPlanLimits::of(plan).telemetry_days);
        {
            let state = self.state.lock().expect("retention lock");
            let waits = state.failed_at.is_some_and(|t| now - t < AFTER_FAILURE);
            if waits || state.done.get(&tenant) == Some(&today) {
                return Ok(SweepOutcome::default());
            }
        }
        let cutoff = keeps_from(plan, now);
        let answer = if self.delete {
            self.store.expire_telemetry(tenant, cutoff).await
        } else {
            self.store.count_expired(tenant, cutoff).await
        };
        let counts = match answer {
            Ok(counts) => counts,
            Err(e) => {
                let mut state = self.state.lock().expect("retention lock");
                state.failed_at = Some(now);
                return Err(e);
            }
        };
        let snapshot = {
            let mut state = self.state.lock().expect("retention lock");
            state.failed_at = None;
            state.done.insert(tenant, today);
            let plan_changed = state.plans.insert(tenant, plan) != Some(plan);
            (plan_changed && self.delete && (self.mimir_overrides.is_some() || self.tempo_overrides.is_some()))
                .then(|| state.plans.clone())
        };
        if let Some(plans) = snapshot {
            if let Some(path) = &self.mimir_overrides {
                write_atomic(path, render_mimir_overrides(&plans)).await?;
            }
            if let Some(path) = &self.tempo_overrides {
                write_atomic(path, render_tempo_overrides(&plans)).await?;
            }
        }
        if !self.delete && counts.total() > 0 {
            tracing::info!(
                %tenant,
                logs = counts.logs,
                metrics = counts.metrics,
                spans = counts.spans,
                dry_run = true,
                "telemetry retention dry run: records past plan limit"
            );
        }
        Ok(SweepOutcome {
            ran: true,
            deleted: self.delete,
            counts,
        })
    }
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

    fn sample_batch(source: SourceIdentity, now: OffsetDateTime, ages: &[i64]) -> ClassifiedBatch {
        ClassifiedBatch {
            logs: ages
                .iter()
                .map(|days| StoredLog {
                    source,
                    time: now - Duration::days(*days),
                    severity: Severity::Error,
                    template: Some("Cannot save".into()),
                    text: None,
                    fields: vec![],
                    attributes: vec![],
                })
                .collect(),
            metrics: ages
                .iter()
                .map(|days| StoredMetric {
                    source,
                    time: now - Duration::days(*days),
                    name: "http.server.requests".into(),
                    kind: MetricKind::Counter,
                    value: 1.0,
                    labels: vec![],
                })
                .collect(),
            spans: ages
                .iter()
                .enumerate()
                .map(|(i, days)| {
                    let start = now - Duration::days(*days);
                    StoredSpan {
                        source,
                        trace_id: format!("{:032x}", i + 1),
                        span_id: format!("{:016x}", i + 1),
                        parent_span_id: None,
                        name: "GET /".into(),
                        kind: SpanKind::Server,
                        start,
                        end: start + Duration::milliseconds(5),
                        status: StatusCode::Ok,
                        status_message: None,
                        attributes: vec![],
                        events: vec![],
                        links: vec![],
                    }
                })
                .collect(),
        }
    }

    #[tokio::test]
    async fn dry_run_by_default_counts_expired_records_without_deleting() {
        let store = Arc::new(MemoryTelemetryStore::new());
        let retention = LogRetention::new(store.clone());
        assert!(!retention.delete_enabled());
        let now = crate::now();
        let tenant = TenantId::new();
        let source = SourceIdentity {
            tenant,
            app: NodeId::new(),
            deployment: uuid::Uuid::now_v7(),
            environment: Environment::Live,
        };
        store
            .write(&source, sample_batch(source, now, &[1, 5, 7, 20]))
            .await
            .unwrap();
        let out = retention
            .sweep_with_report(tenant, Plan::Free, now)
            .await
            .unwrap();
        assert!(out.ran);
        assert!(!out.deleted);
        // 7 and 20 days are older than keeps_from(Free) = 6 days.
        assert_eq!(
            out.counts,
            RetentionCounts {
                logs: 2,
                metrics: 2,
                spans: 2,
            }
        );
        // Nothing was deleted in dry-run mode.
        let stored = store
            .read(tenant, &TelemetryFilter::default())
            .await
            .unwrap();
        assert_eq!(
            (stored.logs.len(), stored.metrics.len(), stored.spans.len()),
            (4, 4, 4)
        );
    }

    #[tokio::test]
    async fn a_log_record_goes_before_it_is_older_than_the_plan_allows() {
        let store = Arc::new(MemoryTelemetryStore::new());
        let logs = LogRetention::new(store.clone()).with_delete(true);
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
            store
                .write(&source, sample_batch(source, now, &ages))
                .await
                .unwrap();
        }
        let left = async |tenant| {
            let f = TelemetryFilter::default();
            let b = store.read(tenant, &f).await.unwrap();
            (b.logs.len(), b.metrics.len(), b.spans.len())
        };
        assert!(logs.sweep(free, Plan::Free, now).await.unwrap());
        // 7 days: what is 5 days old stays, and what is 7 days old is gone (logs, metrics, spans).
        // Only this tenant's.
        assert_eq!((left(free).await, left(team).await), ((2, 2, 2), (6, 6, 6)));
        assert!(logs.sweep(team, Plan::Team, now).await.unwrap());
        // 30 days: what is 29 days old stays until tomorrow.
        assert_eq!(left(team).await, (5, 5, 5));
        // Once a day, and at once when the plan's days change.
        assert!(!logs.sweep(team, Plan::Team, now).await.unwrap());
        assert!(logs.sweep(team, Plan::Free, now).await.unwrap());
        assert_eq!(left(team).await, (2, 2, 2));
        let tomorrow = now + Duration::days(1);
        assert!(logs.sweep(free, Plan::Free, tomorrow).await.unwrap());
    }

    #[test]
    fn mimir_and_tempo_overrides_follow_each_tenants_plan() {
        let free = TenantId::new();
        let team = TenantId::new();
        let plans = BTreeMap::from([(free, Plan::Free), (team, Plan::Team)]);
        let mimir = render_mimir_overrides(&plans);
        assert!(mimir.contains(&format!("\"{}\":", free.as_uuid().hyphenated())));
        assert!(mimir.contains("compactor_blocks_retention_period: 144h"));
        assert!(mimir.contains("compactor_blocks_retention_period: 696h"));
        let tempo = render_tempo_overrides(&plans);
        assert!(tempo.contains(&format!("\"{}\":", team.as_uuid().hyphenated())));
        assert!(tempo.contains("block_retention: 144h"));
        assert!(tempo.contains("block_retention: 696h"));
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
        let logs = LogRetention::new(store.clone()).with_delete(true);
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
