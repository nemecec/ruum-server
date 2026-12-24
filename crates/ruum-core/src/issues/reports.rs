//! Reports from the report widget (card X-2, with G-4): the `issue_reports` rows, the hold of
//! the encrypted raw copies through the [`RawCopy`] border (O-3b's `RawCopies`,
//! `telemetry/issue_reveal.rs`), [`IssueService::file_report`] for G-4, revealed-value
//! projection (people with `edit` see values; agents see pseudonyms), and the sweep that deletes
//! `reporter_email` 30 days after close (decision 0006-19, review R13).

use super::service::{IssueService, PlatformIssue};
use super::store::{FullReportRow, NewFullReport, ReportHoldChange};
use super::{Issue, IssueSource, RevealedField, invalid_at};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::secret;
use crate::ids::{NodeId, TenantId};
use crate::journal::Written;
use crate::privacy::Pseudonym;
use crate::services::Services;
use crate::telemetry::raw_copy::{RecordId, ReportVisit};
use crate::telemetry::retention::holds_for;
use crate::tenants::mail::check_address;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

/// The longest raw-copy hold from report creation (design 9.7; `issue_reports` check in
/// migration 0011).
pub const MAX_RAW_COPY_HOLD: Duration = Duration::days(30);

/// How long `reporter_email` stays after the issue closes before the sweep deletes it (decision
/// 0006-19, review R13).
pub const REPORTER_EMAIL_RETENTION: Duration = Duration::days(30);

/// How long the values that a reporter shared stay after the issue closes (the person's decision 6
/// of 2026-12-22). A reopen starts the time again.
pub const SHARED_VALUES_RETENTION: Duration = Duration::days(30);

/// Default lifetime of a receipt token when no explicit expiry is given.
pub const DEFAULT_RECEIPT_LIFETIME: Duration = Duration::days(90);

/// Prefix of a generated issue receipt token (`secret::random_secret` adds 256 random bits, well
/// above the 128-bit floor of decision 0006-19).
pub const RECEIPT_TOKEN_PREFIX: &str = "ruum_rcpt_";

/// How often the background sweeper checks for due `reporter_email` deletions and expired holds.
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(300);

/// Reports per page of the hold sync of the report sweep.
pub const SYNC_PAGE: i64 = 200;

/// Hint of `409 conflict` when the encrypted raw copy is no longer available.
pub const RAW_COPY_GONE_HINT: &str = "raw_copy_gone";

/// `409 conflict` with hint `raw_copy_gone`.
pub fn raw_copy_gone() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the encrypted raw copy of this report is no longer available",
        )
        .with_hint(RAW_COPY_GONE_HINT),
    )
}

/// The reporter's choice for one `personal` field of a report (`IssueReport.choices`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldChoice {
    Include,
    Pseudonymise,
    Remove,
}

impl FieldChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            FieldChoice::Include => "include",
            FieldChoice::Pseudonymise => "pseudonymise",
            FieldChoice::Remove => "remove",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "include" => Some(FieldChoice::Include),
            "pseudonymise" => Some(FieldChoice::Pseudonymise),
            "remove" => Some(FieldChoice::Remove),
            _ => None,
        }
    }
}

/// One decrypted value of a `personal` field together with its keyed pseudonym, returned by
/// [`RawCopy::reveal_into_issue`]. `Debug` never prints the value (backlog T-200).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RevealedEntry {
    /// The decrypted raw value (shown to people with `edit` on this issue only).
    pub value: Value,
    /// The keyed pseudonym of the same value (shown to agents with `edit` unless consent says
    /// otherwise; design 9.7 "revealed values and agents").
    pub pseudonym: Pseudonym,
}

/// The stored form of a revealed field inside `issue_reports.revealed` (JSONB). `Debug` never
/// prints the values (backlog T-200).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredReveal {
    pub values: Vec<Value>,
    pub pseudonyms: Vec<Pseudonym>,
    /// False in step 3 unless the consent text explicitly grants agents raw access (design 9.7).
    #[serde(default)]
    pub allow_agents: bool,
}

/// What `Debug` prints instead of a personal value or an e-mail address (backlog T-200).
pub(crate) const REDACTED: &str = "[redacted]";

/// The `Debug` text of `n` redacted values.
pub(crate) fn redacted_values(n: usize) -> String {
    format!("[{n} redacted]")
}

/// The `Debug` text of an optional e-mail address: whether there is one, never the address.
pub(crate) fn redacted_email(email: &Option<String>) -> &'static str {
    if email.is_some() { REDACTED } else { "None" }
}

impl std::fmt::Debug for RevealedEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevealedEntry")
            .field("value", &format_args!("{REDACTED}"))
            .field("pseudonym", &self.pseudonym)
            .finish()
    }
}

impl std::fmt::Debug for StoredReveal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredReveal")
            .field(
                "values",
                &format_args!("{}", redacted_values(self.values.len())),
            )
            .field("pseudonyms", &self.pseudonyms)
            .field("allow_agents", &self.allow_agents)
            .finish()
    }
}

impl StoredReveal {
    pub fn from_entries(entries: Vec<RevealedEntry>, allow_agents: bool) -> Self {
        let mut values = Vec::with_capacity(entries.len());
        let mut pseudonyms = Vec::with_capacity(entries.len());
        for e in entries {
            values.push(e.value);
            pseudonyms.push(e.pseudonym);
        }
        Self {
            values,
            pseudonyms,
            allow_agents,
        }
    }
}

