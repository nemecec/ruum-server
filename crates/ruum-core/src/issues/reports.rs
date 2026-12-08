//! Reports from the report widget (card X-2, with G-4): the `issue_reports` rows, the hold of
//! the encrypted raw copies (hook point for card O-3b), [`IssueService::file_report`] for G-4,
//! revealed-value projection (people with `edit` see values; agents see pseudonyms), and the
//! sweep that deletes `reporter_email` 30 days after close (decision 0006-19, review R13).

use super::service::{IssueService, PlatformIssue};
use super::store::{NewFullReport, ReportHoldChange};
use super::{Issue, IssueSource, RevealedField, invalid_at};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::secret;
use crate::ids::{NodeId, TenantId};
use crate::journal::Written;
use crate::privacy::Pseudonym;
use crate::services::Services;
use crate::tenants::mail::check_address;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

/// The longest raw-copy hold from report creation (design 9.7; `issue_reports` check in
/// migration 0011).
pub const MAX_RAW_COPY_HOLD: Duration = Duration::days(30);

/// How long `reporter_email` stays after the issue closes before the sweep deletes it (decision
/// 0006-19, review R13).
pub const REPORTER_EMAIL_RETENTION: Duration = Duration::days(30);

/// Default lifetime of a receipt token when no explicit expiry is given.
pub const DEFAULT_RECEIPT_LIFETIME: Duration = Duration::days(90);

/// Prefix of a generated issue receipt token (`secret::random_secret` adds 256 random bits, well
/// above the 128-bit floor of decision 0006-19).
pub const RECEIPT_TOKEN_PREFIX: &str = "ruum_rcpt_";

/// How often the background sweeper checks for due `reporter_email` deletions and expired holds.
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(300);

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
/// [`RawCopy::reveal_into_issue`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RevealedEntry {
    /// The decrypted raw value (shown to people with `edit` on this issue only).
    pub value: Value,
    /// The keyed pseudonym of the same value (shown to agents with `edit` unless consent says
    /// otherwise; design 9.7 "revealed values and agents").
    pub pseudonym: Pseudonym,
}

/// The stored form of a revealed field inside `issue_reports.revealed` (JSONB).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredReveal {
    pub values: Vec<Value>,
    pub pseudonyms: Vec<Pseudonym>,
    /// False in step 3 unless the consent text explicitly grants agents raw access (design 9.7).
    #[serde(default)]
    pub allow_agents: bool,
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

/// Border to the encrypted raw-copy store of telemetry (card O-3b,
/// `crates/ruum-core/src/telemetry/raw_copy.rs`).
///
/// Card O-3b implements this trait and registers it with [`IssueService::set_raw_copy`]. Until
/// O-3b lands, [`NoRawCopy`] is installed; unit and integration tests use [`MemoryRawCopy`].
#[async_trait]
pub trait RawCopy: Send + Sync {
    /// Holds the raw copies of `visit_id` until `until` (at most 30 days from report creation).
    /// Returns `Ok(true)` if the raw copy exists and is held, or `Ok(false)` if it was already
    /// deleted/expired.
    async fn hold_raw_copy(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        issue: NodeId,
        until: OffsetDateTime,
    ) -> Result<bool>;

    /// Releases this issue's hold on `visit_id` (called when the issue closes, expires after 30
    /// days, or is purged).
    async fn release_hold(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        issue: NodeId,
    ) -> Result<()>;

    /// Returns whether the encrypted raw copy of `(tenant, app, visit_id, reporter)` still exists.
    async fn has_raw_copy(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        reporter: &str,
    ) -> Result<bool>;

    /// Decrypts the named `fields` from the reporter's own encrypted raw copy of `visit_id`, only
    /// into this issue. Returns [`raw_copy_gone`] if the raw copy or end-user key is gone.
    async fn reveal_into_issue(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        reporter: &str,
        fields: &[String],
    ) -> Result<BTreeMap<String, Vec<RevealedEntry>>>;
}

/// Default no-op [`RawCopy`] used until card O-3b wires its implementation. Defers hold checks
/// to `issue_reports.raw_copy_hold_until`.
pub struct NoRawCopy;

#[async_trait]
impl RawCopy for NoRawCopy {
    async fn hold_raw_copy(
        &self,
        _tenant: TenantId,
        _app: Option<NodeId>,
        _visit_id: &str,
        _issue: NodeId,
        _until: OffsetDateTime,
    ) -> Result<bool> {
        Ok(true)
    }

    async fn release_hold(
        &self,
        _tenant: TenantId,
        _app: Option<NodeId>,
        _visit_id: &str,
        _issue: NodeId,
    ) -> Result<()> {
        Ok(())
    }

    async fn has_raw_copy(
        &self,
        _tenant: TenantId,
        _app: Option<NodeId>,
        _visit_id: &str,
        _reporter: &str,
    ) -> Result<bool> {
        Ok(true)
    }

