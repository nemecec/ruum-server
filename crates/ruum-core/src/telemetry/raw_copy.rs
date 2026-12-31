//! Encrypted personal fields. Only a trusted visit can collect them. Only an
//! issue consent decision can request their clear values.
use super::*;
use crate::error::{ApiError, Error, ErrorCode};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use time::{Date, Duration};

pub(super) mod float_bits {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &f64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(value.to_bits())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        Ok(f64::from_bits(u64::deserialize(d)?))
    }
}

mod day_keys;
pub(super) use day_keys::{DayKeys, MemoryDayKeys, PgDayKeys};

pub(super) const RAW: &str = "ruum.raw_copy";
pub(super) const RECORD: &str = "ruum.raw_record";

/// The largest encrypted envelope (the `ruum.raw_copy` attribute) of one record,
/// in bytes. A record over it is stored without a raw copy, gets no
/// [`RecordId`] and counts in [`IngestReport::raw_copies_skipped`].
///
/// Size of an envelope: about 60 bytes of visit and day, plus for each captured
/// field its JSON name and the base64 of (12 nonce + JSON value + 16 tag), so
/// 4/3 of the value plus about 45 bytes. One value at the largest allowed size
/// ([`Limits::max_value_bytes`], 32 KiB) makes an envelope of about 43 KiB
/// (the test `an_oversized_raw_copy_keeps_the_record` measures it), so it
/// always fits. About 48 KiB of personal values per record fit in all. The cap
/// keeps a log line with a raw copy far below Loki's 250 KiB line limit
/// ([`super::lgtm::MAX_LOG_LINE`]) and a span at no more than 86 Tempo
/// attribute fragments of 768 bytes (review O-3b item 2).
pub const MAX_RAW_ENVELOPE: usize = 64 * 1024;

/// The subject from an authenticated app session and the gateway-issued visit.
/// Neither comes from the telemetry payload. The subject uses the token format.
pub struct Visit {
    pub(super) source: SourceIdentity,
    subject: String,
    id: Uuid,
}

impl Visit {
    pub(super) fn subject(&self) -> &str {
        &self.subject
    }

    pub fn new(source: SourceIdentity, subject: &str, id: Uuid) -> Result<Self> {
        check_subject(subject)?;
        Ok(Self {
            source,
            subject: subject.into(),
            id,
        })
    }
}

/// Trusted report metadata supplied by the report service. Each issue releases
/// its own hold, even when two reports refer to the same visit.
#[derive(Clone, Copy)]
pub struct ReportVisit {
    pub visit: Uuid,
    pub report: Uuid,
    pub filed_at: OffsetDateTime,
}

pub(super) fn check_subject(subject: &str) -> Result<()> {
    if subject.strip_prefix("pairwise:").is_some_and(|s| {
        s.len() == 22
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }) {
        Ok(())
    } else {
        Err(Error::Api(ApiError::new(
            ErrorCode::ValidationFailed,
            "Expected an app pairwise subject.",
        )))
    }
}

/// A locator for the gateway's private visit-to-record map. Logs use an exact
/// timestamp in Loki. Spans also use a direct trace lookup in Tempo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordId {
    pub id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    pub trace_id: Option<String>,
    /// Selection paths for the report page. Each index refers to the source
    /// field list, so duplicate names remain distinct after classification.
    #[serde(default)]
    pub available_fields: Vec<String>,
}

impl RecordId {
    /// A time at which the raw copy of this record still exists when no report holds it and
    /// the app keeps raw copies for `days` days. The ID holds the time of the capture; ten
    /// minutes less, so a capture around midnight counts for the earlier day.
    pub(crate) fn kept_without_hold(&self, days: u32) -> Option<OffsetDateTime> {
        let (seconds, _) = self.id.get_timestamp()?.to_unix();
        let at = OffsetDateTime::from_unix_timestamp(i64::try_from(seconds).ok()?).ok()?;
        Some(day_keys::deadline(
            (at - Duration::minutes(10)).date(),
            days,
        ))
    }