/// Projects `issue_reports.revealed` for a reader with `edit` on the issue: people see the
/// decrypted values, while agents see the keyed pseudonyms unless `allow_agents` is true (design
/// 9.7 "revealed values and agents", review S2).
pub fn project_revealed(raw: &Value, caller_is_user: bool) -> Vec<RevealedField> {
    let Some(map) = raw.as_object() else {
        return Vec::new();
    };
    let mut out: Vec<RevealedField> = map
        .iter()
        .filter_map(|(field, entry)| {
            let stored: StoredReveal = serde_json::from_value(entry.clone()).ok()?;
            let values = if caller_is_user || stored.allow_agents {
                stored.values
            } else {
                stored
                    .pseudonyms
                    .into_iter()
                    .filter_map(|p| serde_json::to_value(p).ok())
                    .collect()
            };
            Some(RevealedField {
                field: field.clone(),
                values,
            })
        })
        .collect();
    out.sort_by(|a, b| a.field.cmp(&b.field));
    out
}

/// Where the encrypted raw copy of a report lives (card O-3b): the app, the reporter's pairwise
/// subject, the visit and the record locators of the gateway's visit map. Built from the
/// `issue_reports` row ([`report_raw_copy`]), never from a client value.
#[derive(Clone)]
pub struct ReportRawCopy {
    pub tenant: TenantId,
    pub app: NodeId,
    /// `pairwise:<reporter>` (the token format of an app session subject).
    pub subject: String,
    pub visit: ReportVisit,
    pub records: Vec<RecordId>,
    /// The report's hold generation (`issue_reports.raw_hold_gen`): O-3b ignores a hold call
    /// older than the report's last one.
    pub generation: i64,
}

/// The `ReportRawCopy` of a report row, or `None` when the row cannot name its raw copy (no app,
/// or a visit ID that is not 32 hex characters). `None` means "the raw copy is gone".
pub fn report_raw_copy(
    tenant: TenantId,
    app: Option<NodeId>,
    report: &FullReportRow,
) -> Option<ReportRawCopy> {
    let app = app?;
    let visit = Uuid::try_parse(&report.visit_id).ok()?;
    let records: Vec<RecordId> = serde_json::from_value(report.raw_records.clone()).ok()?;
    Some(ReportRawCopy {
        tenant,
        app,
        subject: format!("pairwise:{}", report.reporter),
        visit: ReportVisit {
            visit,
            report: report.issue_node_id.0,
            filed_at: report.created_at,
        },
        records,
        generation: report.raw_hold_gen,
    })
}

/// Border to the encrypted raw copies of telemetry (card O-3b,
/// `crates/ruum-core/src/telemetry/raw_copy.rs`). The real implementation is
/// `telemetry::raw_copy::RawCopies` (`telemetry/issue_reveal.rs`); unit tests use
/// [`MemoryRawCopy`] through [`IssueService::set_raw_copy`].
#[async_trait]
pub trait RawCopy: Send + Sync {
    /// Sets this report's hold on its visit: `Some(until)` holds until then (at most 30 days
    /// after the report), `None` releases it (the issue closed).
    async fn hold(&self, r: &ReportRawCopy, until: Option<OffsetDateTime>) -> Result<()>;