    async fn reveal_into_issue(
        &self,
        _tenant: TenantId,
        _app: Option<NodeId>,
        _visit_id: &str,
        _reporter: &str,
        _fields: &[String],
    ) -> Result<BTreeMap<String, Vec<RevealedEntry>>> {
        Ok(BTreeMap::new())
    }
}

type VisitKey = (TenantId, Option<NodeId>, String, String);

#[derive(Default)]
struct MemoryRawCopyInner {
    /// `(tenant, app, visit_id, reporter) -> field -> entries`.
    records: HashMap<VisitKey, BTreeMap<String, Vec<RevealedEntry>>>,
    /// Visits whose raw copy has been deleted/shredded.
    gone: HashSet<VisitKey>,
    /// Active holds keyed by `(tenant, issue_node_id)`.
    holds: HashMap<(TenantId, NodeId), OffsetDateTime>,
    /// Number of times `release_hold` was called for `(tenant, issue_node_id)`.
    releases: HashMap<(TenantId, NodeId), usize>,
}

/// In-memory [`RawCopy`] for unit and integration tests: stores per-visit `personal` field values
/// and their pseudonyms, tracks holds and releases, and returns [`raw_copy_gone`] once expired or
/// shredded.
#[derive(Default)]
pub struct MemoryRawCopy {
    inner: Mutex<MemoryRawCopyInner>,
}

impl MemoryRawCopy {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryRawCopyInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Inserts a personal field entry for a visit.
    pub fn insert(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: impl Into<String>,
        reporter: impl Into<String>,
        field: impl Into<String>,
        entry: RevealedEntry,
    ) {
        let key = (tenant, app, visit_id.into(), reporter.into());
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

    /// Marks the raw copy of a visit as deleted/shredded (simulating TTL expiry or erasure).
    pub fn expire_raw_copy(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        reporter: &str,
    ) {
        let key = (tenant, app, visit_id.to_string(), reporter.to_string());
        let mut inner = self.lock();
        inner.records.remove(&key);
        inner.gone.insert(key);
    }

    /// Active hold deadline for an issue, if held.
    pub fn hold_until(&self, tenant: TenantId, issue: NodeId) -> Option<OffsetDateTime> {
        self.lock().holds.get(&(tenant, issue)).copied()
    }

    /// How many times `release_hold` ran for an issue.
    pub fn released_count(&self, tenant: TenantId, issue: NodeId) -> usize {
        self.lock()
            .releases
            .get(&(tenant, issue))
            .copied()
            .unwrap_or(0)
    }
}

#[async_trait]
impl RawCopy for MemoryRawCopy {
    async fn hold_raw_copy(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        issue: NodeId,
        until: OffsetDateTime,
    ) -> Result<bool> {
        let mut inner = self.lock();
        let any_gone = inner
            .gone
            .iter()
            .any(|(t, a, v, _)| *t == tenant && *a == app && v == visit_id);
        if any_gone {
            return Ok(false);
        }
        inner.holds.insert((tenant, issue), until);
        Ok(true)
    }

    async fn release_hold(
        &self,
        tenant: TenantId,
        _app: Option<NodeId>,
        _visit_id: &str,
        issue: NodeId,
    ) -> Result<()> {
        let mut inner = self.lock();
        inner.holds.remove(&(tenant, issue));
        *inner.releases.entry((tenant, issue)).or_insert(0) += 1;
        Ok(())
    }

    async fn has_raw_copy(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        reporter: &str,
    ) -> Result<bool> {
        let key = (tenant, app, visit_id.to_string(), reporter.to_string());
        Ok(!self.lock().gone.contains(&key))
    }