    pub(super) fn filter(&self, app: NodeId) -> TelemetryFilter {
        TelemetryFilter {
            signal: Some(if self.trace_id.is_some() {
                Signal::Traces
            } else {
                Signal::Logs
            }),
            app: Some(app),
            from: Some(self.time),
            to: self.time.checked_add(Duration::nanoseconds(1)),
            trace_id: self.trace_id.clone(),
            fields: vec![FieldEquals {
                key: RECORD.into(),
                value: self.id.to_string(),
            }],
            limit: Some(1),
            ..Default::default()
        }
    }
}

pub(super) type Fields = BTreeMap<String, AttrValue>;

#[derive(Default)]
pub(super) struct CapturedBatch {
    pub logs: Vec<Fields>,
    pub spans: Vec<Fields>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Slot {
    tenant: TenantId,
    app: NodeId,
    subject: String,
    visit: Uuid,
    day: Date,
}

impl Slot {
    fn aad(&self) -> String {
        format!(
            "ruum/raw/v1/{}/{}/{}/{}/{}",
            self.tenant, self.app, self.subject, self.visit, self.day
        )
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    visit: Uuid,
    day: Date,
    fields: BTreeMap<String, String>,
}

fn gone() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "The raw copy is unavailable.")
            .with_hint("raw_copy_gone"),
    )
}

fn seal(key: &PseudonymKey, aad: &str, message: &[u8]) -> Result<Vec<u8>> {
    let nonce: [u8; 12] = rand::random();
    let cipher = Aes256Gcm::new(key.as_bytes().into());
    let mut sealed = nonce.to_vec();
    sealed.extend(
        cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: message,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| Error::Internal("Could not seal a telemetry value.".into()))?,
    );
    Ok(sealed)
}

fn open(key: &PseudonymKey, aad: &str, sealed: &[u8]) -> Result<Vec<u8>> {
    let (nonce, msg) = sealed.split_at_checked(12).ok_or_else(gone)?;
    let nonce = <[u8; 12]>::try_from(nonce).map_err(|_| gone())?;
    Aes256Gcm::new(key.as_bytes().into())
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| gone())
}

fn unwrap_key(root: &PseudonymKey, slot: &Slot, sealed: &[u8]) -> Result<PseudonymKey> {
    let mut bytes = open(root, &slot.aad(), sealed)?;
    let result = PseudonymKey::from_slice(&bytes).ok_or_else(gone);
    bytes.fill(0);
    std::hint::black_box(&bytes);
    result
}

fn field_aad(slot: &Slot, id: &RecordId, field: &str) -> String {
    format!(
        "{}/{}/{}/{}/{}",
        slot.aad(),
        id.id,
        id.time.unix_timestamp_nanos(),
        id.trace_id.as_deref().unwrap_or("log"),
        field
    )
}

/// No instance caches an unwrapped day key across requests.
pub struct RawCopies {
    pub(super) days: Arc<dyn DayKeys>,
    pub(super) keys: TenantKeys,
    store: Arc<dyn TelemetryStore>,
    /// Every app of a tenant, for the erasure job (backlog T-183): the "never again" marker
    /// goes to each app, also to apps where the person has no key yet.
    pub(super) apps: Option<Arc<dyn crate::apps::store::AppStore>>,
    /// Tenant plan lookup, so raw-copy reveals also refuse records older than the plan's days
    /// (backlog T-323, T-512).
    tenants: Option<Arc<dyn crate::tenants::TenantStore>>,
    #[cfg(test)]
    pub(crate) plan_reads: std::sync::atomic::AtomicUsize,
}

/// The oldest record whose values open for a tenant ([`RawCopies::readable`]).
pub(crate) struct Readable(Option<OffsetDateTime>);

