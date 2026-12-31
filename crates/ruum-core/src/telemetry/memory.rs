//! The in-memory implementations of the telemetry border: the store (one storage tenant per
//! Ruum tenant), the class source and the secret source. For unit tests and the privacy suite.

use super::*;
use std::collections::HashSet;
use std::sync::Mutex;

/// The records of one storage tenant.
#[derive(Clone, Debug, Default, Serialize)]
struct StorageTenant {
    logs: Vec<StoredLog>,
    metrics: Vec<StoredMetric>,
    spans: Vec<StoredSpan>,
}

/// [`TelemetryStore`] in memory: a map from the Ruum tenant to its storage tenant.
#[derive(Default)]
pub struct MemoryTelemetryStore {
    tenants: Mutex<BTreeMap<TenantId, StorageTenant>>,
}

impl MemoryTelemetryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything the store holds, as JSON (the privacy suite scans it for secrets).
    pub fn dump(&self) -> Vec<u8> {
        let tenants = self.tenants.lock().expect("telemetry store lock");
        serde_json::to_vec(&*tenants).expect("the telemetry store serialises to JSON")
    }

    /// The tenants that have a storage tenant.
    pub fn tenants(&self) -> Vec<TenantId> {
        let tenants = self.tenants.lock().expect("telemetry store lock");
        tenants.keys().copied().collect()
    }
}

fn source_matches(source: &SourceIdentity, tenant: TenantId, f: &TelemetryFilter) -> bool {
    source.tenant == tenant
        && f.app.is_none_or(|a| a == source.app)
        && f.environment.is_none_or(|e| e == source.environment)
        && f.deployment.is_none_or(|d| d == source.deployment)
}

fn time_matches(t: OffsetDateTime, f: &TelemetryFilter) -> bool {
    f.from.is_none_or(|from| t >= from) && f.to.is_none_or(|to| t < to)
}

fn fields_match(f: &TelemetryFilter, sets: &[&[StoredAttribute]]) -> bool {
    f.fields.iter().all(|eq| {
        sets.iter().any(|set| {
            set.iter()
                .any(|a| a.key == eq.key && a.value.match_text().as_deref() == Some(&eq.value))
        })
    })
}

fn old_records(
    metrics: &[StoredMetric],
    spans: &[StoredSpan],
    before: OffsetDateTime,
) -> OldRecords {
    let traces: HashSet<&str> = spans
        .iter()
        .filter(|s| s.start < before)
        .map(|s| s.trace_id.as_str())
        .collect();
    OldRecords {
        metrics: metrics.iter().filter(|m| m.time < before).count() as u64,
        traces: traces.len() as u64,
        counted_from: None,
    }
}

#[async_trait]
impl TelemetryStore for MemoryTelemetryStore {
    async fn write(&self, identity: &SourceIdentity, batch: ClassifiedBatch) -> Result<()> {
        let mut tenants = self.tenants.lock().expect("telemetry store lock");
        let st = tenants.entry(identity.tenant).or_default();
        st.logs.extend(batch.logs);
        st.metrics.extend(batch.metrics);
        st.spans.extend(batch.spans);
        Ok(())
    }

    async fn raw_record(
        &self,
        tenant: TenantId,
        app: NodeId,
        record: &raw_copy::RecordId,
    ) -> Result<Option<String>> {
        let tenants = self.tenants.lock().expect("telemetry store lock");
        let Some(st) = tenants.get(&tenant) else {
            return Ok(None);
        };
        let f = record.filter(app);
        let attrs = if record.trace_id.is_some() {
            st.spans
                .iter()
                .find(|r| {
                    source_matches(&r.source, tenant, &f)
                        && r.start == record.time
                        && span_extra_matches(r, &f)
                        && fields_match(&f, &[&r.attributes])
                })
                .map(|r| &r.attributes)
        } else {
            st.logs
                .iter()
                .find(|r| {
                    source_matches(&r.source, tenant, &f)
                        && r.time == record.time
                        && fields_match(&f, &[&r.attributes])
                })
                .map(|r| &r.attributes)
        };
        Ok(attrs
            .and_then(|a| attr(a, raw_copy::RAW))
            .and_then(StoredValue::as_text)
            .map(str::to_owned))
    }

