//! The border of the issue rows (`issues`, `issue_reports`; migration 0011): the trait
//! [`IssueStore`], with [`super::memory::MemoryIssueStore`] and
//! [`super::postgres::PgIssueStore`].
//!
//! Every method names the tenant and every query filters by it. A version of an issue (its
//! content) is written with the node, its `typed_nodes` row, the journal entries and the row in
//! one unit ([`IssueStore::write_version`]).

use super::reports::StoredReveal;
use super::reveal::RevealFieldState;
use super::{Assignee, IssueContent, IssueSource, IssueStatus};
use crate::actor::Context;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::Written;
use crate::mailing::IssueRevealFields;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;
use time::OffsetDateTime;
use uuid::Uuid;

/// One row of `issues`: what boards filter and sort by, copied from the content, and the
/// counts of an error issue.
#[derive(Clone, Debug, PartialEq)]
pub struct IssueRow {
    pub tenant_id: TenantId,
    pub node_id: NodeId,
    pub status: IssueStatus,
    pub source: IssueSource,
    pub template_id: String,
    pub template_version: String,
    pub app_node_id: Option<NodeId>,
    pub fingerprint: Option<String>,
    pub parent_issue_id: Option<Uuid>,
    pub deployment_id: Option<Uuid>,
    pub assignee: Option<Assignee>,
    pub occurrences: i64,
    pub hours: super::errors::HourlyCounts,
    pub users: i32,
    pub first_seen_at: Option<OffsetDateTime>,
    pub last_seen_at: Option<OffsetDateTime>,
    pub first_version_id: Option<Uuid>,
    pub muted_until: Option<OffsetDateTime>,
    pub closed_at: Option<OffsetDateTime>,
    pub updated_at: OffsetDateTime,
}

impl IssueRow {
    /// The row of a new issue with this content (no counts yet). `closed_at` is set when the
    /// content is closed. The app link comes from the content here only (see [`IssueRow::apply`]).
    pub fn new(tenant: TenantId, node: NodeId, c: &IssueContent, now: OffsetDateTime) -> Self {
        let mut row = IssueRow {
            tenant_id: tenant,
            node_id: node,
            status: c.status,
            source: c.source,
            template_id: String::new(),
            template_version: String::new(),
            app_node_id: c.links.app_id,
            fingerprint: None,
            parent_issue_id: None,
            deployment_id: None,
            assignee: None,
            occurrences: 0,
            hours: Default::default(),
            users: 0,
            first_seen_at: None,
            last_seen_at: None,
            first_version_id: None,
            muted_until: None,
            closed_at: None,
            updated_at: now,
        };
        row.apply(c, now);
        row
    }

    /// Copies the fields of the content into the row (the counts stay). Closing sets
    /// `closed_at` (O-3a reads it for regressions); any other status clears it.
    ///
    /// The app link stays: it is set when the row is made, no change of an issue changes
    /// `links.app_id`, and the purge of the app clears the row's link while the content keeps
    /// it as history ([`IssueStore::app_purged`]). So a later change never writes a purged app
    /// back into the row (its foreign key; Kimi review of X-1, finding 4).
    pub fn apply(&mut self, c: &IssueContent, now: OffsetDateTime) {
        self.closed_at = match (c.status, self.status, self.closed_at) {
            (IssueStatus::Closed, IssueStatus::Closed, Some(t)) => Some(t),
            (IssueStatus::Closed, _, _) => Some(now),
            _ => None,
        };
        self.status = c.status;
        self.source = c.source;
        self.template_id = c.template_ref.template_id.clone();
        self.template_version = c.template_ref.version.clone();
        self.fingerprint = c.links.fingerprint.clone();
        self.parent_issue_id = c.links.parent_issue_id;
        self.deployment_id = c.links.deployment_id;
        self.assignee = c.assignee;
        self.muted_until = c.muted_until;
        self.updated_at = now;
    }
}