    /// Whether O-3b already has this report's generation and hold state, so the sweep can skip
    /// both the hold upsert and the key-existence unwrap (backlog T-185).
    async fn hold_matches(
        &self,
        _r: &ReportRawCopy,
        _until: Option<OffsetDateTime>,
        _now: OffsetDateTime,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Whether the encrypted values of the report can still be decrypted.
    async fn exists(&self, r: &ReportRawCopy) -> Result<bool>;

    /// Decrypts the named `fields` of the reporter's own records, only for this issue: per
    /// field, the values with their keyed pseudonyms. A record or key that is gone fails the
    /// whole call with [`raw_copy_gone`].
    async fn reveal(
        &self,
        r: &ReportRawCopy,
        fields: &[String],
    ) -> Result<BTreeMap<String, Vec<RevealedEntry>>>;
}

type VisitKey = (TenantId, Uuid, String);

#[derive(Default)]
struct MemoryRawCopyInner {
    /// `(tenant, visit, subject) -> field -> entries`.
    records: HashMap<VisitKey, BTreeMap<String, Vec<RevealedEntry>>>,
    /// Visits whose raw copy has been deleted/shredded.
    gone: HashSet<VisitKey>,
    /// Holds keyed by `(tenant, issue_node_id)`: the end (none when released) and the
    /// generation of the last call.
    holds: HashMap<(TenantId, NodeId), (Option<OffsetDateTime>, i64)>,
    /// Number of releases (`hold(None)`) for `(tenant, issue_node_id)`.
    releases: HashMap<(TenantId, NodeId), usize>,
    /// Total `hold` calls observed (for tests verifying T-185 skips).
    hold_calls: usize,
    /// Total `exists` calls observed (for tests verifying T-185 skips).
    exists_calls: usize,
    /// Tests: every `hold` call fails while set.
    fail_holds: bool,
    /// Tests: visits whose raw copy is erased right after their next `exists` (an erasure that
    /// wins between `exists` and `reveal`).
    erase_after_exists: HashSet<VisitKey>,
}

/// In-memory [`RawCopy`] for unit and integration tests: stores per-visit `personal` field values
/// and their pseudonyms, tracks holds and releases, and returns [`raw_copy_gone`] once expired or
/// shredded.
#[derive(Default)]
pub struct MemoryRawCopy {
    inner: Mutex<MemoryRawCopyInner>,
}

fn memory_key(tenant: TenantId, visit_id: &str, reporter: &str) -> VisitKey {
    (
        tenant,
        Uuid::try_parse(visit_id).unwrap_or_default(),
        format!("pairwise:{reporter}"),
    )
}

impl MemoryRawCopy {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryRawCopyInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Inserts a personal field entry for the visit `visit_id` of `reporter` (the
    /// `issue_reports` values). `app` is not part of the memory key.
    pub fn insert(
        &self,
        tenant: TenantId,
        _app: Option<NodeId>,
        visit_id: &str,
        reporter: &str,
        field: impl Into<String>,
        entry: RevealedEntry,
    ) {
        let key = memory_key(tenant, visit_id, reporter);
        let mut inner = self.lock();
        inner.gone.remove(&key);
        inner
            .records
            .entry(key)
            .or_default()
            .entry(field.into())
            .or_default()
            .push(entry);
    }

    /// Like [`Self::insert`], but the field then has this one entry only.
    pub fn set(
        &self,
        tenant: TenantId,
        visit_id: &str,
        reporter: &str,
        field: impl Into<String>,
        entry: RevealedEntry,
    ) {
        let key = memory_key(tenant, visit_id, reporter);
        let mut inner = self.lock();
        inner.gone.remove(&key);
        inner
            .records
            .entry(key)
            .or_default()
            .insert(field.into(), vec![entry]);
    }

    /// Marks the raw copy of a visit as deleted/shredded (simulating TTL expiry or erasure).
    pub fn expire_raw_copy(&self, tenant: TenantId, visit_id: &str, reporter: &str) {
        let key = memory_key(tenant, visit_id, reporter);
        let mut inner = self.lock();
        inner.records.remove(&key);
        inner.gone.insert(key);
    }

    /// Tests: the next `exists` of this visit still finds the raw copy, and then it is erased,
    /// as an erasure that comes between `exists` and `reveal` (backlog T-231).
    pub fn erase_after_exists(&self, tenant: TenantId, visit_id: &str, reporter: &str) {
        let key = memory_key(tenant, visit_id, reporter);
        self.lock().erase_after_exists.insert(key);
    }

    /// Tests: makes every `hold` call fail (`true`) or work again (`false`).
    pub fn fail_holds(&self, fail: bool) {
        self.lock().fail_holds = fail;
    }

    /// Active hold deadline for an issue, if held.
    pub fn hold_until(&self, tenant: TenantId, issue: NodeId) -> Option<OffsetDateTime> {
        self.lock()
            .holds
            .get(&(tenant, issue))
            .and_then(|(t, _)| *t)
    }

    /// How many holds of the tenant are on now (tests of backlog T-231).
    pub fn active_holds(&self, tenant: TenantId) -> usize {
        self.lock()
            .holds
            .iter()
            .filter(|((t, _), (until, _))| *t == tenant && until.is_some())
            .count()
    }

    /// How many times the hold of an issue was released.
    pub fn released_count(&self, tenant: TenantId, issue: NodeId) -> usize {
        self.lock()
            .releases
            .get(&(tenant, issue))
            .copied()
            .unwrap_or(0)
    }

    pub fn hold_calls(&self) -> usize {
        self.lock().hold_calls
    }

    pub fn exists_calls(&self) -> usize {
        self.lock().exists_calls
    }
}

#[async_trait]
impl RawCopy for MemoryRawCopy {
    async fn hold(&self, r: &ReportRawCopy, until: Option<OffsetDateTime>) -> Result<()> {
        let issue = (r.tenant, NodeId(r.visit.report));
        let mut inner = self.lock();
        inner.hold_calls += 1;
        if inner.fail_holds {
            return Err(Error::Internal("the raw-copy store is unavailable".into()));
        }
        // As O-3b: a call older than the report's last one changes nothing.
        if inner
            .holds
            .get(&issue)
            .is_some_and(|(_, g)| *g > r.generation)
        {
            return Ok(());
        }
        inner.holds.insert(issue, (until, r.generation));
        if until.is_none() {
            *inner.releases.entry(issue).or_insert(0) += 1;
        }
        Ok(())
    }

    async fn hold_matches(
        &self,
        r: &ReportRawCopy,
        until: Option<OffsetDateTime>,
        _now: OffsetDateTime,
    ) -> Result<bool> {
        let issue = (r.tenant, NodeId(r.visit.report));
        let key = (r.tenant, r.visit.visit, r.subject.clone());
        let inner = self.lock();
        if inner.fail_holds {
            return Ok(false);
        }
        if until.is_some() && inner.gone.contains(&key) {
            return Ok(false);
        }
        Ok(inner
            .holds
            .get(&issue)
            .is_some_and(|(h, g)| *g == r.generation && *h == until))
    }