    async fn raw_record_source(
        &self,
        tenant: TenantId,
        app: NodeId,
        record: &raw_copy::RecordId,
    ) -> Result<Option<SourceIdentity>> {
        let tenants = self.tenants.lock().expect("telemetry store lock");
        let Some(st) = tenants.get(&tenant) else {
            return Ok(None);
        };
        let f = record.filter(app);
        Ok(if record.trace_id.is_some() {
            st.spans
                .iter()
                .find(|r| {
                    source_matches(&r.source, tenant, &f)
                        && r.start == record.time
                        && span_extra_matches(r, &f)
                        && fields_match(&f, &[&r.attributes])
                })
                .map(|r| r.source)
        } else {
            st.logs
                .iter()
                .find(|r| {
                    source_matches(&r.source, tenant, &f)
                        && r.time == record.time
                        && fields_match(&f, &[&r.attributes])
                })
                .map(|r| r.source)
        })
    }

    async fn expire_logs(&self, tenant: TenantId, before: OffsetDateTime) -> Result<()> {
        let mut tenants = self.tenants.lock().expect("telemetry store lock");
        if let Some(st) = tenants.get_mut(&tenant) {
            st.logs.retain(|r| r.time >= before);
        }
        Ok(())
    }

    async fn count_old_metrics_and_traces(
        &self,
        tenant: TenantId,
        before: OffsetDateTime,
    ) -> Result<OldRecords> {
        let tenants = self.tenants.lock().expect("telemetry store lock");
        Ok(tenants
            .get(&tenant)
            .map(|st| old_records(&st.metrics, &st.spans, before))
            .unwrap_or_default())
    }

    async fn expire_metrics_and_traces(
        &self,
        tenant: TenantId,
        before: OffsetDateTime,
    ) -> Result<Option<OldRecords>> {
        let mut tenants = self.tenants.lock().expect("telemetry store lock");
        let Some(st) = tenants.get_mut(&tenant) else {
            return Ok(Some(OldRecords::default()));
        };
        let found = old_records(&st.metrics, &st.spans, before);
        st.metrics.retain(|r| r.time >= before);
        st.spans.retain(|r| r.start >= before);
        Ok(Some(found))
    }

    async fn read(&self, tenant: TenantId, f: &TelemetryFilter) -> Result<ClassifiedBatch> {
        let tenants = self.tenants.lock().expect("telemetry store lock");
        let Some(st) = tenants.get(&tenant) else {
            return Ok(ClassifiedBatch::default());
        };
        if raw_copy::private_filter(f) {
            return Ok(ClassifiedBatch::default());
        }
        let limit = f.limit.unwrap_or(usize::MAX);
        // Oldest first by record time, then in the order written; the limit keeps the oldest
        // (Kimi review of run 12, finding 5). The matches are sorted as references and only
        // the kept ones are cloned.
        let want = |s: Signal| f.signal.is_none_or(|w| w == s);
        let mut out = ClassifiedBatch::default();
        if want(Signal::Logs) {
            out.logs = kept(
                st.logs.iter().filter(|r| {
                    source_matches(&r.source, tenant, f)
                        && time_matches(r.time, f)
                        && f.min_severity.is_none_or(|s| r.severity >= s)
                        && fields_match(f, &[&r.fields, &r.attributes])
                        && log_extra_matches(r, f)
                }),
                limit,
                f.newest,
                |r| r.time,
            );
        }
        // The filters of logs only (severity, words, origin) leave out the other signals.
        let logs_only = f.min_severity.is_some() || !f.words.is_empty() || f.origin.is_some();
        if want(Signal::Metrics) && !logs_only && f.trace_id.is_none() {
            out.metrics = kept(
                st.metrics.iter().filter(|r| {
                    source_matches(&r.source, tenant, f)
                        && time_matches(r.time, f)
                        && fields_match(f, &[&r.labels])
                }),
                limit,
                f.newest,
                |r| r.time,
            );
        }
        if want(Signal::Traces) && !logs_only {
            out.spans = kept(
                st.spans.iter().filter(|r| {
                    source_matches(&r.source, tenant, f)
                        && time_matches(r.start, f)
                        && fields_match(f, &[&r.attributes])
                        && span_extra_matches(r, f)
                }),
                limit,
                f.newest,
                |r| r.start,
            );
        }
        raw_copy::strip(&mut out);
        Ok(out)
    }