/// One row of `issue_reports`, as `getIssue` shows it to a caller with `edit` (X-2 and G-4
/// write these rows; X-1 only reads them). `Debug` never prints revealed values (T-200).
#[derive(Clone, PartialEq)]
pub struct ReportRow {
    pub reporter: String,
    pub reporter_member: bool,
    pub email_given: bool,
    /// Field name to choice (`include`, `pseudonymise`, `remove`).
    pub choices: Value,
    /// `route`, `browser`, `screen`, `app_version`.
    pub context: Value,
    pub screenshot_node_id: Option<Uuid>,
    pub records: i32,
    pub raw_copy_hold_until: Option<OffsetDateTime>,
    /// Revealed `personal` field values (`field -> StoredReveal` JSONB). Never sent raw to agents.
    pub revealed: Value,
}

/// Full row of `issue_reports`, used internally by receipt lookup, reveal requests, holds, and
/// `reporter_email` deletion (card X-2). `Debug` never prints the e-mail address, the revealed
/// values or the receipt hash (backlog T-200).
#[derive(Clone, PartialEq)]
pub struct FullReportRow {
    pub tenant_id: TenantId,
    pub issue_node_id: NodeId,
    pub visit_id: String,
    pub reporter: String,
    pub reporter_member: bool,
    pub reporter_email: Option<String>,
    pub reporter_email_delete_at: Option<OffsetDateTime>,
    pub choices: Value,
    pub context: Value,
    /// Reporter-authored title at filing time (never overwritten by later edits to the issue).
    pub report_title: String,
    pub screenshot_node_id: Option<Uuid>,
    pub records: i32,
    /// The O-3b record locators of the attached records (`[RecordId]` as JSON).
    pub raw_records: Value,
    /// The shown end of the hold (O-3b keeps the real hold in `telemetry_raw_holds`).
    pub raw_copy_hold_until: Option<OffsetDateTime>,
    /// SHA-256 of the receipt token (never plaintext).
    pub receipt_token_hash: Option<[u8; 32]>,
    pub receipt_expires_at: Option<OffsetDateTime>,
    pub revealed: Value,
    pub refused_fields: Vec<String>,
    pub created_at: OffsetDateTime,
    /// Counts the status changes that move the O-3b hold; every hold call carries it.
    pub raw_hold_gen: i64,
    /// Counts the reporter's decisions (`decideIssueReveal`).
    pub decision_gen: i64,
}

impl std::fmt::Debug for ReportRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReportRow")
            .field("reporter", &self.reporter)
            .field("reporter_member", &self.reporter_member)
            .field("email_given", &self.email_given)
            .field("choices", &self.choices)
            .field("context", &self.context)
            .field("screenshot_node_id", &self.screenshot_node_id)
            .field("records", &self.records)
            .field("raw_copy_hold_until", &self.raw_copy_hold_until)
            .field("revealed", &format_args!("{}", super::reports::REDACTED))
            .finish()
    }
}

impl std::fmt::Debug for FullReportRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use super::reports::{REDACTED, redacted_email};
        f.debug_struct("FullReportRow")
            .field("tenant_id", &self.tenant_id)
            .field("issue_node_id", &self.issue_node_id)
            .field("visit_id", &self.visit_id)
            .field("reporter", &self.reporter)
            .field("reporter_member", &self.reporter_member)
            .field(
                "reporter_email",
                &format_args!("{}", redacted_email(&self.reporter_email)),
            )
            .field("reporter_email_delete_at", &self.reporter_email_delete_at)
            .field("choices", &self.choices)
            .field("context", &self.context)
            .field("report_title", &self.report_title)
            .field("screenshot_node_id", &self.screenshot_node_id)
            .field("records", &self.records)
            .field("raw_copy_hold_until", &self.raw_copy_hold_until)
            .field(
                "receipt_token_hash",
                &self.receipt_token_hash.map(|_| REDACTED),
            )
            .field("receipt_expires_at", &self.receipt_expires_at)
            .field("revealed", &format_args!("{REDACTED}"))
            .field("refused_fields", &self.refused_fields)
            .field("created_at", &self.created_at)
            .field("raw_hold_gen", &self.raw_hold_gen)
            .field("decision_gen", &self.decision_gen)
            .finish()
    }
}

