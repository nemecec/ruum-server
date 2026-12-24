//! Issues (`docs/DESIGN.md` 9.7, `docs/STEP3.md` "Issues and reports"; card X-1): the provider
//! `ruum.issue` and the operations `createIssue`, `listIssues`, `getIssue`, `updateIssue` and
//! `listIssueEvents`.
//!
//! An issue is a typed node of type `issue` (decision 0006-6). Its content
//! (`contracts/manifests/issue.schema.json`, [`IssueContent`]) is its manifest versions, so the
//! versions are the issue's history, comments are node comments and labels are tags. The row of
//! the table `issues` (migration 0011, [`store::IssueRow`]) copies what boards filter and sort by
//! (status, source, assignee, app, mute, `closed_at`) and holds the counts of error issues
//! (provider state: an occurrence makes no version).
//!
//! The rules, in short (the details are in [`service`] and [`provider`]):
//!
//! - **Filing** needs `comment` on the folder (decision 0006, open question 7). A caller with
//!   only `comment` sets no `assignee`, `status` or links (`403 permission_denied`). `source` is
//!   `person` for a user and `agent` for an agent, never a value of the body. `monitoring` and
//!   `report` issues come only from [`service::IssueService::file_platform_issue`], with the app
//!   as actor (O-3a, X-2, G-4 call it). Filing is rate limited per principal
//!   ([`limits::FilingLimiter`], per process).
//! - **Templates**: `template_id` is a gallery issue template (`gallery:issue-bug`; the
//!   contract's short form `gallery:bug` names the same one) or a tenant issue template the caller
//!   can `view`. `fields` are valid against its JSON Schema; the reference (ID and version) is
//!   recorded in the issue.
//! - **Reading** needs `view`; report attachments need `edit`. **Changing** needs `edit` and
//!   writes a version. A mute ends at most 30 days ahead (default 7 days), and a mute whose time
//!   has passed reads as no mute (no sweeper).
//! - The typed-node rules hold: `putContent` cannot write an issue; a copy takes the content
//!   only, never the report rows (review R12); a purge deletes the rows.
//!
//! Modules: [`store`] (the border, with [`memory`] and [`postgres`]), [`provider`], [`service`],
//! [`events`] (the `IssueEvents` trait that O-3a implements), [`limits`], and the hook points of
//! later cards: [`reports`] and [`reveal`] (X-2) and [`errors`] (O-3a).

pub(crate) mod admission;
pub mod app_reports;
pub mod errors;
pub mod events;
pub mod limits;
pub mod memory;
pub mod postgres;
pub mod provider;
pub mod reports;
pub mod reveal;
pub mod service;
pub mod store;

#[cfg(test)]
mod tests;

pub use reports::{
    FieldChoice, FileReport, FiledReport, MemoryRawCopy, RawCopy, ReportRawCopy, ReportSweep,
    RevealedEntry, StoredReveal,
};
pub use reveal::{
    CreateRevealRequest, DecideIssueReveal, FieldDecision, IssueReceiptView, ReceiptRevealRequest,
    ResolveReceipt, RevealChoice, RevealField, RevealFieldState, RevealRequestView,
};
pub use service::{
    CreateIssue, IssueFilter, IssueService, IssueSort, ListIssues, PlatformIssue, UpdateIssue,
};

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::NodeId;
use crate::nodes::Node;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use time::OffsetDateTime;
use uuid::Uuid;

/// The provider ID.
pub const PROVIDER_ID: &str = "ruum.issue";
/// The node type.
pub const NODE_TYPE: &str = "issue";
/// The `$id` of the content schema.
pub const SCHEMA_ID: &str = "https://ruum.space/contracts/manifests/issue.schema.json";
/// The content schema, compiled into the binary.
pub const SCHEMA_JSON: &str = include_str!("../../../../contracts/manifests/issue.schema.json");
/// The longest mute (design 9.7: a mute always expires, at most 30 days).
pub const MAX_MUTE: time::Duration = time::Duration::days(30);
/// The mute of `muted: true` without a time.
pub const DEFAULT_MUTE: time::Duration = time::Duration::days(7);