impl RawCopies {
    pub(super) fn new(
        days: Arc<dyn DayKeys>,
        keys: TenantKeys,
        store: Arc<dyn TelemetryStore>,
    ) -> Self {
        Self {
            days,
            keys,
            store,
            apps: None,
            tenants: None,
            #[cfg(test)]
            plan_reads: Default::default(),
        }
    }

    /// The app directory of the erasure job (card G-4, backlog T-183).
    pub(super) fn with_apps(mut self, apps: Arc<dyn crate::apps::store::AppStore>) -> Self {
        self.apps = Some(apps);
        self
    }

    /// Tenant lookup for plan-based retention checks on raw-copy reads (backlog T-323, T-512).
    pub(super) fn with_tenants(mut self, tenants: Arc<dyn crate::tenants::TenantStore>) -> Self {
        self.tenants = Some(tenants);
        self
    }

    pub(super) async fn attach(
        &self,
        identity: &SourceIdentity,
        visit: &Visit,
        days: u32,
        batch: &mut ClassifiedBatch,
        captured: CapturedBatch,
        report: &mut IngestReport,
    ) -> Result<Vec<RecordId>> {
        let now = crate::now();
        if days == 0
            || captured
                .logs
                .iter()
                .chain(&captured.spans)
                .all(Fields::is_empty)
        {
            return Ok(vec![]);
        }
        let slot = Slot {
            tenant: identity.tenant,
            app: identity.app,
            subject: visit.subject.clone(),
            visit: visit.id,
            day: now.date(),
        };
        let root = self.keys.telemetry_raw_key(slot.tenant).await?;
        let candidate = PseudonymKey::from_bytes(rand::random());
        let sealed = seal(&root, &slot.aad(), candidate.as_bytes())?;
        let Some(winner) = self.days.acquire(&slot, days, sealed, now).await? else {
            return Ok(vec![]);
        };
        let key = unwrap_key(&root, &slot, &winner)?;
        let mut ids = Vec::new();
        let logs = batch
            .logs
            .iter_mut()
            .zip(captured.logs)
            .map(|(r, fields)| (r.time, None, &mut r.attributes, fields));
        let spans = batch
            .spans
            .iter_mut()
            .zip(captured.spans)
            .map(|(r, fields)| (r.start, Some(r.trace_id.clone()), &mut r.attributes, fields));
        for (time, trace_id, attrs, fields) in logs.chain(spans) {
            if fields.is_empty() {
                continue;
            }
            let id = RecordId {
                id: Uuid::now_v7(),
                time,
                trace_id,
                available_fields: fields.keys().cloned().collect(),
            };
            let mut env = Envelope {
                visit: visit.id,
                day: slot.day,
                fields: BTreeMap::new(),
            };
            for (field, value) in fields {
                let mut bytes = serde_json::to_vec(&value)
                    .map_err(|_| Error::Internal("Could not encode a personal value.".into()))?;
                let encrypted = seal(&key, &field_aad(&slot, &id, &field), &bytes);
                bytes.fill(0);
                std::hint::black_box(&bytes);
                env.fields.insert(field, STANDARD.encode(encrypted?));
            }
            let encoded = serde_json::to_string(&env)
                .map_err(|_| Error::Internal("Could not encode a raw copy.".into()))?;
            if encoded.len() > MAX_RAW_ENVELOPE {
                // Keep the classified record; only its raw copy is left out.
                report.raw_copies_skipped += 1;
                continue;
            }
            attrs.push(StoredAttribute::text(RECORD, id.id.to_string()));
            attrs.push(StoredAttribute::text(RAW, encoded));
            ids.push(id);
        }
        Ok(ids)
    }

    /// Set the expiry of a report hold. Pass None when the issue closes.
    /// A retry cannot move the 30-day ceiling beyond the first hold. Only the keys of the
    /// reporter `subject` are held: another person's keys of the same visit (one browser, two
    /// accounts) keep their normal retention (Kimi review of G-4, round 4, finding 2).
    pub async fn hold_raw_copy(
        &self,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
        visit: ReportVisit,
        until: Option<OffsetDateTime>,
    ) -> Result<()> {
        self.hold_raw_copy_at(tenant, app, subject, visit, until, 0)
            .await
    }