impl std::fmt::Debug for NewFullReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use super::reports::{REDACTED, redacted_email};
        f.debug_struct("NewFullReport")
            .field("visit_id", &self.visit_id)
            .field("reporter", &self.reporter)
            .field("reporter_member", &self.reporter_member)
            .field(
                "reporter_email",
                &format_args!("{}", redacted_email(&self.reporter_email)),
            )
            .field("reporter_email_delete_at", &self.reporter_email_delete_at)
            .field("choices", &self.choices)
            .field("context", &self.context)
            .field("report_title", &self.report_title)
            .field("screenshot_node_id", &self.screenshot_node_id)
            .field("records", &self.records)
            .field("raw_copy_hold_until", &self.raw_copy_hold_until)
            .field(
                "receipt_token_hash",
                &self.receipt_token_hash.map(|_| REDACTED),
            )
            .field("receipt_expires_at", &self.receipt_expires_at)
            .field("revealed", &format_args!("{REDACTED}"))
            .field("refused_fields", &self.refused_fields)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl FullReportRow {
    /// Projects this full row to the [`ReportRow`] view used by `getIssue`.
    pub fn as_view(&self) -> ReportRow {
        ReportRow {
            reporter: self.reporter.clone(),
            reporter_member: self.reporter_member,
            email_given: self.reporter_email.is_some(),
            choices: self.choices.clone(),
            context: self.context.clone(),
            screenshot_node_id: self.screenshot_node_id,
            records: self.records,
            raw_copy_hold_until: self.raw_copy_hold_until,
            revealed: self.revealed.clone(),
        }
    }
}

/// Full report row to insert (card X-2 `file_report`, fixtures, and tests). `Debug` as
/// [`FullReportRow`] (backlog T-200).
#[derive(Clone)]
pub struct NewFullReport {
    pub visit_id: String,
    pub reporter: String,
    pub reporter_member: bool,
    pub reporter_email: Option<String>,
    pub reporter_email_delete_at: Option<OffsetDateTime>,
    pub choices: Value,
    pub context: Value,
    pub report_title: String,
    pub screenshot_node_id: Option<Uuid>,
    pub records: i32,
    /// The O-3b record locators of the attached records (`[RecordId]` as JSON).
    pub raw_records: Value,
    pub raw_copy_hold_until: Option<OffsetDateTime>,
    pub receipt_token_hash: Option<[u8; 32]>,
    pub receipt_expires_at: Option<OffsetDateTime>,
    pub revealed: Value,
    pub refused_fields: Vec<String>,
    pub created_at: OffsetDateTime,
}

/// One row of `issue_reveal_requests` (migration 0011, card X-2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevealRequestRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub issue_node_id: NodeId,
    pub fields: BTreeMap<String, RevealFieldState>,
    pub reason: String,
    pub requested_by: UserId,
    pub created_at: OffsetDateTime,
    pub decided_at: Option<OffsetDateTime>,
}

/// Atomic decision update applied by [`IssueStore::apply_reveal_decision`]. Its `Debug` prints
/// the entries through [`StoredReveal`]'s, which never prints a value (backlog T-200).
#[derive(Clone, Debug)]
pub struct RevealDecisionWrite {
    pub tenant: TenantId,
    pub issue_node_id: NodeId,
    pub request_id: Option<Uuid>,
    pub allowed: Vec<String>,
    pub refused: Vec<String>,
    pub revealed_entries: BTreeMap<String, StoredReveal>,
    pub now: OffsetDateTime,
    /// `decision_gen` of the report as read before the decryption; the write is refused
    /// ([`super::reveal::decision_changed`]) when another decision came in since.
    pub expected_decision_gen: i64,
}

/// Side effect on `issue_reports` committed atomically with an issue status change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportHoldChange {
    /// Issue closed: release raw-copy hold and schedule `reporter_email` deletion in 30 days.
    Close { delete_email_at: OffsetDateTime },
    /// Issue reopened within 30 days of report creation: restore the raw-copy hold and clear
    /// `reporter_email_delete_at` when the raw copy still exists; with no raw copy
    /// (`hold_until` none) the deletion date stays (backlog T-200).
    Reopen { hold_until: Option<OffsetDateTime> },
}

/// A raw-copy hold that expired during [`IssueStore::sweep_reports`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpiredHold {
    pub tenant_id: TenantId,
    pub app_node_id: Option<NodeId>,
    pub issue_node_id: NodeId,
    pub visit_id: String,
}