    async fn read_visit_logs(&self, tenant: TenantId, q: &VisitLogsQuery) -> Result<VisitLogs> {
        let traces: HashSet<&str> = q
            .trace_ids
            .iter()
            .map(String::as_str)
            .take(MAX_VISIT_TRACES)
            .collect();
        let tenants = self.tenants.lock().expect("telemetry store lock");
        let mut found: Vec<&StoredLog> = tenants
            .get(&tenant)
            .into_iter()
            .flat_map(|st| &st.logs)
            .filter(|r| {
                r.source.tenant == tenant
                    && r.source.app == q.app
                    && r.source.environment == q.environment
                    && r.time >= q.from
                    && r.time < q.to
                    && (is_of_visit(r, &q.visit)
                        || (!is_browser_log(r)
                            && log_trace_id(r).is_some_and(|t| traces.contains(t))))
            })
            .collect();
        found.sort_by_key(|r| r.time);
        let over = found.len().saturating_sub(q.limit);
        Ok(VisitLogs {
            logs: found[over..]
                .iter()
                .map(|r| VisitLog::of((*r).clone()))
                .collect(),
            complete: over == 0,
        })
    }
}

/// The `limit` oldest of `matches` by `time` (or the `limit` newest when `newest`), oldest
/// first (a stable sort, so the order written breaks ties), cloned.
fn kept<'a, T: Clone + 'a>(
    matches: impl Iterator<Item = &'a T>,
    limit: usize,
    newest: bool,
    time: impl Fn(&T) -> OffsetDateTime,
) -> Vec<T> {
    if limit == 0 {
        return Vec::new();
    }
    let mut refs: Vec<&T> = matches.collect();
    refs.sort_by_key(|r| time(r));
    let skip = if newest {
        refs.len().saturating_sub(limit)
    } else {
        0
    };
    refs.into_iter().skip(skip).take(limit).cloned().collect()
}

/// [`FieldClassSource`] in memory.
#[derive(Default)]
pub struct MemoryFieldClasses {
    apps: Mutex<HashMap<(TenantId, NodeId), FieldClasses>>,
}

impl MemoryFieldClasses {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(
        &self,
        tenant: TenantId,
        app: NodeId,
        kind: FieldKind,
        name: &str,
        entry: FieldClassEntry,
    ) {
        let mut apps = self.apps.lock().expect("class lock");
        apps.entry((tenant, app))
            .or_default()
            .set(kind, name, entry);
    }
}

#[async_trait]
impl FieldClassSource for MemoryFieldClasses {
    async fn classes(&self, tenant: TenantId, app: NodeId) -> Result<Arc<FieldClasses>> {
        let apps = self.apps.lock().expect("class lock");
        Ok(Arc::new(
            apps.get(&(tenant, app)).cloned().unwrap_or_default(),
        ))
    }
}

/// [`SecretSource`] in memory: the secret values of each app.
#[derive(Default)]
pub struct MemorySecretSource {
    apps: Mutex<HashMap<(TenantId, NodeId), Vec<SecretValue>>>,
}

impl MemorySecretSource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, tenant: TenantId, app: NodeId, values: Vec<SecretValue>) {
        let mut apps = self.apps.lock().expect("secret lock");
        apps.insert((tenant, app), values);
    }
}

#[async_trait]
impl SecretSource for MemorySecretSource {
    async fn secrets(&self, identity: &SourceIdentity) -> Result<Vec<SecretValue>> {
        let apps = self.apps.lock().expect("secret lock");
        Ok(apps
            .get(&(identity.tenant, identity.app))
            .cloned()
            .unwrap_or_default())
    }
}
