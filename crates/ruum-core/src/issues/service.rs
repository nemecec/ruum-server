//! The issue operations (card X-1): `createIssue`, `listIssues`, `getIssue`, `updateIssue`,
//! `listIssueEvents`, and [`IssueService::file_platform_issue`] for the platform's own issues.
//!
//! Like the template operations, each call takes the [`Services`] (nodes, authz, templates,
//! tenants, agents, apps), so a test or the server can replace a store after the service is
//! made. Rules:
//!
//! - Share-link bearers call none of them (`403 user_required`).
//! - `createIssue`: `comment` on the folder (agents: the user's right and the scope). A caller
//!   whose effective role there is below `edit` sets no `assignee`, `status` or links (`app_id`):
//!   `403 permission_denied`. `status` and `links` are not fields of the request; a caller with
//!   `edit` who sends them gets `422`. `source` comes from the actor (`person` for a user,
//!   `agent` for an agent); a `source` in the body is ignored. Filing is rate limited per
//!   principal ([`super::limits`]). The node name comes from the title.
//! - `listIssues`: the rows of live issues in the tenant (store filters), then the service
//!   keeps those below `within` and those the caller can see (`view`, agents inside the
//!   scope). One call looks at most [`SCAN_PAGE`] rows; when they run out before the page is
//!   full the page is short (also empty) with a cursor to go on, never an error.
//! - `getIssue`: `view`; the report only with `edit`.
//! - `updateIssue`: `edit`, `If-Match`; a new version. A mute is at most 30 days ahead (7 days
//!   for `muted: true`); the assignee is a user or agent of the tenant who can see the issue
//!   (`422`); `regressed` is the regression check's (O-3a), not a manual status (`422`).
//!   Closing sets `closed_at`; reopening clears it. Before the provider made the issue's row
//!   (its create or the `copied` hook of a copy) a change is `409 conflict` (try again).
//! - `listIssueEvents`: `edit` on the issue and on its app; an issue without a fingerprint has
//!   an empty page.

use super::events::{IssueEvents, NoIssueEvents};
use super::limits::{FilingLimiter, FilingLimits};
use super::provider::IssueProvider;
use super::reports::{RawCopy, project_revealed};
use super::store::{IssueRow, IssueStore, ReportRow, RowFilter, SortKey, VersionWrite, is_changed};
use super::{
    Assignee, AssigneeKind, Issue, IssueContent, IssueCounts, IssueLinks, IssueReport, IssueSource,
    IssueStatus, IssueTemplateRef, NODE_TYPE, PROVIDER_ID, ReportChoice, ReporterView, invalid_at,
    not_found,
};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{AgentId, NodeId, PrincipalId, TenantId, UserId};
use crate::journal::Written;
use crate::nodes::{NewTyped, Node, NodeKind, OnConflict};
use crate::paging::{Cursor, Page, PageRequest};
use crate::providers::{CreateTypedNodeRequest, Provider, Source};
use crate::services::Services;
use crate::tenants::mail::Mailer;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use time::OffsetDateTime;
use uuid::Uuid;

pub use super::store::RowFilter as IssueFilter;
pub use super::store::Sort as IssueSort;

/// The purpose of the key that seals the cursors of `listIssues`.
const CURSOR_KEY_PURPOSE: &str = "cursor:listIssues";

/// The most rows one `listIssues` call looks at (as the trash scan of card UI-3 and LIM-1).
pub const SCAN_PAGE: usize = 500;
/// The longest title, in characters (`CreateIssueRequest.title`).
pub const MAX_TITLE_CHARS: usize = 300;
/// The longest body, in characters.
pub const MAX_BODY_CHARS: usize = 100_000;
/// The longest node name made from a title.
const MAX_NAME_FROM_TITLE: usize = 120;

/// `CreateIssueRequest`. Unknown fields (a `source`, for example) are ignored.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateIssue {
    pub parent_id: NodeId,
    pub template_id: String,
    pub title: String,
    #[serde(default)]
    pub fields: Option<Map<String, Value>>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub assignee: Option<Uuid>,
    #[serde(default)]
    pub app_id: Option<NodeId>,
    /// Not a field of the contract: a commenter who sends it gets `403`, others `422`.
    #[serde(default)]
    pub status: Option<Value>,
    /// Not a field of the contract, as `status`.
    #[serde(default)]
    pub links: Option<Value>,
    /// Not a field of the contract either: a `source` in the body is read and ignored, the
    /// source comes from the actor (the mutation `issues-source-from-body` reads it).
    #[serde(default)]
    pub source: Option<Value>,
}

/// `UpdateIssueRequest`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct UpdateIssue {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<IssueStatus>,
    /// Absent: unchanged; `null`: no assignee.
    #[serde(default, with = "double_option")]
    pub assignee: Option<Option<Uuid>>,
    #[serde(default)]
    pub fields: Option<Map<String, Value>>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub muted: Option<bool>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub muted_until: Option<OffsetDateTime>,
}

impl UpdateIssue {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.status.is_none()
            && self.assignee.is_none()
            && self.fields.is_none()
            && self.body.is_none()
            && self.muted.is_none()
            && self.muted_until.is_none()
    }
}