/// Result of [`IssueStore::sweep_reports`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SweepResult {
    pub emails_deleted: u64,
    /// Reports whose shared values were deleted: their issue closed at least 30 days ago.
    pub values_deleted: u64,
    pub expired_holds: Vec<ExpiredHold>,
}

/// A new report row: for tests and the fixtures until X-2 and G-4 write reports.
#[derive(Clone, Debug)]
pub struct NewReport {
    pub visit_id: String,
    pub reporter: String,
    pub reporter_member: bool,
    pub choices: Value,
    pub context: Value,
    pub records: i32,
}

/// The order of `listIssues` (newest first in each; ties by node ID).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Updated,
    LastSeen,
    Count,
    Users,
}

impl Sort {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "updated" => Some(Sort::Updated),
            "last_seen" => Some(Sort::LastSeen),
            "count" => Some(Sort::Count),
            "users" => Some(Sort::Users),
            _ => None,
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Sort::Updated => "u",
            Sort::LastSeen => "l",
            Sort::Count => "c",
            Sort::Users => "n",
        }
    }
}

/// The value of a row in an order: a time (`None`: no last occurrence, last in the order) or a
/// count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyValue {
    Time(Option<i128>),
    Int(i64),
}

/// The place of a row in an order: its value and its node ID. A cursor of `listIssues` is
/// the key of the last row a call looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortKey {
    pub sort: Sort,
    pub value: KeyValue,
    pub node: NodeId,
}

impl SortKey {
    /// The key of `row` in `sort`.
    pub fn of(sort: Sort, row: &IssueRow) -> Self {
        let nanos = |t: Option<OffsetDateTime>| t.map(|t| t.unix_timestamp_nanos());
        let value = match sort {
            Sort::Updated => KeyValue::Time(nanos(Some(row.updated_at))),
            Sort::LastSeen => KeyValue::Time(nanos(row.last_seen_at)),
            Sort::Count => KeyValue::Int(row.occurrences),
            Sort::Users => KeyValue::Int(row.users as i64),
        };
        SortKey {
            sort,
            value,
            node: row.node_id,
        }
    }

    /// True when `self` comes before `other` in the order (descending value, then node ID;
    /// a missing time last).
    pub fn before(&self, other: &SortKey) -> bool {
        let rank = |v: &KeyValue| match v {
            KeyValue::Time(None) => (0u8, i128::MIN),
            KeyValue::Time(Some(t)) => (1, *t),
            KeyValue::Int(i) => (1, *i as i128),
        };
        (rank(&self.value), self.node.0) > (rank(&other.value), other.node.0)
    }

    /// The cursor text: `<sort>.<value>.<node>`.
    pub fn encode(&self) -> String {
        let v = match self.value {
            KeyValue::Time(None) => "-".to_string(),
            KeyValue::Time(Some(t)) => t.to_string(),
            KeyValue::Int(i) => i.to_string(),
        };
        format!("{}.{v}.{}", self.sort.tag(), self.node.0.simple())
    }

    /// Reads a cursor of `sort`; a cursor of another order or a bad one is `400 bad_request`.
    pub fn decode(sort: Sort, s: &str) -> Result<Self> {
        let bad = || Error::api(ErrorCode::BadRequest, "the cursor is not one of listIssues");
        let mut parts = s.splitn(3, '.');
        let (Some(tag), Some(v), Some(node)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad());
        };
        if tag != sort.tag() {
            return Err(bad());
        }
        let node = Uuid::parse_str(node).map_err(|_| bad())?;
        let value = match sort {
            Sort::Updated | Sort::LastSeen => {
                if v == "-" && sort == Sort::LastSeen {
                    KeyValue::Time(None)
                } else {
                    KeyValue::Time(Some(v.parse::<i128>().map_err(|_| bad())?))
                }
            }
            Sort::Count | Sort::Users => KeyValue::Int(v.parse::<i64>().map_err(|_| bad())?),
        };
        Ok(SortKey {
            sort,
            value,
            node: NodeId(node),
        })
    }
}

/// The filters of `listIssues` that the store applies (`within` and the permissions are the
/// service's).
#[derive(Clone, Debug, Default)]
pub struct RowFilter {
    pub app: Option<NodeId>,
    pub status: Option<IssueStatus>,
    pub source: Option<IssueSource>,
    pub assignee: Option<Uuid>,
}