    async fn exists(&self, r: &ReportRawCopy) -> Result<bool> {
        let key = (r.tenant, r.visit.visit, r.subject.clone());
        let mut inner = self.lock();
        inner.exists_calls += 1;
        let found = !inner.gone.contains(&key);
        if inner.erase_after_exists.remove(&key) {
            inner.records.remove(&key);
            inner.gone.insert(key);
        }
        Ok(found)
    }

    async fn reveal(
        &self,
        r: &ReportRawCopy,
        fields: &[String],
    ) -> Result<BTreeMap<String, Vec<RevealedEntry>>> {
        let key = (r.tenant, r.visit.visit, r.subject.clone());
        let inner = self.lock();
        if inner.gone.contains(&key) {
            return Err(raw_copy_gone());
        }
        let mut out = BTreeMap::new();
        if let Some(by_field) = inner.records.get(&key) {
            for f in fields {
                if let Some(entries) = by_field.get(f) {
                    out.insert(f.clone(), entries.clone());
                }
            }
        }
        Ok(out)
    }
}

/// Whether the stored choices of a report remove a field.
fn removes_a_field(choices: &Value) -> bool {
    choices.as_object().is_some_and(|m| {
        m.values()
            .any(|c| c.as_str() == Some(FieldChoice::Remove.as_str()))
    })
}

/// Whether a report places no hold: the reporter removed a field, and all fields of a person's
/// visit and day have one key, so a hold for another field would keep the removed value longer
/// than without a report (review T-5, PV-4). The other fields can be allowed while the key lives.
fn holds_no_key(removes: bool, records: &[RecordId]) -> bool {
    removes && !records.is_empty()
}

/// Computes a hold deadline that never exceeds 30 days from `created_at` (matching the check
/// constraint on `issue_reports.raw_copy_hold_until` in migration 0011).
pub fn capped_hold_until(
    created_at: OffsetDateTime,
    requested: Option<OffsetDateTime>,
) -> OffsetDateTime {
    let max = created_at + MAX_RAW_COPY_HOLD;
    match requested {
        Some(t) if t < max => t,
        _ => max,
    }
}

/// Input of [`IssueService::file_report`] (internal API for card G-4, run 27). No `Debug`: it
/// holds the reporter's email.
#[derive(Clone)]
pub struct FileReport {
    pub parent_id: NodeId,
    pub template_id: String,
    /// The reporter-authored title (saved on both the issue and `issue_reports.report_title` so
    /// later edits by others never leak through `resolveIssueReceipt`).
    pub title: String,
    pub fields: Map<String, Value>,
    pub body: String,
    pub fingerprint: Option<String>,
    pub deployment_id: Option<Uuid>,
    /// Gateway-issued visit ID (`^[0-9a-f]{32}$`; never a client value).
    pub visit_id: String,
    /// The reporter: the 22 characters after `pairwise:` of the app session subject (the
    /// `issue_reports.reporter` column holds no colon). The raw copy is keyed by the full subject.
    pub reporter: String,
    /// True when the reporter is a signed-in member/guest of the tenant.
    pub reporter_member: bool,
    /// Optional reply email typed by the reporter; deleted 30 days after the issue closes.
    pub reporter_email: Option<String>,
    /// Per-field choices for every `personal` field of the attached visit records.
    pub choices: BTreeMap<String, FieldChoice>,
    /// Report context (`route`, `browser`, `screen`, `app_version`).
    pub context: Value,
    pub screenshot_node_id: Option<Uuid>,
    pub records: i32,
    /// The locators of the attached records from the gateway's trusted visit-to-record map
    /// (O-3b `RecordId`); never from a client.
    pub raw_records: Vec<RecordId>,
    /// Whether the app keeps encrypted raw copies and this report should place a hold.
    pub hold_raw_copy: bool,
    /// The reference of a failed answer of Ruum's API (card ERR-1) that the reporter's page saw
    /// (card G-4): `links.error_reference` of the issue.
    pub error_reference: Option<String>,
}

/// Output of [`IssueService::file_report`].
#[derive(Clone)]
pub struct FiledReport {
    pub issue: Written<Issue>,
    /// Shown ONCE to a non-member reporter (`/r#<token>`); only its SHA-256 hash is stored.
    /// `None` for member reporters.
    pub receipt_token: Option<String>,
}

impl std::fmt::Debug for FiledReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FiledReport")
            .field("issue_id", &self.issue.value.node.id)
            .field(
                "receipt_token",
                &self.receipt_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

/// Counts of one report sweep (`IssueService::sweep_reports`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReportSweep {
    pub emails_deleted: u64,
    pub values_deleted: u64,
    pub holds_expired: u64,
    /// Reports of the last 30 days whose O-3b hold the sweep set to their issue's status.
    pub holds_synced: u64,
    /// `report` issues without their report row that the sweep removed (backlog T-231).
    pub unfinished_removed: u64,
}

/// How old a `report` issue without its report row must be before the sweep removes it: three
/// times [`REPORT_ROW_DEADLINE`] (backlog T-231).
pub const UNFINISHED_REPORT_AGE: Duration = Duration::minutes(15);

/// The report row of an issue is written within this time of the issue node, or never: the
/// stores refuse a later row (`IssueStore::insert_full_report`), so the report sweep never
/// removes an issue whose filing is still under way (backlog T-231, Kimi re-check of REPORT-4).
/// A filing takes seconds; the gateway gives up on the core after 10 seconds.
pub const REPORT_ROW_DEADLINE: Duration = Duration::minutes(5);

/// The longest a statement of the report row's transaction may run, and the longest it may
/// idle between statements (Postgres ends it then): with [`REPORT_ROW_DEADLINE`] well below
/// [`UNFINISHED_REPORT_AGE`] (backlog T-231).
pub const REPORT_ROW_TX_LIMIT: Duration = Duration::seconds(60);

/// `409`: the issue of a report is gone, or older than [`REPORT_ROW_DEADLINE`].
pub fn report_row_too_late() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the issue of this report is gone or was made too long ago for its report",
        )
        .with_hint("send the report again"),
    )
}