/// The query of `listIssues`.
#[derive(Clone, Debug, Default)]
pub struct ListIssues {
    pub within: Option<NodeId>,
    pub filter: RowFilter,
    pub sort: IssueSort,
    pub page: PageRequest,
}

/// An issue that the platform files with the app as actor (O-3a: `monitoring`; X-2 and G-4:
/// `report`).
#[derive(Clone, Debug)]
pub struct PlatformIssue {
    pub parent_id: NodeId,
    pub source: IssueSource,
    pub template_id: String,
    pub title: String,
    pub fields: Map<String, Value>,
    pub body: String,
    pub fingerprint: Option<String>,
    pub parent_issue_id: Option<Uuid>,
    pub deployment_id: Option<Uuid>,
    /// The reference of a failed answer of Ruum's API (card ERR-1) that a report names (card
    /// G-4): the issue links to the log line.
    pub error_reference: Option<String>,
}

/// `Option<Option<T>>` for JSON: absent is `None`, `null` is `Some(None)`.
mod double_option {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        d: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }
}

/// See the module docs.
pub struct IssueService {
    store: Arc<dyn IssueStore>,
    provider: Arc<IssueProvider>,
    events: RwLock<Arc<dyn IssueEvents>>,
    /// A test replacement of the raw copies of telemetry ([`Self::set_raw_copy`]); `None`
    /// uses `Services::telemetry` (card O-3b).
    raw_copy: RwLock<Option<Arc<dyn RawCopy>>>,
    /// The memory border of [`Self::memory_raw_copy`] (tests and test fixtures).
    memory_raw: std::sync::OnceLock<Arc<super::reports::MemoryRawCopy>>,
    mailer: RwLock<Option<Arc<dyn Mailer>>>,
    limiter: RwLock<Arc<FilingLimiter>>,
    scan_page: AtomicUsize,
    /// Tests: the `issue_reports` row of a new report fails while set (backlog T-231).
    #[cfg(test)]
    pub(crate) fail_report_rows: std::sync::atomic::AtomicBool,
}

/// The context of the platform's own issues of `app` (`monitoring` and `report`): the app is
/// the actor (card X-1).
pub(crate) fn platform_ctx(tenant: TenantId, app: NodeId) -> Context {
    Context {
        tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: PrincipalId(app.0),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    }
}

fn refuse_share_link(ctx: &Context) -> Result<()> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink {
        Err(Error::user_required())
    } else {
        Ok(())
    }
}

/// An agent whose scope is below the needed role gets `403 permission_denied`, like any caller
/// without the role (both are 403 in the contract); a `404` stays a `404`.
fn scope_as_permission(e: Error) -> Error {
    match e {
        Error::Api(a) if a.code == ErrorCode::ScopeExceeded => Error::Api(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "the agent's scope does not allow this on the issue or folder",
            )
            .with_hint("ask the user to widen the agent's scope, or to do it themselves"),
        ),
        other => other,
    }
}

fn commenter_refused(what: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            format!("filing with only comment on the folder cannot set {what}"),
        )
        .with_hint("leave out assignee, status and links, or ask someone with edit"),
    )
}

fn is_hidden(e: &Error) -> bool {
    matches!(e, Error::Api(a) if matches!(
        a.code,
        ErrorCode::NotFound | ErrorCode::PermissionDenied | ErrorCode::ScopeExceeded
    ))
}

/// The node name of an issue from its title: `/`, NUL and control characters become spaces,
/// at most [`MAX_NAME_FROM_TITLE`] characters, trimmed; `issue` when nothing is left.
pub fn node_name(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| if c == '/' || c.is_control() { ' ' } else { c })
        .take(MAX_NAME_FROM_TITLE)
        .collect();
    let name = clean.trim();
    if name.is_empty() || name == "." || name == ".." {
        "issue".to_string()
    } else {
        name.to_string()
    }
}

fn check_title(title: &str) -> Result<String> {
    let n = title.chars().count();
    if title.trim().is_empty() || n > MAX_TITLE_CHARS {
        return Err(invalid_at("the title is 1 to 300 characters", "/title"));
    }
    Ok(title.to_string())
}

fn check_body(body: &str) -> Result<()> {
    if body.chars().count() > MAX_BODY_CHARS {
        return Err(invalid_at("the body is at most 100000 characters", "/body"));
    }
    Ok(())
}

/// The resolved issue template: its reference and the JSON Schema of its fields.
struct ResolvedTemplate {
    reference: IssueTemplateRef,
    schema: Value,
}

/// Resolves `template_id` to an issue template the caller can read: a gallery template
/// (`gallery:issue-bug`, or the contract's short form `gallery:bug`) or a tenant template
/// folder of kind `issue` the caller can `view`. Anything else is `422` (`/template_id`).
async fn resolve_template(s: &Services, ctx: &Context, id: &str) -> Result<ResolvedTemplate> {
    let unknown = || {
        invalid_at(
            "template_id is not an issue template you can read",
            "/template_id",
        )
    };
    let t = match s.templates.get(s, ctx, id).await {
        Ok(t) => t,
        Err(e) if is_hidden(&e) => {
            let short = id
                .strip_prefix(crate::templates::GALLERY_PREFIX)
                .filter(|slug| !slug.starts_with("issue-"));
            match short {
                Some(slug) => match s
                    .templates
                    .get(
                        s,
                        ctx,
                        &format!("{}issue-{slug}", crate::templates::GALLERY_PREFIX),
                    )
                    .await
                {
                    Ok(t) => t,
                    Err(e) if is_hidden(&e) => return Err(unknown()),
                    Err(e) => return Err(e),
                },
                None => return Err(unknown()),
            }
        }
        Err(e) => return Err(e),
    };
    if t.kind != crate::templates::TemplateKind::Issue {
        return Err(unknown());
    }
    let schema = t
        .manifest
        .pointer("/issue/schema")
        .cloned()
        .ok_or_else(unknown)?;
    Ok(ResolvedTemplate {
        reference: IssueTemplateRef {
            template_id: t.id,
            version: t.version,
        },
        schema,
    })
}