impl RowFilter {
    pub fn matches(&self, r: &IssueRow) -> bool {
        self.app.is_none_or(|a| r.app_node_id == Some(a))
            && self.status.is_none_or(|s| r.status == s)
            && self.source.is_none_or(|s| r.source == s)
            && self
                .assignee
                .is_none_or(|a| r.assignee.is_some_and(|x| x.id == a))
    }
}

/// A new version of an issue ([`IssueStore::write_version`]).
#[derive(Clone, Debug)]
pub struct VersionWrite {
    pub node: NodeId,
    /// The new content, already checked.
    pub manifest: Value,
    /// The row after the change.
    pub row: IssueRow,
    /// The head version the change was made from: another head is `409 conflict` (a change
    /// in between), so no change is lost.
    pub expected_head: Option<VersionId>,
    /// The `If-Match` revision.
    pub if_revision: Option<i64>,
    /// `issue.status_changed` (`from`, `to`, `reason`), when the status changes.
    pub status_change: Option<(IssueStatus, IssueStatus, &'static str)>,
    /// Atomic update to `issue_reports` (hold & `reporter_email_delete_at`) on close/reopen.
    pub report_hold: Option<ReportHoldChange>,
}

/// The rows of the issues area.
#[async_trait]
pub trait IssueStore: Send + Sync {
    /// Inserts the row of a new issue and writes `issue.created` (actor of `ctx`) in one unit.
    /// Nothing happens when the node has a row (a retry) or when the node is trashed or gone
    /// (a create sent again must not race a purge); returns whether it inserted.
    async fn insert_created(&self, ctx: &Context, row: &IssueRow) -> Result<bool>;

    /// Inserts a row without a journal entry (the `copied` hook). Nothing happens when the node
    /// has a row; returns whether it inserted.
    async fn insert_row(&self, row: &IssueRow) -> Result<bool>;

    /// Serialize group admission across writers. The guard releases on cancellation. Only a
    /// batch with a fingerprint that has no group calls it.
    async fn lock_error_groups(&self, tenant: TenantId, app: NodeId) -> Result<Box<dyn Send>>;
    /// Retry the same node when its creation commits before the provider creates its row. A
    /// kept ID whose node is gone (purged, also by the previous release) is replaced.
    async fn monitoring_node(&self, tenant: TenantId, app: NodeId, fp: &str) -> Result<NodeId>;
    /// The project's Issues folder when present, or the folder containing the app.
    async fn monitoring_folder(&self, tenant: TenantId, app: NodeId) -> Result<Option<NodeId>>;
    async fn error_group(
        &self,
        tenant: TenantId,
        app: NodeId,
        fp: &str,
    ) -> Result<Option<IssueRow>>;
    async fn publish_children(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        limit: i64,
    ) -> Result<Vec<IssueRow>>;
    /// Called under the app lock only for previously unknown browser fingerprints.
    async fn browser_slot(
        &self,
        tenant: TenantId,
        app: NodeId,
        hour: i64,
        fp: &str,
    ) -> Result<bool>;
    async fn count_errors(
        &self,
        tenant: TenantId,
        node: NodeId,
        writer: Uuid,
        batch_id: Uuid,
        batch: &super::errors::Counts,
    ) -> Result<()>;
    /// Deletes the retry row of a counter worker that stops.
    async fn retire_counter_writer(&self, tenant: TenantId, writer: Uuid) -> Result<()>;

    /// The row of an issue.
    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<IssueRow>>;

    /// Whether the issue node exists in this tenant and is not in the trash.
    async fn is_live(&self, tenant: TenantId, node: NodeId) -> Result<bool>;

    /// The content of the head version of a typed node of type `issue` in this tenant; `None`
    /// for another node.
    async fn content(&self, tenant: TenantId, node: NodeId) -> Result<Option<(Value, VersionId)>>;

    /// The owner of a live web app node of this tenant (the owner of the platform's issues).
    async fn app_owner(&self, tenant: TenantId, app: NodeId) -> Result<Option<UserId>>;

    /// Whether the app of this tenant still has its app row (also in the trash): the row of a
    /// copied issue links only such an app (the foreign key of `issues.app_node_id`).
    async fn app_exists(&self, tenant: TenantId, app: NodeId) -> Result<bool>;