/// `IssueStatus`. `regressed` is a closed error issue whose fingerprint came back (O-3a).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "issue_status", rename_all = "snake_case")]
pub enum IssueStatus {
    Open,
    InProgress,
    Closed,
    Regressed,
}

impl IssueStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            IssueStatus::Open => "open",
            IssueStatus::InProgress => "in_progress",
            IssueStatus::Closed => "closed",
            IssueStatus::Regressed => "regressed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            IssueStatus::Open,
            IssueStatus::InProgress,
            IssueStatus::Closed,
            IssueStatus::Regressed,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }
}

/// `IssueSource`: who made the issue (design 9.7, "one concept for problems").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "issue_source", rename_all = "snake_case")]
pub enum IssueSource {
    Person,
    Agent,
    Monitoring,
    Report,
}

impl IssueSource {
    pub fn as_str(self) -> &'static str {
        match self {
            IssueSource::Person => "person",
            IssueSource::Agent => "agent",
            IssueSource::Monitoring => "monitoring",
            IssueSource::Report => "report",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            IssueSource::Person,
            IssueSource::Agent,
            IssueSource::Monitoring,
            IssueSource::Report,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }
}

/// The kind of an assignee: a person or an agent (design 9.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssigneeKind {
    User,
    Agent,
}

impl AssigneeKind {
    pub fn principal_kind(self) -> crate::actor::PrincipalKind {
        match self {
            AssigneeKind::User => crate::actor::PrincipalKind::User,
            AssigneeKind::Agent => crate::actor::PrincipalKind::Agent,
        }
    }
}

/// The assignee of an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Assignee {
    pub kind: AssigneeKind,
    pub id: Uuid,
}

/// `template_ref`: the issue template and its version, recorded in the issue so old issues
/// still read correctly after a template changes (design 9.7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueTemplateRef {
    pub template_id: String,
    pub version: String,
}

/// `links` of the content.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLinks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<NodeId>,
    /// The error group (type and top frames), for `monitoring` and linked report issues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_issue_id: Option<Uuid>,
    /// The publish that grouped many new fingerprints under one parent issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment_id: Option<Uuid>,
    /// The sessions that work on the issue (step 5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_ids: Vec<Uuid>,
    /// The reference of a failed answer of Ruum's API that a report named (card ERR-1, ten
    /// Crockford base32 characters; set by the platform only, card G-4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_reference: Option<String>,
    /// The keys that a later release added to `links` and this release does not know (design
    /// 12.7, backlog T-239). A rewrite by this release (a status change during a rolling deploy
    /// or after a rollback, a regression, a copy) keeps them as they are, so the release before
    /// never drops a link of the release after. Only read from a stored manifest; the platform
    /// never sets one. [`check_schema`] bounds them ([`MAX_LATER_LINKS`], [`MAX_LATER_LINKS_BYTES`]).
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub later: BTreeMap<String, Value>,
}

impl IssueLinks {
    pub fn is_empty(&self) -> bool {
        *self == IssueLinks::default()
    }
}

/// The content of an issue node (`IssueContent`, `issue.schema.json`). Every field is written,
/// so the stored manifest and the answer have the same shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IssueContent {
    /// Untrusted text.
    pub title: String,
    pub status: IssueStatus,
    pub source: IssueSource,
    pub template_ref: IssueTemplateRef,
    /// The fields of the template (valid against its JSON Schema). Untrusted text.
    #[serde(default)]
    pub fields: Map<String, Value>,
    /// Untrusted text.
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub assignee: Option<Assignee>,
    #[serde(default)]
    pub links: IssueLinks,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub muted_until: Option<OffsetDateTime>,
}

impl IssueContent {
    /// The content of a stored manifest; `None` when it does not read (a broken version is
    /// shown as missing, never guessed).
    pub fn from_manifest(v: &Value) -> Option<Self> {
        serde_json::from_value(v.clone()).ok()
    }