/// Whether a failed filing may have made the issue node (backlog T-231): a refusal (`4xx`) comes
/// before it; any other error may come after its commit.
fn may_have_made_the_issue(e: &Error) -> bool {
    match e {
        Error::Api(_) => e.http_status() >= 500,
        _ => true,
    }
}

fn check_visit_id(v: &str) -> Result<()> {
    if v.len() == 32 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(invalid_at(
            "visit_id must be 32 lowercase hex characters",
            "/visit_id",
        ))
    }
}

fn check_reporter(r: &str) -> Result<()> {
    if r.len() == 22
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(())
    } else {
        Err(invalid_at(
            "reporter must be the 22 characters of a pairwise subject",
            "/reporter",
        ))
    }
}

impl IssueService {
    /// Files a user report issue and creates its `issue_reports` row (internal API for card G-4;
    /// `docs/STEP3.md` "Issues and reports").
    ///
    /// - Files the `report` issue with `app` as actor (`file_platform_issue`).
    /// - For a non-member reporter, mints a 256-bit receipt token (`ruum_rcpt_...`), stores only
    ///   its SHA-256 hash, and returns the plaintext token once in [`FiledReport::receipt_token`].
    /// - Places a raw-copy hold (at most 30 days from creation) through [`RawCopy::hold_raw_copy`]
    ///   when `req.hold_raw_copy` is true.
    /// - Decrypts any field the reporter chose to `include` at report time into this issue's
    ///   report row only.
    ///
    /// All or nothing (card REPORT-4, backlog T-231): the issue's ID is chosen first, the raw
    /// copy is held and read before anything is written, and when the issue or its report row
    /// cannot be written, the issue node is removed again ([`crate::nodes::NodeStore::discard_created`])
    /// and the hold released, so no issue stays without its report and the same report can be
    /// sent again. The writes and their undoing run in a task of their own: a request dropped
    /// meanwhile (a timeout, a closed connection) never stops between them.
    pub async fn file_report(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        req: FileReport,
    ) -> Result<FiledReport> {
        check_visit_id(&req.visit_id)?;
        check_reporter(&req.reporter)?;
        if let Some(email) = req.reporter_email.as_deref() {
            check_address(email).map_err(|_| {
                invalid_at(
                    "reporter_email is not a valid email address",
                    "/reporter_email",
                )
            })?;
        }
        let visit = Uuid::try_parse(&req.visit_id)
            .map_err(|_| invalid_at("visit_id must be 32 hex characters", "/visit_id"))?;
        let services = s.clone();
        tokio::spawn(async move {
            let issues = services.issues.clone();
            issues
                .file_report_whole(&services, tenant, app, visit, req)
                .await
        })
        .await
        .map_err(|e| Error::Internal(format!("filing the report stopped: {e}")))?
    }