    /// The report row of an issue.
    async fn report(&self, tenant: TenantId, node: NodeId) -> Result<Option<ReportRow>>;

    /// Writes a report row (tests and fixtures until X-2 and G-4).
    async fn insert_report(&self, tenant: TenantId, node: NodeId, r: NewReport) -> Result<()>;

    /// Writes a full report row (receipt hash, email, hold, reporter title, revealed values).
    /// Only for an issue node that is live and younger than
    /// [`super::reports::REPORT_ROW_DEADLINE`] (`409` otherwise; backlog T-231).
    async fn insert_full_report(
        &self,
        tenant: TenantId,
        node: NodeId,
        r: NewFullReport,
    ) -> Result<()>;

    /// Reads the full report row of an issue (card X-2).
    async fn report_full(&self, tenant: TenantId, node: NodeId) -> Result<Option<FullReportRow>>;

    /// Narrow system lookup from the SHA-256 hash of a receipt token to `(tenant_id,
    /// issue_node_id)`. Returns `None` for unknown, expired, or trashed-issue tokens.
    async fn lookup_receipt(
        &self,
        token_hash: &[u8; 32],
        now: OffsetDateTime,
    ) -> Result<Option<(TenantId, NodeId)>>;

    /// Lists reveal requests of an issue, oldest first.
    async fn list_reveal_requests(
        &self,
        tenant: TenantId,
        issue: NodeId,
    ) -> Result<Vec<RevealRequestRow>>;

    /// Re-validates the report under lock, inserts a reveal request, writes
    /// `issue.reveal_requested`, and (on Postgres) queues the email in `mail_outbox` inside the
    /// same transaction. Returns `true` when the store queued the mail itself (Postgres), or
    /// `false` when the caller should send via an in-memory mailer.
    async fn create_reveal_request(
        &self,
        ctx: &Context,
        req: &RevealRequestRow,
        mail: Option<(String, IssueRevealFields)>,
    ) -> Result<bool>;

    /// Applies the reporter's reveal decision atomically: updates `choices`, `refused_fields`,
    /// `revealed`, and open `issue_reveal_requests`, and writes `issue.reveal_decided` with actor
    /// `{kind: issue_receipt, id: issue_node}`.
    async fn apply_reveal_decision(&self, w: RevealDecisionWrite) -> Result<()>;

    /// Deletes `reporter_email` where `reporter_email_delete_at <= now`, and clears expired
    /// `raw_copy_hold_until` values (`<= now`).
    async fn sweep_reports(&self, now: OffsetDateTime) -> Result<SweepResult>;

    /// `report` issues of every tenant that have no `issue_reports` row, that their app made
    /// before `before` and that nobody else changed (the node, its journal), oldest first, at
    /// most `limit`: `(tenant, issue, app)`. Not in the trash, or in the app's own trash (a
    /// discard that stopped before its purge).
    /// A filing that stopped between the issue and its row (a crash, an outage that its own
    /// undoing could not reach) leaves them (card REPORT-4, backlog T-231).
    async fn unfinished_reports(
        &self,
        before: OffsetDateTime,
        limit: i64,
    ) -> Result<Vec<(TenantId, NodeId, NodeId)>>;