/// Checks `fields` against the template's JSON Schema. The error names the pointer only,
/// never a value.
fn check_fields(schema: &Value, fields: &Map<String, Value>) -> Result<()> {
    // The rules of the template check (draft 2020-12, no remote document; L-1).
    let v = crate::templates::manifest::issue_validator(schema).map_err(|_| {
        invalid_at(
            "the issue template's schema does not compile",
            "/template_id",
        )
    })?;
    let instance = Value::Object(fields.clone());
    match v.iter_errors(&instance).next() {
        None => Ok(()),
        Some(e) => {
            let pointer = format!("/fields{}", e.instance_path());
            Err(invalid_at(
                "the fields do not match the issue template",
                &pointer,
            ))
        }
    }
}

/// [`check_fields`] for the unit tests.
#[cfg(test)]
pub(crate) fn check_fields_for_tests(schema: &Value, fields: &Map<String, Value>) -> Result<()> {
    check_fields(schema, fields)
}

fn invalid_assignee() -> Error {
    invalid_at(
        "the assignee is not a user or agent of the space who can see the issue",
        "/assignee",
    )
}

/// The assignee `id`: a user of the tenant or an agent of the tenant, who can `view` `node`
/// (the issue, or the folder of a new issue). Anything else is `422`, with one message for
/// every reason.
async fn check_assignee(
    s: &Services,
    tenant: TenantId,
    id: Uuid,
    node: NodeId,
) -> Result<Assignee> {
    let (ctx, kind) = if s.tenants.role_of(tenant, UserId(id)).await?.is_some() {
        (
            Context {
                tenant,
                actor: Actor::user(UserId(id)),
                scope: None,
                idempotency_key: None,
            },
            AssigneeKind::User,
        )
    } else {
        // `peek`, not `authenticate`: naming an agent is not its use, so `last_used_at` stays.
        match s.agents.peek(tenant, AgentId(id)).await? {
            Some(agent) if agent.tenant_id == tenant => (
                Context {
                    tenant,
                    actor: Actor {
                        actor: PrincipalRef {
                            kind: PrincipalKind::Agent,
                            id: PrincipalId(id),
                        },
                        on_behalf_of: Some(agent.owner_id),
                    },
                    scope: Some(agent.scope.as_scope()),
                    idempotency_key: None,
                },
                AssigneeKind::Agent,
            ),
            _ => return Err(invalid_assignee()),
        }
    };
    match authz::require(&*s.authz, &*s.nodes, &ctx, node, Role::View).await {
        Ok(()) => Ok(Assignee { kind, id }),
        Err(Error::Api(_)) => Err(invalid_assignee()),
        Err(e) => Err(e),
    }
}

/// The mute after a change: `muted_until` (at most 30 days ahead and in the future), `muted:
/// true` (7 days), `muted: false` (none).
fn mute_of(
    current: Option<OffsetDateTime>,
    muted: Option<bool>,
    until: Option<OffsetDateTime>,
    now: OffsetDateTime,
) -> Result<Option<OffsetDateTime>> {
    match (muted, until) {
        (Some(false), Some(_)) => Err(invalid_at(
            "muted false and a muted_until do not go together",
            "/muted_until",
        )),
        (_, Some(t)) => {
            if t <= now {
                return Err(invalid_at("muted_until is in the past", "/muted_until"));
            }
            if t > now + super::MAX_MUTE {
                return Err(Error::Api(
                    ApiError::new(
                        ErrorCode::ValidationFailed,
                        "a mute ends at most 30 days ahead",
                    )
                    .with_hint("/muted_until")
                    .with_details(json!({ "pointer": "/muted_until", "max_days": 30 })),
                ));
            }
            Ok(Some(t))
        }
        (Some(true), None) => Ok(Some(now + super::DEFAULT_MUTE)),
        (Some(false), None) => Ok(None),
        (None, None) => Ok(current),
    }
}