    /// [`Self::hold_raw_copy`] at the report's hold `generation` (card X-2): a call with a
    /// lower generation than the report's last one changes nothing, so a stale release after a
    /// reopen never ends the newer hold.
    pub async fn hold_raw_copy_at(
        &self,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
        visit: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
    ) -> Result<()> {
        let now = crate::now();
        if until.is_some_and(|t| {
            t <= now || visit.filed_at > now || t - visit.filed_at > Duration::days(30)
        }) {
            return Err(Error::Api(ApiError::new(
                ErrorCode::ValidationFailed,
                "A hold must end within 30 days.",
            )));
        }
        self.days
            .hold(tenant, app, subject, visit, until, generation, now)
            .await
    }

    /// The days of the tenant's plan as a limit for [`Self::reveal_readable`]: one read of the
    /// tenant for a whole preview or reveal, however many records it opens.
    pub(crate) async fn readable(&self, tenant: TenantId) -> Result<Readable> {
        let Some(tenants) = &self.tenants else {
            return Ok(Readable(None));
        };
        #[cfg(test)]
        self.plan_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let plan = tenants.find(tenant).await?.plan;
        let floor = super::retention::readable_from(plan, crate::now());
        Ok(Readable(Some(floor)))
    }

    /// [`Self::reveal_readable`] for one call.
    pub(crate) async fn reveal_into_issue(
        &self,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
        records: &[RecordId],
        fields: &[String],
    ) -> Result<BTreeMap<Uuid, BTreeMap<String, AttrValue>>> {
        let readable = self.readable(tenant).await?;
        self.reveal_readable(&readable, tenant, app, subject, records, fields)
            .await
    }

    /// The caller verifies the reporter's consent and passes locators from its
    /// trusted visit map. A missing record, key or requested field fails the whole request.
    /// `readable` comes from [`Self::readable`] of the same tenant: an older record is gone.
    /// Crate-private: the issue reveal (`telemetry/issue_reveal.rs`, card X-2) and the preview of a
    /// report are the only callers outside tests (backlog T-173).
    pub(crate) async fn reveal_readable(
        &self,
        readable: &Readable,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
        records: &[RecordId],
        fields: &[String],
    ) -> Result<BTreeMap<Uuid, BTreeMap<String, AttrValue>>> {
        check_subject(subject)?;
        if records.len() > 256 || fields.len() > 256 {
            return Err(Error::Api(ApiError::new(
                ErrorCode::ValidationFailed,
                "Too many records or fields.",
            )));
        }
        if readable
            .0
            .is_some_and(|floor| records.iter().any(|r| r.time < floor))
        {
            return Err(gone());
        }
        let mut result = BTreeMap::new();
        for record in records {
            let encoded = self
                .store
                .raw_record(tenant, app, record)
                .await?
                .ok_or_else(gone)?;
            let env: Envelope = serde_json::from_str(&encoded).map_err(|_| gone())?;
            let slot = Slot {
                tenant,
                app,
                subject: subject.into(),
                visit: env.visit,
                day: env.day,
            };
            let wrapped = self
                .days
                .lookup(&slot, crate::now())
                .await?
                .ok_or_else(gone)?;
            let root = self.keys.telemetry_raw_key(tenant).await?;
            let key = unwrap_key(&root, &slot, &wrapped)?;
            let mut selected = BTreeMap::new();
            for name in fields {
                let ciphertext = STANDARD
                    .decode(env.fields.get(name).ok_or_else(gone)?)
                    .map_err(|_| gone())?;
                let mut bytes = open(&key, &field_aad(&slot, record, name), &ciphertext)?;
                let value = serde_json::from_slice(&bytes).map_err(|_| gone());
                bytes.fill(0);
                std::hint::black_box(&bytes);
                selected.insert(name.clone(), value?);
            }
            result.insert(record.id, selected);
        }
        Ok(result)
    }

