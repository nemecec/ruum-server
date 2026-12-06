//! The border of the issue rows (`issues`, `issue_reports`; migration 0011): the trait
//! [`IssueStore`], with [`super::memory::MemoryIssueStore`] and
//! [`super::postgres::PgIssueStore`].
//!
//! Every method names the tenant and every query filters by it. A version of an issue (its
//! content) is written with the node, its `typed_nodes` row, the journal entries and the row in
//! one unit ([`IssueStore::write_version`]).

use super::{Assignee, IssueContent, IssueSource, IssueStatus};
use crate::actor::Context;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::Written;
use async_trait::async_trait;
use serde_json::Value;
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
/// write these rows; X-1 only reads them).
#[derive(Clone, Debug, PartialEq)]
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