    async fn reveal_into_issue(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
        visit_id: &str,
        reporter: &str,
        fields: &[String],
    ) -> Result<BTreeMap<String, Vec<RevealedEntry>>> {
        let key = (tenant, app, visit_id.to_string(), reporter.to_string());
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

/// Input of [`IssueService::file_report`] (internal API for card G-4, run 27).
#[derive(Clone, Debug)]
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
    /// Pairwise pseudonym of the reporter (`^[A-Za-z0-9_-]{1,64}$`).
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
    /// Whether the app keeps encrypted raw copies and this report should place a hold.
    pub hold_raw_copy: bool,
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
    pub holds_expired: u64,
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
    if (1..=64).contains(&r.len())
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Ok(())
    } else {
        Err(invalid_at(
            "reporter must be 1 to 64 identifier characters",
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
                invalid_at("reporter_email is not a valid email address", "/reporter_email")
            })?;
        }
        let written = self
            .file_platform_issue(
                s,
                tenant,
                app,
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
                },
            )
            .await?;
        let issue_id = written.value.node.id;
        let now = crate::now();
        let (receipt_token, receipt_token_hash, receipt_expires_at) = if req.reporter_member {
            (None, None, None)
        } else {
            let token = secret::random_secret(RECEIPT_TOKEN_PREFIX);
            let hash = secret::sha256(&token);
            (Some(token), Some(hash), Some(now + DEFAULT_RECEIPT_LIFETIME))
        };
        let raw_copy_hold_until = if req.hold_raw_copy {
            let until = capped_hold_until(now, None);
            if self
                .raw_copy()
                .hold_raw_copy(tenant, Some(app), &req.visit_id, issue_id, until)
                .await?
            {
                Some(until)
            } else {
                None
            }
        } else {
            None
        };
        let included: Vec<String> = req
            .choices
            .iter()
            .filter_map(|(f, c)| (*c == FieldChoice::Include).then(|| f.clone()))
            .collect();
        let mut revealed_map = Map::new();
        if !included.is_empty() && raw_copy_hold_until.is_some() {
            let decrypted = self
                .raw_copy()
                .reveal_into_issue(tenant, Some(app), &req.visit_id, &req.reporter, &included)
                .await?;
            for (field, entries) in decrypted {
                let stored = StoredReveal::from_entries(entries, false);
                revealed_map.insert(
                    field,
                    serde_json::to_value(&stored)
                        .map_err(|e| Error::Internal(format!("revealed entry: {e}")))?,
                );
            }
        }
        let choices_json = Value::Object(
            req.choices
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.as_str().to_string())))
                .collect(),
        );
        self.store()
            .insert_full_report(
                tenant,
                issue_id,
                NewFullReport {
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
                    raw_copy_hold_until,
                    receipt_token_hash,
                    receipt_expires_at,
                    revealed: Value::Object(revealed_map),
                    refused_fields: Vec::new(),
                    created_at: now,
                },
            )
            .await?;
        Ok(FiledReport {
            issue: written,
            receipt_token,
        })
    }

    /// Computes the `issue_reports` hold/email update when an issue's status changes (card X-2):
    ///
    /// - Closing (`from != Closed`, `to == Closed`): clears `raw_copy_hold_until` and schedules
    ///   `reporter_email` deletion for `now + 30 days`.
    /// - Reopening (`from == Closed`, `to != Closed`): if `now < report.created_at + 30 days` (so
    ///   the 30-day hold window can still apply), clears `reporter_email_delete_at` and re-applies
    ///   the hold up to `report.created_at + 30 days` when the raw copy still exists. Once 30 days
    ///   have passed since the report, reopening neither re-applies a hold nor resets the email
    ///   deletion clock (preserving the 30-day cap and data minimization).
    pub(crate) async fn plan_report_hold_change(
        &self,
        tenant: TenantId,
        issue_id: NodeId,
        app_id: Option<NodeId>,
        from: super::IssueStatus,
        to: super::IssueStatus,
        now: OffsetDateTime,
    ) -> Result<(Option<ReportHoldChange>, Option<(Option<NodeId>, String)>)> {
        if from == to {
            return Ok((None, None));
        }
        let Some(report) = self.store().report_full(tenant, issue_id).await? else {
            return Ok((None, None));
        };
        if to == super::IssueStatus::Closed {
            let change = ReportHoldChange::Close {
                delete_email_at: now + REPORTER_EMAIL_RETENTION,
            };
            let release = Some((app_id, report.visit_id));
            return Ok((Some(change), release));
        }
        if from == super::IssueStatus::Closed {
            let cap = report.created_at + MAX_RAW_COPY_HOLD;
            if now < cap {
                let hold_until = if self
                    .raw_copy()
                    .hold_raw_copy(tenant, app_id, &report.visit_id, issue_id, cap)
                    .await?
                {
                    Some(cap)
                } else {
                    None
                };
                return Ok((Some(ReportHoldChange::Reopen { hold_until }), None));
            }
        }
        Ok((None, None))
    }

    /// Deletes due `reporter_email` values (30 days after close) and releases raw-copy holds that
    /// have reached their 30-day deadline.
    pub async fn sweep_reports(&self, now: OffsetDateTime) -> Result<ReportSweep> {
        let res = self.store().sweep_reports(now).await?;
        let holds_expired = res.expired_holds.len() as u64;
        for h in res.expired_holds {
            if let Err(e) = self
                .raw_copy()
                .release_hold(h.tenant_id, h.app_node_id, &h.visit_id, h.issue_node_id)
                .await
            {
                tracing::warn!(
                    tenant = %h.tenant_id,
                    issue = %h.issue_node_id,
                    error = %e,
                    "releasing an expired raw-copy hold failed"
                );
            }
        }
        Ok(ReportSweep {
            emails_deleted: res.emails_deleted,
            holds_expired,
        })
    }
}

/// Runs [`IssueService::sweep_reports`] every `every`, for ever.
pub async fn run_sweeper(issues: Arc<IssueService>, every: std::time::Duration) {
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        match issues.sweep_reports(crate::now()).await {
            Ok(s) if s != ReportSweep::default() => tracing::info!(?s, "swept issue reports"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "the issue report sweep failed"),
        }
    }
}