    /// The report of `node` with the app and the status of its issue, read together (one
    /// snapshot, so the status and `raw_hold_gen` belong together).
    async fn report_with_issue(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<(Option<NodeId>, IssueStatus, FullReportRow)>>;

    /// Shows an earlier end of a report's hold, unless its generation moved on. Never a later one.
    async fn shorten_shown_hold(
        &self,
        tenant: TenantId,
        node: NodeId,
        generation: i64,
        until: OffsetDateTime,
    ) -> Result<()>;

    /// Clears the shown hold end of the report of `node` while its hold generation is still
    /// `generation` (the open issue's raw copy is gone). A reopened report (generation above 0)
    /// with a reporter e-mail and no deletion date gets `email_delete_at` (backlog T-200: the
    /// reopen cleared the date for a hold that never came).
    async fn clear_shown_hold(
        &self,
        tenant: TenantId,
        node: NodeId,
        generation: i64,
        email_delete_at: OffsetDateTime,
    ) -> Result<()>;

    /// A page of the reports filed after `since` (all tenants, the report sweep), after the
    /// key `after`, with the app and the status of their issue.
    async fn recent_reports(
        &self,
        since: OffsetDateTime,
        after: Option<(TenantId, NodeId)>,
        limit: i64,
    ) -> Result<Vec<(Option<NodeId>, IssueStatus, FullReportRow)>>;

    /// Tries to take the cluster-wide report-sweep lock without waiting (backlog T-185).
    /// Returns `Ok(None)` when another server replica already holds it.
    async fn try_lock_report_sweep(&self) -> Result<Option<Box<dyn Send>>> {
        Ok(Some(Box::new(())))
    }

    #[cfg(test)]
    fn configure_test_admission_pool(&self, _connections: usize, _wait: std::time::Duration) {}

    #[cfg(test)]
    fn set_test_fail_error_groups(&self, _fail: bool) {}

    /// Fails [`IssueStore::error_group`] after `after` successful calls (`None` clears it).
    #[cfg(test)]
    fn set_test_fail_error_groups_after(&self, _after: Option<usize>) {}

    /// The calls of [`IssueStore::error_group`] so far (the in-memory store counts them).
    #[cfg(test)]
    fn test_error_group_reads(&self) -> usize {
        0
    }

    /// Display name (node name) of an app in this tenant, for reveal-request emails.
    async fn app_name(&self, tenant: TenantId, app: NodeId) -> Result<Option<String>>;

    /// At most `limit` rows of live (not trashed) issue nodes of the tenant that match
    /// `filter`, in the order of `sort`, after `after`.
    async fn scan(
        &self,
        tenant: TenantId,
        filter: &RowFilter,
        sort: Sort,
        after: Option<&SortKey>,
        limit: usize,
    ) -> Result<Vec<IssueRow>>;

    /// Writes a new version of the issue: the version, the node's head and revision, the
    /// desired version of its `typed_nodes` row, `version.created` (and `issue.status_changed`)
    /// with the actor of `ctx`, and the row, in one unit. A trashed or missing issue is
    /// `404`; another revision than `if_revision` is `412`; another head than `expected_head`
    /// is `409`. Returns the new version. An existing row keeps its counts and its app link
    /// (see [`IssueRow::apply`]); a missing row is inserted from `w.row` (only the `copied`
    /// hook writes a version of an issue without a row).
    async fn write_version(&self, ctx: &Context, w: VersionWrite) -> Result<Written<VersionId>>;

    /// Deletes the rows of a purged issue (reveal requests, report, row).
    async fn remove(&self, tenant: TenantId, node: NodeId) -> Result<()>;

    /// The app is purged: its issues keep their content (the link stays as history) but the
    /// rows lose the app (the foreign key of `issues.app_node_id`).
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()>;
}

/// The `data` of `issue.created`: the source, the template and the links, never text.
pub fn issue_created_data(row: &IssueRow) -> Value {
    serde_json::json!({
        "source": row.source,
        "template_id": row.template_id,
        "app_id": row.app_node_id,
        "fingerprint": row.fingerprint,
        "parent_issue_id": row.parent_issue_id,
    })
}

/// `412 precondition_failed`.
pub fn precondition_failed() -> Error {
    crate::nodes::rules::precondition_failed()
}

/// The hint of [`changed`].
pub const CHANGED_HINT: &str = "read the issue again and repeat the change";

/// `409 conflict`: the issue changed between the read and the write.
pub fn changed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the issue changed while it was written",
        )
        .with_hint(CHANGED_HINT),
    )
}

/// Whether `e` is [`changed`].
pub fn is_changed(e: &Error) -> bool {
    matches!(e, Error::Api(a) if a.code == ErrorCode::Conflict
        && a.hint.as_deref() == Some(CHANGED_HINT))
}

/// `409 conflict`: the provider has not made the row of the issue yet (its create or the
/// `copied` hook of a copy is still to come). A change waits for it, so it never makes the row
/// itself: that row would miss `issue.created` or keep a copied platform source (Kimi review
/// of X-1, findings 1 and 3).
pub fn not_ready() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "the issue is not ready yet")
            .with_hint("try again in a few seconds"),
    )
}

/// `409 conflict`: the issue is in the trash.
pub fn in_trash() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "the issue is in the trash")
            .with_hint("restore it first"),
    )
}