fn report_view(r: ReportRow, caller_is_user: bool, now: OffsetDateTime) -> IssueReport {
    let text = |k: &str| r.context.get(k).and_then(Value::as_str).map(str::to_string);
    let mut choices: Vec<ReportChoice> = r
        .choices
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(f, c)| {
                    c.as_str().map(|c| ReportChoice {
                        field: f.clone(),
                        choice: c.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    choices.sort_by(|a, b| a.field.cmp(&b.field));
    IssueReport {
        reporter: ReporterView {
            pseudonym: json!({ "$ruum": "pseudonym", "id": r.reporter }),
            email_given: r.email_given,
            member: r.reporter_member,
        },
        route: text("route"),
        browser: text("browser"),
        screen: text("screen"),
        app_version: text("app_version").and_then(|v| Uuid::parse_str(&v).ok()),
        screenshot_node_id: r.screenshot_node_id,
        records: r.records,
        choices,
        raw_copy_until: r.raw_copy_hold_until.filter(|t| *t > now),
        revealed: project_revealed(&r.revealed, caller_is_user),
    }
}

/// Whether the caller may read what the issue's app recorded: `edit` on the app, as for the
/// telemetry reads. The masked error records, the values that a reporter revealed and asking for
/// more values all need it, so moving an issue, or sharing the folder it is in, never opens the
/// data of the app (cards O-3a, X-1 and PRIV-1). The app is loaded first: a trashed app is seen
/// only with `manage` (the node store's rule). No app, a missing, hidden or other node: `false`.
pub(super) async fn reads_app_records(
    s: &Services,
    ctx: &Context,
    app: Option<NodeId>,
) -> Result<bool> {
    let Some(app) = app else {
        return Ok(false);
    };
    match s.nodes.get(ctx, app).await {
        Ok(n)
            if n.tenant_id == ctx.tenant
                && n.kind == NodeKind::Typed
                && n.node_type.as_deref() == Some(crate::apps::NODE_TYPE) => {}
        Ok(_) | Err(Error::Api(_)) => return Ok(false),
        Err(e) => return Err(e),
    }
    match authz::require(&*s.authz, &*s.nodes, ctx, app, Role::Edit).await {
        Ok(()) => Ok(true),
        Err(Error::Api(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The one `403` of [`reads_app_records`]: it does not say whether the app exists.
pub(super) fn app_edit_required(what: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            format!("{what} needs edit on the issue's app"),
        )
        .with_hint("ask someone with edit on the app"),
    )
}

fn counts_of(row: &IssueRow) -> Option<IssueCounts> {
    match (row.first_seen_at, row.last_seen_at) {
        (Some(first), Some(last)) if row.fingerprint.is_some() => Some(IssueCounts {
            occurrences: row.occurrences,
            users: row.users,
            first_seen_at: first,
            last_seen_at: last,
            first_version_id: row.first_version_id,
            trend: {
                let hour = crate::now().unix_timestamp().div_euclid(3600);
                (hour - 23..=hour)
                    .map(|h| row.hours.get(&h).copied().unwrap_or(0))
                    .collect()
            },
        }),
        _ => None,
    }
}

impl IssueService {
    pub fn new(store: Arc<dyn IssueStore>, provider: Arc<IssueProvider>) -> Self {
        Self {
            store,
            provider,
            events: RwLock::new(Arc::new(NoIssueEvents)),
            raw_copy: RwLock::new(None),
            memory_raw: std::sync::OnceLock::new(),
            mailer: RwLock::new(None),
            limiter: RwLock::new(Arc::new(FilingLimiter::new(FilingLimits::default()))),
            scan_page: AtomicUsize::new(SCAN_PAGE),
            #[cfg(test)]
            fail_report_rows: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The in-memory service over the in-memory stores of `services.rs`.
    pub fn store(&self) -> &Arc<dyn IssueStore> {
        &self.store
    }

    pub fn provider(&self) -> &Arc<IssueProvider> {
        &self.provider
    }

    /// Sets the reader of occurrences (card O-3a).
    pub fn set_events(&self, events: Arc<dyn IssueEvents>) {
        *self.events.write().unwrap_or_else(|e| e.into_inner()) = events;
    }

    /// Replaces the raw copies of telemetry (tests: [`super::reports::MemoryRawCopy`]).
    pub fn set_raw_copy(&self, raw_copy: Arc<dyn RawCopy>) {
        *self.raw_copy.write().unwrap_or_else(|e| e.into_inner()) = Some(raw_copy);
    }

    /// Installs one shared memory border for the raw copies and returns it, so test fixtures of
    /// several tenants add their values to the same one (tests and test fixtures only).
    pub fn memory_raw_copy(&self) -> Arc<super::reports::MemoryRawCopy> {
        let m = self
            .memory_raw
            .get_or_init(|| Arc::new(super::reports::MemoryRawCopy::new()))
            .clone();
        self.set_raw_copy(m.clone());
        m
    }

    /// The raw copies: the test replacement, else the ones of `s.telemetry` (card O-3b).
    pub(crate) fn raw_copy(&self, s: &Services) -> Arc<dyn RawCopy> {
        let set = self
            .raw_copy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        set.unwrap_or_else(|| s.telemetry.raw_copies.clone())
    }

    /// Sets the in-memory mailer used when the store does not queue to Postgres `mail_outbox`.
    pub fn set_mailer(&self, mailer: Arc<dyn Mailer>) {
        *self.mailer.write().unwrap_or_else(|e| e.into_inner()) = Some(mailer);
    }

    pub(crate) fn mailer(&self) -> Option<Arc<dyn Mailer>> {
        self.mailer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sets the filing limits (tests; a later card may read them from the configuration).
    pub fn set_filing_limits(&self, limits: FilingLimits) {
        *self.limiter.write().unwrap_or_else(|e| e.into_inner()) =
            Arc::new(FilingLimiter::new(limits));
    }

    /// Sets the rows one `listIssues` call looks at (tests).
    pub fn set_scan_page(&self, n: usize) {
        self.scan_page.store(n.max(1), Ordering::Relaxed);
    }

    fn limiter(&self) -> Arc<FilingLimiter> {
        self.limiter
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn events(&self) -> Arc<dyn IssueEvents> {
        self.events
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Makes the node, its first version and its row (through the provider).
    async fn make(
        &self,
        s: &Services,
        ctx: &Context,
        parent: NodeId,
        node: NodeId,
        content: &IssueContent,
        owner: UserId,
    ) -> Result<Written<Node>> {
        let manifest = content.to_manifest()?;
        let written = s
            .nodes
            .create_typed_checked(
                ctx,
                node,
                NewTyped {
                    parent_id: parent,
                    name: node_name(&content.title),
                    node_type: NODE_TYPE.into(),
                    provider: PROVIDER_ID.into(),
                    manifest: manifest.clone(),
                    on_conflict: OnConflict::Rename,
                },
                owner,
            )
            .await?;
        let node = written.value.id;
        if let Some(version) = written.value.head_version {
            let req = CreateTypedNodeRequest {
                tenant_id: ctx.tenant,
                node_id: node,
                parent_id: written.value.parent_id,
                type_name: NODE_TYPE.into(),
                version_id: version,
                manifest,
                source: Source::Empty,
                by: ctx.actor.into(),
            };
            let delivery =
                crate::providers::reconciler::create_delivery_id(ctx.tenant, node, version);
            match self.provider.create_typed_node(delivery, req).await {
                Ok(reply) => self.store_status(s, ctx.tenant, reply.into_inner()).await,
                Err(e) => tracing::warn!(
                    tenant = %ctx.tenant,
                    node = %node,
                    error = %crate::providers::store::error_text(&e),
                    "createTypedNode of an issue failed; the reconciler tries again"
                ),
            }
        }
        Ok(written)
    }

    async fn store_status(
        &self,
        s: &Services,
        tenant: TenantId,
        status: crate::providers::ProviderStatus,
    ) {
        if let Err(e) = s.typed_nodes.report(tenant, &status).await {
            tracing::warn!(
                %tenant,
                node = %status.node_id,
                error = %crate::providers::store::error_text(&e),
                "could not store a status of the issue provider"
            );
        }
    }

    /// The view of an issue node with its content, for a caller with `role`.
    ///
    /// The values that a reporter revealed need `edit` on the issue's app too, as the masked
    /// records do ([`Self::events_of`]; card PRIV-1, finding PV-5): `reader` is the caller to ask
    /// about, `None` shows no value. The rest of the report needs `edit` on the issue only.
    async fn view(
        &self,
        node: Node,
        mut content: IssueContent,
        role: Option<Role>,
        reader: Option<(&Services, &Context)>,
    ) -> Result<Issue> {
        let tenant = node.tenant_id;
        let now = crate::now();
        let row = self.store.get(tenant, node.id).await?;
        let counts = row.as_ref().and_then(counts_of);
        let report = if content.source == IssueSource::Report && role >= Some(Role::Edit) {
            match self.store.report(tenant, node.id).await? {
                Some(r) => {
                    let is_user = reader.is_some_and(|(_, ctx)| ctx.actor.is_user());
                    let mut view = report_view(r, is_user, now);
                    if !view.revealed.is_empty() {
                        let app = row.as_ref().and_then(|r| r.app_node_id);
                        let reads = match reader {
                            Some((s, ctx)) => reads_app_records(s, ctx, app).await?,
                            None => false,
                        };
                        if !reads {
                            view.revealed.clear();
                        }
                    }
                    Some(view)
                }
                None => None,
            }
        } else {
            None
        };
        content.muted_until = content.muted_at(now);
        Ok(Issue {
            node,
            content,
            counts,
            report,
        })
    }

    /// The live issue node `id` as the caller sees it (`view`), or the one `404`.
    pub(crate) async fn issue_node(&self, s: &Services, ctx: &Context, id: NodeId) -> Result<Node> {
        let node = match s.nodes.get(ctx, id).await {
            Ok(n) => n,
            Err(e) if is_hidden(&e) => return Err(not_found()),
            Err(e) => return Err(e),
        };
        if node.kind != NodeKind::Typed
            || node.node_type.as_deref() != Some(NODE_TYPE)
            || node.trashed_at.is_some()
        {
            return Err(not_found());
        }
        Ok(node)
    }

    async fn content_of(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<(IssueContent, Option<crate::ids::VersionId>)> {
        let (manifest, head) = self
            .store
            .content(tenant, node)
            .await?
            .ok_or_else(not_found)?;
        let content = IssueContent::from_manifest(&manifest)
            .ok_or_else(|| Error::Internal(format!("issue {node}: the content does not read")))?;
        Ok((content, Some(head)))
    }

    /// `createIssue` (see the module docs).
    pub async fn create(
        &self,
        s: &Services,
        ctx: &Context,
        req: CreateIssue,
    ) -> Result<Written<Issue>> {
        refuse_share_link(ctx)?;
        let source = match ctx.actor.actor.kind {
            PrincipalKind::User => IssueSource::Person,
            PrincipalKind::Agent => IssueSource::Agent,
            _ => return Err(Error::user_required()),
        };
        authz::require(&*s.authz, &*s.nodes, ctx, req.parent_id, Role::Comment)
            .await
            .map_err(scope_as_permission)?;
        let role = authz::role_on(&*s.authz, &*s.nodes, ctx, req.parent_id).await?;
        if role < Some(Role::Comment) {
            return Err(Error::permission_denied());
        }
        if role < Some(Role::Edit) {
            if req.assignee.is_some() {
                return Err(commenter_refused("an assignee"));
            }
            if req.status.is_some() {
                return Err(commenter_refused("a status"));
            }
            if req.links.is_some() || req.app_id.is_some() {
                return Err(commenter_refused("links"));
            }
        } else if req.status.is_some() || req.links.is_some() {
            return Err(invalid_at(
                "status and links are not fields of createIssue (a new issue is open; link an \
                 app with app_id)",
                if req.status.is_some() {
                    "/status"
                } else {
                    "/links"
                },
            ));
        }
        // Counted once the caller may file, before any other work.
        self.limiter().hit(ctx.tenant, ctx.actor.actor.id.0)?;
        let title = check_title(&req.title)?;
        let body = req.body.unwrap_or_default();
        check_body(&body)?;
        let fields = req.fields.unwrap_or_default();
        let template = resolve_template(s, ctx, &req.template_id).await?;
        check_fields(&template.schema, &fields)?;
        let assignee = match req.assignee {
            Some(id) => Some(check_assignee(s, ctx.tenant, id, req.parent_id).await?),
            None => None,
        };
        if let Some(app) = req.app_id
            && let Err(e) = s.apps.get(ctx, app).await
        {
            return Err(if is_hidden(&e) {
                invalid_at("app_id is not an app you can see", "/app_id")
            } else {
                e
            });
        }
        let content = IssueContent {
            title,
            status: IssueStatus::Open,
            source,
            template_ref: template.reference,
            fields,
            body,
            assignee,
            links: IssueLinks {
                app_id: req.app_id,
                ..IssueLinks::default()
            },
            muted_until: None,
        };
        let owner = crate::nodes::rules::owner_of(ctx)?;
        let written = self
            .make(s, ctx, req.parent_id, NodeId::new(), &content, owner)
            .await?;
        let issue = self
            .view(written.value, content, role, Some((s, ctx)))
            .await?;
        Ok(Written {
            value: issue,
            change: written.change,
        })
    }

    /// Files a `monitoring` or `report` issue with the app `app` as actor (`{kind: app}`,
    /// `on_behalf_of` null; decision 0006, review R14). For the platform's own code only (O-3a,
    /// X-2, G-4), never a route: it checks no caller's rights and is not rate limited (O-3a caps
    /// new fingerprints per app). The owner of the node is the app's owner. The template is a
    /// gallery issue template. A `monitoring` issue needs a fingerprint.
    pub async fn file_platform_issue(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        req: PlatformIssue,
    ) -> Result<Written<Issue>> {
        self.file_platform_issue_as(s, tenant, app, None, req).await
    }

    /// [`Self::file_platform_issue`] with the node ID `node` that the caller chose (a fresh
    /// [`NodeId::new`]) for a `report` issue, so the caller can remove the node when it cannot
    /// finish the report (card REPORT-4, backlog T-231). A `monitoring` issue keeps the node of
    /// its fingerprint.
    pub(crate) async fn file_platform_issue_as(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        node: Option<NodeId>,
        req: PlatformIssue,
    ) -> Result<Written<Issue>> {
        self.file_platform_issue_tracked(s, tenant, app, node, req, None)
            .await
    }

    pub(crate) async fn file_platform_issue_tracked(
        &self,
        s: &Services,
        tenant: TenantId,
        app: NodeId,
        node: Option<NodeId>,
        req: PlatformIssue,
        wrote: Option<&mut bool>,
    ) -> Result<Written<Issue>> {
        if !matches!(req.source, IssueSource::Monitoring | IssueSource::Report) {
            return Err(Error::Internal(
                "the platform files only monitoring and report issues".into(),
            ));
        }
        if req.source == IssueSource::Monitoring && req.fingerprint.is_none() {
            return Err(invalid_at(
                "a monitoring issue needs a fingerprint",
                "/links/fingerprint",
            ));
        }
        let owner = self
            .store
            .app_owner(tenant, app)
            .await?
            .ok_or_else(|| Error::not_found("app"))?;
        let ctx = platform_ctx(tenant, app);
        let title = check_title(&req.title)?;
        check_body(&req.body)?;
        let bundled: Option<&[u8]> = match (req.source, req.template_id.as_str()) {
            (IssueSource::Monitoring, "gallery:issue-error") => Some(include_bytes!(
                "../../../../gallery/issue-error/template.yaml"
            )),
            // Reports from the report origin (card G-4) use the bug template the same way.
            (IssueSource::Report, "gallery:issue-bug") => Some(include_bytes!(
                "../../../../gallery/issue-bug/template.yaml"
            )),
            _ => None,
        };
        let template = if let Some(bytes) = bundled
            && s.templates
                .source()
                .get(req.template_id.trim_start_matches("gallery:"))
                .is_none()
        {
            // In-memory services and installations with an empty gallery can still ingest
            // errors and reports. Validate against the same shipped template and record its
            // actual version.
            let manifest = crate::templates::manifest::parse(bytes)
                .map_err(|_| Error::Internal("invalid bundled monitoring template".into()))?;
            ResolvedTemplate {
                reference: IssueTemplateRef {
                    template_id: req.template_id.clone(),
                    version: manifest["version"]
                        .as_str()
                        .ok_or_else(|| {
                            Error::Internal("missing monitoring template version".into())
                        })?
                        .into(),
                },
                schema: manifest
                    .pointer("/issue/schema")
                    .cloned()
                    .ok_or_else(|| Error::Internal("missing monitoring template schema".into()))?,
            }
        } else {
            resolve_template(s, &ctx, &req.template_id).await?
        };
        check_fields(&template.schema, &req.fields)?;
        let content = IssueContent {
            title,
            status: IssueStatus::Open,
            source: req.source,
            template_ref: template.reference,
            fields: req.fields,
            body: req.body,
            assignee: None,
            links: IssueLinks {
                app_id: Some(app),
                fingerprint: req.fingerprint,
                parent_issue_id: req.parent_issue_id,
                deployment_id: req.deployment_id,
                session_ids: Vec::new(),
                error_reference: req.error_reference,
                later: Default::default(),
            },
            muted_until: None,
        };
        let node = match (content.source, &content.links.fingerprint) {
            (IssueSource::Monitoring, Some(fp)) => {
                self.store.monitoring_node(tenant, app, fp).await?
            }
            _ => node.unwrap_or_default(),
        };
        let written = self
            .make(s, &ctx, req.parent_id, node, &content, owner)
            .await?;
        if let Some(wrote) = wrote {
            *wrote = true;
        }
        let issue = self.view(written.value, content, None, None).await?;
        Ok(Written {
            value: issue,
            change: written.change,
        })
    }

    /// `getIssue` (see the module docs).
    pub async fn get(&self, s: &Services, ctx: &Context, id: NodeId) -> Result<Issue> {
        refuse_share_link(ctx)?;
        let node = self.issue_node(s, ctx, id).await?;
        let (content, _) = self.content_of(ctx.tenant, id).await?;
        let role = node.my_role;
        self.view(node, content, role, Some((s, ctx))).await
    }

    /// `listIssues` (see the module docs).
    pub async fn list(&self, s: &Services, ctx: &Context, q: ListIssues) -> Result<Page<Issue>> {
        refuse_share_link(ctx)?;
        let limit = q.page.limit() as usize;
        // The cursor is sealed: it may name the last row of a scan that the caller cannot see
        // (second Kimi review of X-1, finding 2), so the caller can neither read nor make one.
        let key = s.tokens.derive_key(CURSOR_KEY_PURPOSE);
        let aad = format!(
            "listIssues:{}:{}",
            ctx.tenant.0,
            ctx.actor.actor.id.0.simple()
        );
        let after = match q.page.cursor.as_ref() {
            None => None,
            Some(c) => {
                let plain = crate::paging::open_cursor(&key, &aad, &c.0).ok_or_else(|| {
                    Error::api(ErrorCode::BadRequest, "the cursor is not one of listIssues")
                })?;
                Some(SortKey::decode(q.sort, &plain)?)
            }
        };
        if let Some(w) = q.within {
            // A folder the caller cannot see holds no issue for them; the answer is the same as
            // for an empty folder.
            match s.nodes.get(ctx, w).await {
                Ok(n) if n.trashed_at.is_none() => {}
                Ok(_) => return Ok(Page::empty()),
                Err(e) if is_hidden(&e) => return Ok(Page::empty()),
                Err(e) => return Err(e),
            }
        }
        let scan = self.scan_page.load(Ordering::Relaxed);
        let rows = self
            .store
            .scan(ctx.tenant, &q.filter, q.sort, after.as_ref(), scan)
            .await?;
        let mut items = Vec::new();
        let mut next = None;
        for (i, row) in rows.iter().enumerate() {
            if let Some(w) = q.within {
                match s.nodes.ancestors(ctx, row.node_id).await {
                    Ok(a) if a.contains(&w) => {}
                    Ok(_) => continue,
                    Err(e) if is_hidden(&e) => continue,
                    Err(e) => return Err(e),
                }
            }
            let node = match self.issue_node(s, ctx, row.node_id).await {
                Ok(n) => n,
                Err(e) if is_hidden(&e) => continue,
                Err(e) => return Err(e),
            };
            let (content, _) = match self.content_of(ctx.tenant, row.node_id).await {
                Ok(c) => c,
                Err(e) if is_hidden(&e) => continue,
                Err(e) => return Err(e),
            };
            let role = node.my_role;
            items.push(self.view(node, content, role, Some((s, ctx))).await?);
            if items.len() >= limit {
                if i + 1 < rows.len() || rows.len() >= scan {
                    next = Some(SortKey::of(q.sort, row).encode());
                }
                break;
            }
        }
        if items.len() < limit
            && rows.len() >= scan
            && let Some(last) = rows.last()
        {
            next = Some(SortKey::of(q.sort, last).encode());
        }
        Ok(Page {
            items,
            next_cursor: next.map(|plain| Cursor(crate::paging::seal_cursor(&key, &aad, &plain))),
        })
    }

    /// `updateIssue` (see the module docs).
    pub async fn update(
        &self,
        s: &Services,
        ctx: &Context,
        id: NodeId,
        req: UpdateIssue,
        if_revision: Option<i64>,
    ) -> Result<Written<Issue>> {
        refuse_share_link(ctx)?;
        self.issue_node(s, ctx, id).await?;
        authz::require(&*s.authz, &*s.nodes, ctx, id, Role::Edit)
            .await
            .map_err(scope_as_permission)?;
        if req.is_empty() {
            return Err(invalid_at("the change is empty", "/"));
        }
        // Without `If-Match`, a change made in between is not an error: the change is applied
        // again to the new head (a few times), so no other change is lost.
        let mut attempt = 0;
        let (content, w, now, release_hold) = loop {
            attempt += 1;
            let (content, row, write, release_hold) =
                self.change(s, ctx, id, &req, if_revision).await?;
            let now = row.updated_at;
            match self.store.write_version(ctx, write).await {
                Ok(w) => break (content, w, now, release_hold),
                Err(e) if is_changed(&e) && if_revision.is_none() && attempt < 3 => continue,
                Err(e) => return Err(e),
            }
        };
        if release_hold {
            self.sync_hold(s, ctx.tenant, id).await;
        }
        self.version_ready(s, ctx.tenant, id, w.value, now).await;
        let node = s.nodes.get(ctx, id).await?;
        let role = node.my_role;
        let issue = self.view(node, content, role, Some((s, ctx))).await?;
        Ok(Written {
            value: issue,
            change: w.change,
        })
    }

    pub(super) async fn version_ready(
        &self,
        s: &Services,
        tenant: TenantId,
        id: NodeId,
        version: crate::ids::VersionId,
        now: OffsetDateTime,
    ) {
        let status = crate::providers::ProviderStatus {
            node_id: id,
            state: crate::providers::ProviderState::Ready,
            generation: (now.unix_timestamp_nanos() / 1_000) as i64,
            observed_version_id: Some(version),
            reason: None,
            message: None,
            detail: None,
            export: None,
            at: now,
        };
        self.store_status(s, tenant, status).await;
    }

    /// The new content, row and version write of an `updateIssue` from the current head.
    async fn change(
        &self,
        s: &Services,
        ctx: &Context,
        id: NodeId,
        req: &UpdateIssue,
        if_revision: Option<i64>,
    ) -> Result<(IssueContent, IssueRow, VersionWrite, bool)> {
        let (mut content, head) = self.content_of(ctx.tenant, id).await?;
        let now = crate::now();
        let from = content.status;
        if let Some(t) = &req.title {
            content.title = check_title(t)?;
        }
        if let Some(b) = &req.body {
            check_body(b)?;
            content.body = b.clone();
        }
        if let Some(f) = &req.fields {
            // The fields follow the template as it is now; its version is recorded again.
            let t = resolve_template(s, ctx, &content.template_ref.template_id).await?;
            check_fields(&t.schema, f)?;
            content.template_ref = t.reference;
            content.fields = f.clone();
        }
        if let Some(st) = req.status {
            if st == IssueStatus::Regressed {
                return Err(invalid_at(
                    "regressed is set by the regression check, not by a person or agent",
                    "/status",
                ));
            }
            content.status = st;
        }
        if let Some(a) = req.assignee {
            content.assignee = match a {
                None => None,
                Some(uid) => Some(check_assignee(s, ctx.tenant, uid, id).await?),
            };
        }
        content.muted_until = mute_of(content.muted_at(now), req.muted, req.muted_until, now)?;
        let manifest = content.to_manifest()?;
        // The row comes from the provider (its create, or the `copied` hook of a copy). Until
        // then a change waits (`409`): a row made here would miss `issue.created` or keep the
        // platform source of a copied issue (Kimi review of X-1, findings 1 and 3).
        let mut row = self
            .store
            .get(ctx.tenant, id)
            .await?
            .ok_or_else(super::store::not_ready)?;
        row.apply(&content, now);
        let status_change = (from != content.status).then_some((from, content.status, "manual"));
        let report_hold = self
            .plan_report_hold_change(
                s,
                ctx.tenant,
                id,
                row.app_node_id,
                from,
                content.status,
                now,
            )
            .await?;
        let write = VersionWrite {
            node: id,
            manifest,
            row: row.clone(),
            expected_head: head,
            if_revision,
            status_change,
            report_hold,
        };
        let sync_hold = write.report_hold.is_some();
        Ok((content, row, write, sync_hold))
    }

    /// `listIssueEvents` (see the module docs).
    pub async fn events_of(
        &self,
        s: &Services,
        ctx: &Context,
        id: NodeId,
        page: PageRequest,
    ) -> Result<Page<Value>> {
        refuse_share_link(ctx)?;
        self.issue_node(s, ctx, id).await?;
        authz::require(&*s.authz, &*s.nodes, ctx, id, Role::Edit)
            .await
            .map_err(scope_as_permission)?;
        let (content, _) = self.content_of(ctx.tenant, id).await?;
        let Some(app) = content.links.app_id else {
            return Ok(Page::empty());
        };
        // Telemetry reads need `edit` on the app the error comes from.
        if !reads_app_records(s, ctx, Some(app)).await? {
            return Err(app_edit_required("reading the error events"));
        }
        let Some(fp) = content.links.fingerprint.as_deref() else {
            return Ok(Page::empty());
        };
        let _permit = s.telemetry.permit(ctx)?;
        self.events().occurrences(ctx.tenant, app, fp, page).await
    }
}