    /// The manifest to store: the content, checked against `issue.schema.json`.
    pub fn to_manifest(&self) -> Result<Value> {
        let v = serde_json::to_value(self)
            .map_err(|e| Error::Internal(format!("issue content: {e}")))?;
        check_schema(&v)?;
        Ok(v)
    }

    /// The mute as a reader sees it at `now`: a mute whose time has passed is no mute.
    pub fn muted_at(&self, now: OffsetDateTime) -> Option<OffsetDateTime> {
        self.muted_until.filter(|t| *t > now)
    }
}

fn schema_validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: Value = serde_json::from_str(SCHEMA_JSON).expect("issue.schema.json is JSON");
        jsonschema::validator_for(&schema).expect("issue.schema.json compiles")
    })
}

/// The most `links` keys of a later release that this release keeps (backlog T-239).
pub const MAX_LATER_LINKS: usize = 16;
/// The most bytes of those keys and their values (JSON) in all.
pub const MAX_LATER_LINKS_BYTES: usize = 4096;

/// The keys of `links` in this release's `issue.schema.json`.
fn known_links() -> &'static BTreeSet<String> {
    static K: OnceLock<BTreeSet<String>> = OnceLock::new();
    K.get_or_init(|| {
        let schema: Value = serde_json::from_str(SCHEMA_JSON).expect("issue.schema.json is JSON");
        schema
            .pointer("/properties/links/properties")
            .and_then(Value::as_object)
            .expect("issue.schema.json has links properties")
            .keys()
            .cloned()
            .collect()
    })
}

/// The form of a `links` key that a later release may add: snake_case, as every key of the schema.
fn is_later_key(k: &str) -> bool {
    let b = k.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// Checks a manifest against `issue.schema.json`. The error names the pointer only, never a
/// value (the text is untrusted).
///
/// `links` may hold keys that this release does not know (a later release added them; design
/// 12.7, expand then contract, backlog T-239): they are checked for their form and size only
/// (at most [`MAX_LATER_LINKS`] snake_case keys, [`MAX_LATER_LINKS_BYTES`] in all) and the rest
/// of the manifest against the schema, so the release before still reads, rewrites and keeps an
/// issue of the release after.
pub fn check_schema(manifest: &Value) -> Result<()> {
    let known = known_links();
    let later_keys: Vec<&String> = manifest
        .get("links")
        .and_then(Value::as_object)
        .map(|l| l.keys().filter(|k| !known.contains(*k)).collect())
        .unwrap_or_default();
    let stripped;
    let manifest = if later_keys.is_empty() {
        manifest
    } else {
        let links = &manifest["links"];
        let bytes: usize = later_keys
            .iter()
            .map(|k| k.len() + links[k.as_str()].to_string().len())
            .sum();
        if later_keys.len() > MAX_LATER_LINKS
            || bytes > MAX_LATER_LINKS_BYTES
            || later_keys.iter().any(|k| !is_later_key(k))
        {
            return Err(invalid_at(
                "the issue content does not match issue.schema.json",
                "/links",
            ));
        }
        let mut m = manifest.clone();
        if let Some(l) = m.get_mut("links").and_then(Value::as_object_mut) {
            l.retain(|k, _| known.contains(k));
        }
        stripped = m;
        &stripped
    };
    match schema_validator().iter_errors(manifest).next() {
        None => Ok(()),
        Some(e) => {
            let pointer = e.instance_path().to_string();
            Err(invalid_at(
                "the issue content does not match issue.schema.json",
                &pointer,
            ))
        }
    }
}

/// `422 validation_failed` with the JSON pointer in `details.pointer` and the hint.
pub fn invalid_at(message: &str, pointer: &str) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(if pointer.is_empty() { "/" } else { pointer }.to_string())
            .with_details(serde_json::json!({ "pointer": pointer })),
    )
}

/// `IssueCounts`: the counts of an error issue (provider state, filled by O-3a).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IssueCounts {
    pub occurrences: i64,
    pub users: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub first_seen_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen_at: OffsetDateTime,
    pub first_version_id: Option<Uuid>,
    /// Occurrences per hour, the last 24 hours (O-3a fills it).
    pub trend: Vec<i64>,
}