    /// The source that wrote a record of a report ([`TelemetryStore::raw_record_source`]).
    pub(super) async fn source_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        record: &RecordId,
    ) -> Result<SourceIdentity> {
        self.store
            .raw_record_source(tenant, app, record)
            .await?
            .filter(|s| s.tenant == tenant && s.app == app)
            .ok_or_else(gone)
    }

    pub async fn shred_end_user(
        &self,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
    ) -> Result<u64> {
        check_subject(subject)?;
        self.days.shred(tenant, app, subject).await
    }

    pub async fn sweep(&self, tenant: TenantId) -> Result<u64> {
        self.days.sweep(tenant, crate::now()).await
    }
}

pub(super) fn private_filter(f: &TelemetryFilter) -> bool {
    f.fields.iter().any(|eq| eq.key == RAW || eq.key == RECORD)
}

pub(super) fn record_id_of(log: &StoredLog) -> Option<Uuid> {
    attr(&log.attributes, RECORD)
        .and_then(StoredValue::as_text)
        .and_then(|s| Uuid::parse_str(s).ok())
}

pub(super) fn strip_log(log: &mut StoredLog) {
    log.attributes.retain(|a| a.key != RAW && a.key != RECORD);
}

pub(super) fn strip(batch: &mut ClassifiedBatch) {
    for log in &mut batch.logs {
        strip_log(log);
    }
    for span in &mut batch.spans {
        span.attributes.retain(|a| a.key != RAW && a.key != RECORD);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_key_and_a_field_authenticate_their_location() {
        let tenant = PseudonymKey::from_bytes(rand::random());
        let day_key = PseudonymKey::from_bytes(rand::random());
        let slot = Slot {
            tenant: TenantId::new(),
            app: NodeId::new(),
            subject: "pairwise:abcdefghijklmnopqrstuv".into(),
            visit: Uuid::now_v7(),
            day: crate::now().date(),
        };
        let wrapped = seal(&tenant, &slot.aad(), day_key.as_bytes()).unwrap();
        assert!(unwrap_key(&tenant, &slot, &wrapped).unwrap() == day_key);
        let other_visit = Slot {
            visit: Uuid::now_v7(),
            ..slot.clone()
        };
        assert!(unwrap_key(&tenant, &other_visit, &wrapped).is_err());
        let id = RecordId {
            id: Uuid::now_v7(),
            time: crate::now(),
            trace_id: None,
            available_fields: vec![],
        };
        let aad = field_aad(&slot, &id, "fields[0].name");
        let sealed = seal(&day_key, &aad, b"example").unwrap();
        assert!(open(&day_key, &aad, &sealed).unwrap() == b"example");
        assert!(open(&day_key, &field_aad(&slot, &id, "fields[1].name"), &sealed).is_err());
        let other_record = RecordId {
            id: Uuid::now_v7(),
            ..id
        };
        assert!(
            open(
                &day_key,
                &field_aad(&slot, &other_record, "fields[0].name"),
                &sealed
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn sweep_advances_past_live_keys_and_bounds_each_pass() {
        let days = MemoryDayKeys::default();
        let now = crate::now();
        let base = Slot {
            tenant: TenantId::new(),
            app: NodeId::new(),
            subject: "pairwise:abcdefghijklmnopqrstuv".into(),
            visit: Uuid::nil(),
            day: now.date(),
        };
        for i in 0..=day_keys::SWEEP_LIMIT {
            let slot = Slot {
                visit: Uuid::from_u128(i as u128),
                ..base.clone()
            };
            let retention = if i == 0 { 30 } else { 1 };
            days.acquire(&slot, retention, vec![0; 60], now)
                .await
                .unwrap();
        }
        let later = now + Duration::days(2);
        assert_eq!(
            days.sweep(base.tenant, later).await.unwrap(),
            day_keys::SWEEP_LIMIT as u64 - 1
        );
        assert_eq!(days.sweep(base.tenant, later).await.unwrap(), 1);
        assert_eq!(days.sweep(base.tenant, later).await.unwrap(), 0);
        assert!(days.lookup(&base, later).await.unwrap().is_some());
    }

    /// Card X-2: a hold call with a lower generation than the report's last one changes
    /// nothing. A stale release after a reopen's hold keeps the key past its base retention;
    /// the release at the current generation ends it.
    #[tokio::test]
    async fn a_stale_release_never_ends_a_newer_hold() {
        let days = MemoryDayKeys::default();
        let now = crate::now();
        let slot = Slot {
            tenant: TenantId::new(),
            app: NodeId::new(),
            subject: "pairwise:abcdefghijklmnopqrstuv".into(),
            visit: Uuid::now_v7(),
            day: now.date(),
        };
        days.acquire(&slot, 1, vec![0; 60], now).await.unwrap();
        let report = ReportVisit {
            visit: slot.visit,
            report: Uuid::now_v7(),
            filed_at: now,
        };
        let (t, a, s) = (slot.tenant, slot.app, slot.subject.as_str());
        let until = Some(now + Duration::days(10));
        days.hold(t, a, s, report, until, 0, now).await.unwrap();
        days.hold(t, a, s, report, None, 1, now).await.unwrap(); // the close
        days.hold(t, a, s, report, until, 2, now).await.unwrap(); // the reopen
        days.hold(t, a, s, report, None, 1, now).await.unwrap(); // the stale close, late
        let after_base = now + Duration::days(3);
        assert!(days.lookup(&slot, after_base).await.unwrap().is_some());
        days.hold(t, a, s, report, None, 2, now).await.unwrap(); // a close at the current generation
        assert!(days.lookup(&slot, after_base).await.unwrap().is_none());
    }

    /// Kimi review of G-4, round 4, finding 2: one visit (one browser) can carry the keys of
    /// two people. A report holds only the reporter's keys; the other person's keys keep their
    /// normal retention. A release still ends a hold of another subject that the report holds.
    #[tokio::test]
    async fn a_report_holds_only_the_reporters_keys() {
        let days = MemoryDayKeys::default();
        let now = crate::now();
        let alice = Slot {
            tenant: TenantId::new(),
            app: NodeId::new(),
            subject: "pairwise:aaaaaaaaaaaaaaaaaaaaaa".into(),
            visit: Uuid::now_v7(),
            day: now.date(),
        };
        let bob = Slot {
            subject: "pairwise:bbbbbbbbbbbbbbbbbbbbbb".into(),
            ..alice.clone()
        };
        days.acquire(&alice, 1, vec![1; 60], now).await.unwrap();
        days.acquire(&bob, 1, vec![2; 60], now).await.unwrap();
        let report = ReportVisit {
            visit: alice.visit,
            report: Uuid::now_v7(),
            filed_at: now,
        };
        let (t, a) = (alice.tenant, alice.app);
        let until = Some(now + Duration::days(10));
        days.hold(t, a, &alice.subject, report, until, 0, now)
            .await
            .unwrap();
        let after_base = now + Duration::days(3);
        assert!(days.lookup(&alice, after_base).await.unwrap().is_some());
        assert!(
            days.lookup(&bob, after_base).await.unwrap().is_none(),
            "a report of Alice kept Bob's key"
        );
        // A hold of Bob's key under this report (made by an earlier release of the code) ends
        // with the report's release.
        days.hold(t, a, &bob.subject, report, until, 1, now)
            .await
            .unwrap();
        assert!(days.lookup(&bob, after_base).await.unwrap().is_some());
        days.hold(t, a, &alice.subject, report, None, 2, now)
            .await
            .unwrap();
        assert!(days.lookup(&alice, after_base).await.unwrap().is_none());
        assert!(days.lookup(&bob, after_base).await.unwrap().is_none());
    }
}