    /// The part of [`Self::file_report`] that writes, in its own task.
    async fn file_report_whole(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        visit: Uuid,
        req: FileReport,
    ) -> Result<FiledReport> {
        let issue_id = NodeId::new();
        let now = crate::now();
        let (receipt_token, receipt_token_hash, receipt_expires_at) = if req.reporter_member {
            (None, None, None)
        } else {
            let token = secret::random_secret(RECEIPT_TOKEN_PREFIX);
            let hash = secret::sha256(&token);
            (
                Some(token),
                Some(hash),
                Some(now + DEFAULT_RECEIPT_LIFETIME),
            )
        };
        let raw = ReportRawCopy {
            tenant,
            app,
            subject: format!("pairwise:{}", req.reporter),
            visit: ReportVisit {
                visit,
                report: issue_id.0,
                filed_at: now,
            },
            records: req.raw_records.clone(),
            generation: 0,
        };
        // The raw copy first, before the issue exists: a failure here leaves nothing but a hold
        // on an issue ID that is never used, and that hold is released.
        let rc = self.raw_copy(s);
        let mut held = false;
        let undo_hold = |held: bool| {
            let (rc, raw) = (rc.clone(), raw.clone());
            async move {
                if held && let Err(e) = rc.hold(&raw, None).await {
                    tracing::warn!(%tenant, report = %raw.visit.report,
                        error = %crate::providers::store::error_text(&e),
                        "could not release the raw-copy hold of a report that was not filed; it ends by itself");
                }
            }
        };
        let mut raw_copy_hold_until = None;
        let removes = req.choices.values().any(|c| *c == FieldChoice::Remove);
        let until = match self
            .hold_end(s, tenant, app, removes, &req.raw_records, now, now)
            .await?
        {
            Some(until) if req.hold_raw_copy => Some(until),
            _ => None,
        };
        if let Some(until) = until {
            // The shared key of a removed value gets no hold, not even a short one.
            let hold = if holds_no_key(removes, &req.raw_records) {
                Ok(())
            } else {
                held = true;
                rc.hold(&raw, Some(until)).await
            };
            let exists = match hold {
                Ok(()) => rc.exists(&raw).await,
                Err(e) => Err(e),
            };
            match exists {
                Ok(e) => raw_copy_hold_until = e.then_some(until),
                Err(e) => {
                    undo_hold(held).await;
                    return Err(e);
                }
            }
        }
        let included: Vec<String> = req
            .choices
            .iter()
            .filter(|(_, c)| **c == FieldChoice::Include)
            .map(|(f, _)| f.clone())
            .collect();
        let mut revealed_map = Map::new();
        if !included.is_empty() && raw_copy_hold_until.is_some() {
            // The raw copy can go between `exists` and `reveal` (an erasure wins): then the
            // report is filed without the values and without a hold, never left half filed
            // (Kimi review of G-4, draft 4).
            let decrypted = match rc.reveal(&raw, &included).await {
                Ok(d) => d,
                Err(e) if crate::telemetry::issue_reveal::is_gone(&e) => {
                    raw_copy_hold_until = None;
                    BTreeMap::new()
                }
                Err(e) => {
                    undo_hold(held).await;
                    return Err(e);
                }
            };
            for (field, entries) in decrypted {
                let stored = StoredReveal::from_entries(entries, false);
                match serde_json::to_value(&stored) {
                    Ok(v) => {
                        revealed_map.insert(field, v);
                    }
                    Err(e) => {
                        undo_hold(held).await;
                        return Err(Error::Internal(format!("revealed entry: {e}")));
                    }
                }
            }
        }
        let choices_json = Value::Object(
            req.choices
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.as_str().to_string())))
                .collect(),
        );
        let raw_records = match serde_json::to_value(&req.raw_records) {
            Ok(v) => v,
            Err(e) => {
                undo_hold(held).await;
                return Err(Error::Internal(format!("record locators: {e}")));
            }
        };
        let written = match self
            .file_platform_issue_as(
                s,
                tenant,
                app,
                Some(issue_id),
                PlatformIssue {
                    parent_id: req.parent_id,
                    source: IssueSource::Report,
                    template_id: req.template_id,
                    title: req.title.clone(),
                    fields: req.fields,
                    body: req.body,
                    fingerprint: req.fingerprint,
                    parent_issue_id: None,
                    deployment_id: req.deployment_id,
                    error_reference: req.error_reference.clone(),
                },
            )
            .await
        {
            Ok(w) => w,
            Err(e) => {
                // A refusal before the node (a `4xx`) made nothing; any other failure may come
                // after the node's commit.
                if may_have_made_the_issue(&e) {
                    self.discard_report_issue(s, tenant, app, issue_id).await;
                }
                undo_hold(held).await;
                return Err(e);
            }
        };
        let row = NewFullReport {
            visit_id: req.visit_id,
            reporter: req.reporter,
            reporter_member: req.reporter_member,
            reporter_email: req.reporter_email,
            reporter_email_delete_at: None,
            choices: choices_json,
            context: req.context,
            report_title: req.title,
            screenshot_node_id: req.screenshot_node_id,
            records: req.records,
            raw_records,
            raw_copy_hold_until,
            receipt_token_hash,
            receipt_expires_at,
            revealed: Value::Object(revealed_map),
            refused_fields: Vec::new(),
            created_at: now,
        };
        if let Err(e) = self.insert_report_row(tenant, issue_id, row).await {
            self.discard_report_issue(s, tenant, app, issue_id).await;
            undo_hold(held).await;
            return Err(e);
        }
        Ok(FiledReport {
            issue: written,
            receipt_token,
        })
    }

    /// Until when a report of `created_at` shows its raw copies as there: 30 days, or less by the
    /// plan's log days ([`holds_for`]), the time of the hold. A report that holds no key ([`holds_no_key`]) shows the time that the copies
    /// have without a report, by today's setting of the app; when a key goes earlier, the sync
    /// of the report ends the shown time. `None`: that time is over.
    #[allow(clippy::too_many_arguments)]
    async fn hold_end(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        removes: bool,
        records: &[RecordId],
        created_at: OffsetDateTime,
        now: OffsetDateTime,
    ) -> Result<Option<OffsetDateTime>> {
        let plan = s.tenants.find(tenant).await?.plan;
        let mut until = capped_hold_until(created_at, Some(created_at + holds_for(plan)));
        if holds_no_key(removes, records) {
            let days = s
                .apps
                .store()
                .get_app(tenant, app)
                .await?
                .map_or(0, |a| a.settings.raw_copy_days);
            for r in records {
                match r.kept_without_hold(days) {
                    Some(end) => until = until.min(end),
                    None => return Ok(None),
                }
            }
        }
        Ok((until > now).then_some(until))
    }

    /// Writes the `issue_reports` row of a new report issue.
    async fn insert_report_row(
        &self,
        tenant: TenantId,
        issue: NodeId,
        row: NewFullReport,
    ) -> Result<()> {
        #[cfg(test)]
        if self
            .fail_report_rows
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal(
                "test: the issue_reports row was not written".into(),
            ));
        }
        self.store().insert_full_report(tenant, issue, row).await
    }

    /// Removes the issue node of a report that could not be filed (backlog T-231), as the app
    /// that made it; true when it is gone now. A passing failure gets five more tries over about
    /// three seconds; then the node stays for the next report sweep ([`Self::sweep_reports`]),
    /// and a warning names it (no data of the report is in it: the title and fields that the
    /// reporter typed only). A node that someone else touched meanwhile (`409` without a time to
    /// wait) stays.
    async fn discard_report_issue(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        issue: NodeId,
    ) -> bool {
        let ctx = super::service::platform_ctx(tenant, app);
        let mut tries = 0u64;
        loop {
            match s.nodes.discard_created(&ctx, issue).await {
                Ok(()) => return true,
                // Never made, or gone already.
                Err(Error::Api(a)) if a.code == ErrorCode::NotFound => return false,
                // Another change of the tree that still runs is not "someone changed it".
                Err(Error::Api(a))
                    if a.retry_after.is_none()
                        && matches!(
                            a.code,
                            ErrorCode::Conflict | ErrorCode::PreconditionFailed
                        ) =>
                {
                    tracing::info!(%tenant, %issue,
                        "the issue of a report that was not filed stays: someone changed it");
                    return false;
                }
                Err(e) => {
                    tries += 1;
                    if tries >= 6 {
                        tracing::warn!(%tenant, %issue,
                            error = %crate::providers::store::error_text(&e),
                            "could not remove the issue of a report that was not filed; the report sweep tries again");
                        return false;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200 * tries)).await;
                }
            }
        }
    }

    /// Computes the `issue_reports` hold/email update when an issue's status changes (card X-2):
    ///
    /// - Closing (`from != Closed`, `to == Closed`): clears `raw_copy_hold_until` and schedules
    ///   `reporter_email` deletion for `now + 30 days`.
    /// - Reopening (`from == Closed`, `to != Closed`): if `now < report.created_at + 30 days` (or
    ///   less, by the plan's log days: [`holds_for`]; so
    ///   the 30-day hold window can still apply) and the raw copy still exists, clears
    ///   `reporter_email_delete_at` and shows the hold until `report.created_at + 30 days`; when
    ///   the raw copy is gone the deletion date stays (backlog T-200), and when the copy turns
    ///   out gone only after the commit, the hold sync gives the e-mail a date again. Once
    ///   30 days have passed since the report, reopening neither holds again nor stops the email
    ///   deletion (the 30-day cap and data minimisation).
    ///
    /// Only reads here: the O-3b hold follows the committed status afterwards
    /// ([`Self::sync_hold`]), so a refused write (`412`) changes no hold (Kimi review of X-2).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn plan_report_hold_change(
        &self,
        s: &Services,
        tenant: TenantId,
        issue_id: NodeId,
        app_id: Option<NodeId>,
        from: super::IssueStatus,
        to: super::IssueStatus,
        now: OffsetDateTime,
    ) -> Result<Option<ReportHoldChange>> {
        if from == to {
            return Ok(None);
        }
        let Some(report) = self.store().report_full(tenant, issue_id).await? else {
            return Ok(None);
        };
        if to == super::IssueStatus::Closed {
            return Ok(Some(ReportHoldChange::Close {
                delete_email_at: now + REPORTER_EMAIL_RETENTION,
            }));
        }
        if from == super::IssueStatus::Closed {
            let plan = s.tenants.find(tenant).await?.plan;
            let kept = report.created_at + holds_for(plan);
            let cap = capped_hold_until(report.created_at, Some(kept));
            if now < cap {
                let hold_until = match report_raw_copy(tenant, app_id, &report) {
                    Some(raw) if self.raw_copy(s).exists(&raw).await? => {
                        let removes = removes_a_field(&report.choices);
                        self.hold_end(
                            s,
                            tenant,
                            raw.app,
                            removes,
                            &raw.records,
                            report.created_at,
                            now,
                        )
                        .await?
                    }
                    _ => None,
                };
                return Ok(Some(ReportHoldChange::Reopen { hold_until }));
            }
        }
        Ok(None)
    }

    /// Makes the O-3b hold of one report follow its issue's status as read: released when the
    /// issue is closed, held until `raw_copy_hold_until` when it is open. O-3b's hold call is
    /// idempotent and keeps its 30-day ceiling. Returns `Ok(true)` when a hold sync ran and
    /// `Ok(false)` when O-3b already had this generation and state (backlog T-185).
    async fn sync_report_hold(
        &self,
        s: &Services,
        app: Option<NodeId>,
        status: super::IssueStatus,
        report: &FullReportRow,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let Some(raw) = report_raw_copy(report.tenant_id, app, report) else {
            return Ok(false);
        };
        // A smaller plan keeps the log records, and the copies in them, for a shorter time: the
        // hold follows it, and so does the time that the reporter sees.
        let mut until = None;
        if status != super::IssueStatus::Closed
            && let Some(shown) = report.raw_copy_hold_until.filter(|t| *t > now)
        {
            let plan = s.tenants.find(report.tenant_id).await?.plan;
            let kept = report.created_at + holds_for(plan);
            until = Some(shown.min(kept)).filter(|t| *t > now);
            if kept < shown {
                let (id, generation) = (report.issue_node_id, report.raw_hold_gen);
                let store = self.store();
                match until {
                    Some(t) => {
                        store
                            .shorten_shown_hold(report.tenant_id, id, generation, t)
                            .await?;
                    }
                    None => {
                        let delete_email_at = now + REPORTER_EMAIL_RETENTION;
                        store
                            .clear_shown_hold(report.tenant_id, id, generation, delete_email_at)
                            .await?;
                    }
                }
            }
        }
        let rc = self.raw_copy(s);
        let hold = until.filter(|_| !holds_no_key(removes_a_field(&report.choices), &raw.records));
        // Skip both the O-3b hold upsert and the key-unwrapping `exists` check when O-3b already
        // has this report's exact generation and hold state (backlog T-185).
        if (until.is_none() || hold.is_some()) && rc.hold_matches(&raw, hold, now).await? {
            return Ok(false);
        }
        rc.hold(&raw, hold).await?;
        // An open issue whose raw copy is gone (its close released the hold and the base
        // retention had passed before the reopen's hold landed: the close did happen, and O-3b
        // never revives a key) shows no hold; reveal requests already answer `raw_copy_gone`.
        if until.is_some() && !rc.exists(&raw).await? {
            self.store()
                .clear_shown_hold(
                    report.tenant_id,
                    report.issue_node_id,
                    report.raw_hold_gen,
                    now + REPORTER_EMAIL_RETENTION,
                )
                .await?;
        }
        Ok(true)
    }

    /// [`Self::sync_report_hold`] for `issue` right after its status write committed, from
    /// fresh reads. A failure is logged; the report sweep syncs every recent report anyway.
    pub(crate) async fn sync_hold(&self, s: &Services, tenant: TenantId, issue: NodeId) {
        let result: Result<()> = async {
            let Some((app, status, report)) = self.store().report_with_issue(tenant, issue).await?
            else {
                return Ok(());
            };
            self.sync_report_hold(s, app, status, &report, crate::now())
                .await?;
            Ok(())
        }
        .await;
        if let Err(e) = result {
            tracing::warn!(
                %tenant,
                %issue,
                error = %e,
                "syncing the raw-copy hold after an issue status change failed; the sweep retries"
            );
        }
    }

    /// Deletes due `reporter_email` values and the values that the reporter shared (30 days after
    /// close; the person's decision 6 of 2026-12-22), clears the shown hold time of
    /// holds that reached their end (O-3b ends a hold at its `until` by itself), and makes the
    /// O-3b hold of every report of the last 30 days follow its issue's status. Runs under a
    /// cluster-wide non-blocking advisory lock so only one replica sweeps at a time, and skips
    /// reports whose generation and hold state O-3b already has (backlog T-185).
    pub async fn sweep_reports(&self, s: &Services, now: OffsetDateTime) -> Result<ReportSweep> {
        let Some(_lock) = self.store().try_lock_report_sweep().await? else {
            return Ok(ReportSweep::default());
        };
        let res = self.store().sweep_reports(now).await?;
        let since = now - MAX_RAW_COPY_HOLD - Duration::days(1);
        let mut after = None;
        let mut holds_synced = 0;
        loop {
            let page = self.store().recent_reports(since, after, SYNC_PAGE).await?;
            let full = page.len() as i64 == SYNC_PAGE;
            for (app, status, report) in &page {
                match self.sync_report_hold(s, *app, *status, report, now).await {
                    Ok(true) => holds_synced += 1,
                    Ok(false) => {}
                    Err(e) => tracing::warn!(
                        tenant = %report.tenant_id,
                        issue = %report.issue_node_id,
                        error = %e,
                        "syncing a raw-copy hold failed; the next sweep retries"
                    ),
                }
            }
            match page.last() {
                Some((_, _, r)) if full => after = Some((r.tenant_id, r.issue_node_id)),
                _ => break,
            }
        }
        // Report issues whose filing stopped between the issue and its row (backlog T-231): the
        // undoing of `file_report` did not run or did not reach the database. Only issues older
        // than a filing can take, and only those nobody else touched (`discard_created`).
        let mut unfinished_removed = 0;
        // A failure here never stops the sweep's other work: the next sweep tries again.
        let unfinished = self
            .store()
            .unfinished_reports(now - UNFINISHED_REPORT_AGE, SYNC_PAGE)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %crate::providers::store::error_text(&e),
                    "reading unfinished report issues failed; the next sweep tries again");
                Vec::new()
            });
        for (tenant, issue, app) in unfinished {
            if self.discard_report_issue(s, tenant, app, issue).await {
                unfinished_removed += 1;
            }
        }
        Ok(ReportSweep {
            emails_deleted: res.emails_deleted,
            values_deleted: res.values_deleted,
            holds_expired: res.expired_holds.len() as u64,
            holds_synced,
            unfinished_removed,
        })
    }
}

/// Runs [`IssueService::sweep_reports`] every `every`, for ever.
pub async fn run_sweeper(services: Services, every: std::time::Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match services.issues.sweep_reports(&services, crate::now()).await {
            Ok(s) if s != ReportSweep::default() => tracing::info!(?s, "swept issue reports"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "the issue report sweep failed"),
        }
    }
}