/// `IssueReport`: what a reporter attached, after their choices. Only for callers with `edit`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IssueReport {
    pub reporter: ReporterView,
    /// Untrusted text.
    pub route: Option<String>,
    /// Untrusted text.
    pub browser: Option<String>,
    pub screen: Option<String>,
    pub app_version: Option<Uuid>,
    pub screenshot_node_id: Option<Uuid>,
    pub records: i32,
    pub choices: Vec<ReportChoice>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub raw_copy_until: Option<OffsetDateTime>,
    /// Decrypted values of `personal` fields the reporter included or later allowed (card X-2).
    /// People with `edit` see values; agents with `edit` see pseudonyms unless consent says
    /// otherwise. Untrusted text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revealed: Vec<RevealedField>,
}

/// One revealed `personal` field of a report (`IssueReport.revealed[*]`). `Debug` never prints
/// the values (backlog T-200).
#[derive(Clone, PartialEq, Serialize)]
pub struct RevealedField {
    pub field: String,
    pub values: Vec<Value>,
}

impl std::fmt::Debug for RevealedField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevealedField")
            .field("field", &self.field)
            .field(
                "values",
                &format_args!("{}", reports::redacted_values(self.values.len())),
            )
            .finish()
    }
}

/// `IssueReport.reporter`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReporterView {
    pub pseudonym: Value,
    pub email_given: bool,
    pub member: bool,
}

/// One choice of a reporter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReportChoice {
    pub field: String,
    pub choice: String,
}

/// `Issue`: the node, its content, the counts of an error issue and, for a report and a caller
/// with `edit`, the report.
#[derive(Clone, Debug, Serialize)]
pub struct Issue {
    pub node: Node,
    pub content: IssueContent,
    pub counts: Option<IssueCounts>,
    pub report: Option<IssueReport>,
}

/// The `404` of an issue that does not exist, is not an issue, is of another tenant, or that
/// the caller cannot see: one answer for all.
pub fn not_found() -> Error {
    Error::not_found("issue")
}

/// The parts of the issues area for [`install`].
pub struct IssueParts {
    pub store: Arc<dyn store::IssueStore>,
}

impl IssueParts {
    /// The Postgres store.
    pub fn postgres(pool: sqlx::PgPool) -> Self {
        Self {
            store: Arc::new(postgres::PgIssueStore::new(pool)),
        }
    }
}

/// Builds the provider `ruum.issue` over `parts`, registers it into the shared provider
/// registry of `services`, hooks the purge of an app (its issues keep their content but lose
/// the row's app link), and puts the service into `services.issues`. Call it after the apps
/// area is installed.
pub fn install(services: &mut crate::Services, parts: IssueParts) -> Result<()> {
    services.issues = build(
        services.typed_nodes.clone(),
        &services.providers,
        &services.apps,
        parts.store,
    )?;
    services.issues.set_events(Arc::new(
        crate::telemetry::errors::EventReader::new(services.telemetry.store().clone())
            .with_tenants(services.tenants.clone()),
    ));
    Ok(())
}

/// The service and its provider, registered into `registry`; the purge of an app of `apps`
/// clears the app link of its issues' rows.
pub fn build(
    typed: Arc<dyn crate::providers::store::TypedNodeStore>,
    registry: &crate::providers::ProviderRegistry,
    apps: &crate::apps::AppService,
    store: Arc<dyn store::IssueStore>,
) -> Result<Arc<IssueService>> {
    let platform: Arc<dyn crate::providers::PlatformApi> =
        Arc::new(crate::providers::store::StoreReports::new(
            typed.clone(),
            Arc::new(crate::apps::provider::NoPlatformCalls),
        ));
    let provider = Arc::new(provider::IssueProvider::new(store.clone(), typed, platform));
    registry.register_shared(provider.clone())?;
    apps.deps()
        .provider
        .add_purge_hook(Arc::new(provider::AppPurged::new(store.clone())));
    Ok(Arc::new(IssueService::new(store, provider)))
}
