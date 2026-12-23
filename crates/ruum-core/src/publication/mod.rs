//! Public projects, limited to items without children (card V-1a, decision 0009-10, design 9.9).
//!
//! `getProjectPublication` (`GET /v1/projects/{node_id}/publication`) and
//! `updateProjectPublication` (`PUT /v1/projects/{node_id}/publication`).
//!
//! # The V-1a rule
//!
//! Before restricted folders exist (decision 8: grants only add rights), only items that **cannot
//! have children** can be published, and the public grant stays per item
//! (`node:<item>#viewer@user:*` for `signed_in`, `node:<item>#viewer@anonymous:*` for `public`),
//! never on the project folder. Because such an item has no children, no later node can inherit
//! the grant.
//!
//! - **App nodes** (`kind: app`, typed node `webapp`, provider `ruum.webapp`): `child_types` is
//!   empty, so an app node cannot have child nodes. Published with `audience: public`, the app's
//!   live `settings.access` is raised to `public` (and `report_widget.enabled` turned off, as in
//!   APP-1 / decision 0006-19), recording its prior `access` in
//!   `project_publications.app_previous_access` so unpublishing, switching away from `public`,
//!   moving out of the project folder or trashing restores it.
//! - **Database nodes** (`kind: database`, typed node `database`, provider `ruum.database`; card
//!   V-1b): a live (non-branch) database node may be published with a non-empty `public_schema`
//!   of existing tables or views (`public.<table>` on Postgres, `main.<table>` on SQLite).
//!   Publishing a database writes ONLY the non-inheriting `node:<db>#public_schema_reader@user:*`
//!   or `@anonymous:*` tuple — NEVER `node#viewer`, so child branches (including `data: full`
//!   branches, existing or created later) never inherit access and guests of the tenant get no
//!   `Role::View` or `query_read` rights. Database branches themselves are refused with
//!   `422 item_not_publishable`.
//! - **Folders, files, links, issues, repos, nodes outside the project, mismatched kinds**:
//!   refused with `422 validation_failed`, `error.details.pointer: "/items/<n>"`, hint
//!   `item_not_publishable`.
//!
//! # A revoked approval
//!
//! When the platform withdraws a tenant's public-apps approval, every publication of the tenant
//! that is not `private` becomes `private` with no items, its tuples are deleted and the access it
//! raised is lowered again (Kimi's independent pass of V-1a, finding 1; T-199). A `signed_in`
//! publication writes `node:<app>#viewer@user:*` and leaves the app's `access` at `platform`, so
//! the gateway admits a signed-in outsider through `use` alone; its check of the current approval
//! covers only `access: public`. Without this step an outsider would keep using the app after the
//! approval is withdrawn. The approval change and the closing are one step: in Postgres one
//! transaction that takes the publication lock ([`postgres::close_after_approval_revoked`]); in
//! memory the app store calls [`PublicationCleanup::on_public_apps_revoked`], which takes the
//! store's write lock. A save checks the approval again under the same lock, so a save that races
//! the revocation either commits first (and is closed) or sees the revocation (and is refused with
//! `403 public_apps_not_allowed`). A closed publication stays closed when the approval comes back:
//! an owner or admin publishes again.
//!
//! The tuple deletions go through the outbox and can be late (SpiceDB down, a stuck row of the
//! tenant). The gateway's session check does not wait for them: when `user:*` gives every
//! signed-in user `use` on the app, but the approval is off or no `signed_in` publication lists
//! the app now ([`PublicationStore::signed_in_lists`]), only a member of the tenant is admitted
//! (`ruum_api::internal::gateway`, `stale_public_grant`; Kimi's independent review of V-1a round 2,
//! finding 1, and its re-check). This covers a revocation, a re-approval while the deletion still
//! waits, an unpublish, and the move and trash cleanups.
//!
//! # Removals only lower access
//!
//! Unpublishing, switching away from `public`, moving out and trashing restore `platform` only
//! when the app was `platform` before the publication and is still `public` now. They never raise
//! an app to `public`: a person who lowered the app later keeps that decision, and a member or an
//! agent who moves or trashes the app never makes it public (finding 2 of the same pass). Only an
//! app that becomes public in a publication now is raised; an app that stays in a publication
//! (also when a cleanup removes another item next to it) keeps the access a person gave it since.
//! An owner or admin who wants a lowered app public again sets its access (`updateAppSettings`).
//!
//! # Lock order (Postgres)
//!
//! Every writer of `project_publications` takes the tenant's publication lock before its first
//! journal entry, because `journal::postgres::append` locks the tenant's `journal_counters` row
//! until the commit: a save, a revocation, and the move and trash cleanups (which run before the
//! node store writes `node.moved` / `node.trashed`). So no transaction holds the counter while it
//! waits for the publication lock (Kimi re-check of T-199, finding 3).
//!
//! The lock also comes before every node lock of a save, a move and a trash (Kimi's independent
//! review of V-1a round 2, finding 3). A save takes it exclusive, then the share locks on the item
//! paths, then the project folder. A move or a trash takes it shared as the first statement of its
//! transaction, then its node rows. Before, a save that held the share lock on an app and waited
//! for the project folder deadlocked with a trash of that folder, which held the folder and waited
//! for the app's row. Now one of them waits for the other before it locks any node row. Moves and
//! trashes do not wait for each other at this lock (shared mode), but at the tenant's tree lock,
//! which they take right after it (`nodes::postgres`, "The tree lock"). Their cleanups only update
//! rows of `project_publications` (only a save inserts a row).
//!
//! The full order per transaction:
//! - save: publication lock (exclusive), item path rows (share), project folder, `apps` rows,
//!   journal counter;
//! - revocation: `tenant_app_settings` row, publication lock (exclusive), `project_publications`
//!   rows, `apps` rows, journal counter;
//! - move and trash: publication lock (shared), tree lock, node rows, `project_publications` rows, `apps`
//!   rows, journal counter.

pub mod memory;
pub mod postgres;

#[cfg(test)]
mod tests;

use crate::actor::{Actor, Context, PrincipalKind, require_user_actor};
use crate::apps::settings::{Access, AppSettings};
use crate::apps::store::AppStore;
use crate::authz::{self, Authz, Relationship, RelationshipUpdate, Role, SubjectRef, tuples};
use crate::databases::DatabaseService;
use crate::databases::engine::{EngineError, EngineKind};
use crate::databases::query::own_schema;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId};
use crate::journal::ChangeInfo;
use crate::nodes::{ChildOrder, NodeKind, NodeStore, rules as node_rules};
use crate::paging::PageRequest;
use crate::providers::ProviderRegistry;
use crate::tenants::{MemberRole, TenantStore};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use time::OffsetDateTime;

/// The most items a single `updateProjectPublication` request may list (`openapi.yaml`).
pub const MAX_ITEMS: usize = 20;
/// The most tables or views a single published database item may expose in `public_schema`.
pub const MAX_PUBLIC_SCHEMA_TABLES: usize = 100;
/// The longest `schema.table` entry in `public_schema` (`openapi.yaml`).
pub const MAX_PUBLIC_SCHEMA_ENTRY_LEN: usize = 200;

/// `ProjectPublicationAudience` (`publication_audience` enum in migration 0011).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    sqlx::Type,
)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "publication_audience", rename_all = "snake_case")]
pub enum Audience {
    #[default]
    Private,
    SignedIn,
    Public,
}

impl Audience {
    pub fn as_str(self) -> &'static str {
        match self {
            Audience::Private => "private",
            Audience::SignedIn => "signed_in",
            Audience::Public => "public",
        }
    }
}

/// `ProjectPublicationItem.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    App,
    Repo,
    Database,
    Issues,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::App => "app",
            ItemKind::Repo => "repo",
            ItemKind::Database => "database",
            ItemKind::Issues => "issues",
        }
    }
}

/// `ProjectPublicationItem`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicationItem {
    pub node_id: NodeId,
    pub kind: ItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_schema: Option<Vec<String>>,
}

/// `ProjectPublication` (the API answer of `getProjectPublication` and
/// `updateProjectPublication`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPublication {
    pub node_id: NodeId,
    pub audience: Audience,
    pub items: Vec<PublicationItem>,
    pub updated_by: Option<Actor>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub updated_at: Option<OffsetDateTime>,
}

impl ProjectPublication {
    /// The default private publication of a project folder that has never been published.
    pub fn private(node_id: NodeId) -> Self {
        Self {
            node_id,
            audience: Audience::Private,
            items: Vec::new(),
            updated_by: None,
            updated_at: None,
        }
    }

    pub fn from_row(row: PublicationRow) -> Self {
        Self {
            node_id: row.project_node_id,
            audience: row.audience,
            items: row.items,
            updated_by: row.updated_by.map(Actor::user),
            updated_at: Some(row.updated_at),
        }
    }
}

/// `UpdateProjectPublicationRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct UpdatePublicationRequest {
    pub audience: Audience,
    pub items: Vec<PublicationItem>,
}

/// One stored row of `project_publications`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationRow {
    pub tenant_id: TenantId,
    pub project_node_id: NodeId,
    pub audience: Audience,
    pub items: Vec<PublicationItem>,
    /// Each app's `settings.access` before this publication raised it to `public` (migration
    /// 0039), so unpublishing, moving out or trashing restores it.
    pub app_previous_access: BTreeMap<NodeId, Access>,
    pub updated_by: Option<UserId>,
    pub updated_at: OffsetDateTime,
}

// ------------------------------------------------------------------------------ errors

/// `422 validation_failed`, `error.details.pointer` = `/items/<index>`, hint
/// `item_not_publishable`.
pub fn item_not_publishable(index: usize, message: impl Into<String>) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint("item_not_publishable")
            .with_details(json!({ "pointer": format!("/items/{index}") })),
    )
}

/// `422 validation_failed` with a JSON pointer in `error.details.pointer`.
fn validation_at(pointer: impl Into<String>, message: impl Into<String>, hint: &str) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(hint)
            .with_details(json!({ "pointer": pointer.into() })),
    )
}

/// `403 permission_denied`, hint `tenant_admin_required`.
pub fn tenant_admin_required() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "only an owner or admin of the space makes a project public",
        )
        .with_hint("tenant_admin_required"),
    )
}

/// `403 permission_denied`, hint `public_apps_not_allowed`.
pub fn public_apps_not_allowed() -> Error {
    crate::apps::settings::public_apps_not_allowed()
}

// ------------------------------------------------------------------------------ pure rules

/// The wildcard subject of a publication audience (`user:*` for `signed_in`, `anonymous:*` for
/// `public`, `None` for `private`).
pub fn viewer_subject(audience: Audience) -> Option<SubjectRef> {
    match audience {
        Audience::Private => None,
        Audience::SignedIn => Some(SubjectRef::any_user()),
        Audience::Public => Some(SubjectRef::any_anonymous()),
    }
}

/// The `data` of a `project.publication_changed` journal entry
/// (`contracts/events/project.publication_changed.schema.json`: `audience` and `items` with
/// `node_id` and `kind` only, `additionalProperties: false`).
pub fn publication_changed_data(audience: Audience, items: &[PublicationItem]) -> Value {
    let entries: Vec<Value> = items
        .iter()
        .map(|i| json!({ "node_id": i.node_id, "kind": i.kind }))
        .collect();
    json!({
        "audience": audience,
        "items": entries,
    })
}

/// The committed public-schema visibility for one database node across all publications of its
/// tenant (card V-1b). Kept split by audience so `signed_in`-only tables never leak to anonymous
/// callers or receive `Cache-Control: public`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishedDatabase {
    /// Sorted, deduplicated `<schema>.<table>` entries published with `audience: public`.
    pub public_tables: Vec<String>,
    /// Sorted, deduplicated `<schema>.<table>` entries published with `audience: signed_in`.
    /// Empty when queried for an anonymous caller.
    pub signed_in_tables: Vec<String>,
}

/// The relationship tuple written for one published item:
/// - `ItemKind::App`: `node:<item>#viewer@<subject>` (childless node; V-1a)
/// - `ItemKind::Database`: `node:<item>#public_schema_reader@<subject>` (non-inheriting; V-1b)
pub fn item_tuple(node: NodeId, kind: ItemKind, subject: SubjectRef) -> Option<Relationship> {
    match kind {
        ItemKind::App => Some(tuples::public_viewer(node, subject)),
        ItemKind::Database => Some(tuples::public_schema_reader(node, subject)),
        ItemKind::Repo | ItemKind::Issues => None,
    }
}

/// Parses one `public_schema` entry (`<schema>.<table>`), returning the table name when the
/// schema matches `own` (`public` on Postgres, `main` on SQLite) and the table name is non-empty,
/// contains no dots and does not start with `ruum_`.
pub fn parse_public_schema_entry<'a>(own: &str, entry: &'a str) -> Option<&'a str> {
    if entry.len() > MAX_PUBLIC_SCHEMA_ENTRY_LEN {
        return None;
    }
    let (schema, table) = entry.split_once('.')?;
    if schema != own || table.is_empty() || table.contains('.') {
        return None;
    }
    if table.to_ascii_lowercase().starts_with("ruum_") {
        return None;
    }
    Some(table)
}

/// The relationship tuple difference between `(old_audience, old_items)` and
/// `(new_audience, new_items)` for one project, given all other publications of the same tenant.
///
/// Every tuple is written on an item node (`viewer` for apps, non-inheriting
/// `public_schema_reader` for databases), never on the project folder. A tuple that another
/// publication of the tenant still needs is never deleted.
pub fn tuple_diff(
    old_audience: Audience,
    old_items: &[PublicationItem],
    new_audience: Audience,
    new_items: &[PublicationItem],
    others: &[PublicationRow],
) -> Vec<RelationshipUpdate> {
    let mut had: BTreeSet<(NodeId, ItemKind, Audience)> = BTreeSet::new();
    if old_audience != Audience::Private {
        for item in old_items {
            had.insert((item.node_id, item.kind, old_audience));
        }
    }
    let mut want: BTreeSet<(NodeId, ItemKind, Audience)> = BTreeSet::new();
    if new_audience != Audience::Private {
        for item in new_items {
            want.insert((item.node_id, item.kind, new_audience));
        }
    }
    let mut kept_elsewhere: BTreeSet<(NodeId, ItemKind, Audience)> = BTreeSet::new();
    for other in others {
        if other.audience != Audience::Private {
            for item in &other.items {
                kept_elsewhere.insert((item.node_id, item.kind, other.audience));
            }
        }
    }
    let mut updates = Vec::new();
    for &(node, kind, aud) in had.difference(&want) {
        if !kept_elsewhere.contains(&(node, kind, aud))
            && let Some(subject) = viewer_subject(aud)
            && let Some(rel) = item_tuple(node, kind, subject)
        {
            updates.push(RelationshipUpdate::Delete(rel));
        }
    }
    for &(node, kind, aud) in want.difference(&had) {
        if let Some(subject) = viewer_subject(aud)
            && let Some(rel) = item_tuple(node, kind, subject)
        {
            updates.push(RelationshipUpdate::Touch(rel));
        }
    }
    updates
}

/// Plans how `apps.settings.access` changes when a publication moves from `(old_audience,
/// old_items, old_prev)` to `(new_audience, new_items)`, taking into account other publications of
/// the same tenant.
///
/// Returns `(new_previous_access, app_access_changes)`. A change to `public` only comes from an
/// app that was not public in this publication before and is now (the publisher is an owner or
/// admin, checked by the service); an app that stays is never raised again, and every change of
/// an app that leaves its last public publication is a change to `platform`.
pub fn app_access_plan(
    old_audience: Audience,
    old_items: &[PublicationItem],
    old_prev: &BTreeMap<NodeId, Access>,
    new_audience: Audience,
    new_items: &[PublicationItem],
    others: &[PublicationRow],
    current_access: &HashMap<NodeId, Access>,
) -> (BTreeMap<NodeId, Access>, Vec<(NodeId, Access)>) {
    let mut other_public_apps: BTreeSet<NodeId> = BTreeSet::new();
    let mut other_prev: HashMap<NodeId, Access> = HashMap::new();
    for other in others {
        if other.audience == Audience::Public {
            for item in &other.items {
                if item.kind == ItemKind::App {
                    other_public_apps.insert(item.node_id);
                }
            }
            for (&id, &prev) in &other.app_previous_access {
                other_prev.entry(id).or_insert(prev);
            }
        }
    }

    let old_public: BTreeSet<NodeId> = if old_audience == Audience::Public {
        old_items
            .iter()
            .filter(|i| i.kind == ItemKind::App)
            .map(|i| i.node_id)
            .collect()
    } else {
        BTreeSet::new()
    };
    let new_public: BTreeSet<NodeId> = if new_audience == Audience::Public {
        new_items
            .iter()
            .filter(|i| i.kind == ItemKind::App)
            .map(|i| i.node_id)
            .collect()
    } else {
        BTreeSet::new()
    };

    let mut new_prev = BTreeMap::new();
    let mut changes = Vec::new();

    for &app_id in &new_public {
        let prev = old_prev
            .get(&app_id)
            .copied()
            .or_else(|| other_prev.get(&app_id).copied())
            .or_else(|| current_access.get(&app_id).copied())
            .unwrap_or(Access::Platform);
        new_prev.insert(app_id, prev);
        // Only an app that becomes public in this publication now is raised (its publisher is
        // an owner or admin, checked by the service). An app that stays in the publication is
        // never raised again: a person may have lowered it to `platform` since, and a cleanup
        // that removes another item (a move or trash by a member or an agent) keeps it in
        // `new_public` (Kimi re-check of T-199, finding 1).
        if !old_public.contains(&app_id)
            && current_access.get(&app_id).copied() != Some(Access::Public)
        {
            changes.push((app_id, Access::Public));
        }
    }

    // A removal only ever lowers access (Kimi's independent pass of V-1a, finding 2; T-199): it
    // restores `platform` when the app was `platform` before the publication and is still
    // `public` now. It never raises `platform` to `public`: when the recorded previous value is
    // `public` and a person lowered the app to `platform` later, that later decision stands, and
    // a cleanup run by a member or an agent (move, trash) never makes an app public, which only
    // an owner or admin may do (`settings::apply`).
    for &app_id in old_public.difference(&new_public) {
        if other_public_apps.contains(&app_id) {
            continue;
        }
        let previous = old_prev.get(&app_id).copied().unwrap_or(Access::Platform);
        if previous == Access::Platform && current_access.get(&app_id) == Some(&Access::Public) {
            changes.push((app_id, Access::Platform));
        }
    }

    (new_prev, changes)
}

/// Applies a publication-driven access transition to `AppSettings` (matching APP-1 / decision
/// 0006-19: raising to `public` turns the report widget off).
pub fn next_app_settings(current: &AppSettings, target: Access) -> AppSettings {
    let mut next = current.clone();
    if target == Access::Public && current.access != Access::Public {
        next.access = Access::Public;
        next.report_widget.enabled = false;
    } else {
        next.access = target;
    }
    next
}

// ------------------------------------------------------------------------------ store trait

/// Persistence of `project_publications` with atomic relationship outbox and journal writes.
#[async_trait]
pub trait PublicationStore: Send + Sync {
    /// Reads the stored publication row for `project`, if any.
    async fn get(&self, tenant: TenantId, project: NodeId) -> Result<Option<PublicationRow>>;

    /// Whether a `signed_in` publication of the tenant lists `node` as an app item now: the only
    /// state that backs `node:<node>#viewer@user:*`. The gateway's session check asks it when
    /// `user:*` is in the graph, because a deletion of the tuple can still wait in the outbox
    /// (Kimi's re-check of the V-1a round 2 fixes, finding 1).
    async fn signed_in_lists(&self, tenant: TenantId, node: NodeId) -> Result<bool>;

    /// Returns the committed `public_schema` tables/views for `database` across all matching
    /// publications of `tenant` (`audience: public` always; `audience: signed_in` only when
    /// `signed_in` is true; card V-1b). Returns `None` when no matching publication lists
    /// `database` with a non-empty `public_schema`.
    async fn published_database(
        &self,
        tenant: TenantId,
        database: NodeId,
        signed_in: bool,
    ) -> Result<Option<PublishedDatabase>>;

    /// Atomically updates `project_publications`, bumps the project folder's revision (checking
    /// `if_revision`), updates affected apps' live `access`, writes the relationship tuple diff
    /// through the outbox and appends `project.publication_changed`.
    ///
    /// Returns `(row, new_project_revision, change)`.
    async fn save(
        &self,
        ctx: &Context,
        project: NodeId,
        if_revision: Option<i64>,
        audience: Audience,
        items: Vec<PublicationItem>,
        updated_by: UserId,
    ) -> Result<(PublicationRow, i64, ChangeInfo)>;
}

/// Hook called by `MemoryNodeStore` when nodes move, are trashed or are purged so publications
/// drop escaped or trashed items and remove their tuples in the same step.
///
/// The Postgres node store runs [`postgres::cleanup_after_move`] and
/// [`postgres::cleanup_after_trash`] directly inside its own database transaction instead.
///
/// An implementation may write the tuples itself, under its own write lock, and return no
/// updates: the in-memory store does, so a later save's tuple is never undone by an older
/// cleanup (Kimi re-check of V-1a). The caller applies whatever updates are returned.
#[async_trait]
pub trait PublicationCleanup: Send + Sync {
    /// Removes any published items in `moved_subtree` whose project folder is no longer in
    /// `ancestors_of`. Returns relationship updates the caller still applies.
    async fn on_moved(
        &self,
        ctx: &Context,
        moved_subtree: &[NodeId],
        ancestors_of: &HashMap<NodeId, Vec<NodeId>>,
    ) -> Result<Vec<RelationshipUpdate>>;

    /// Removes any published items in `trashed_ids` (and clears any publication whose project
    /// folder is in `trashed_ids`). Returns relationship updates the caller still applies.
    async fn on_trashed(
        &self,
        ctx: &Context,
        trashed_ids: &[NodeId],
    ) -> Result<Vec<RelationshipUpdate>>;

    /// Deletes any `project_publications` rows whose project folder is in `purged_ids`.
    fn on_purged(&self, tenant: TenantId, purged_ids: &[NodeId]);

    /// The platform withdrew the tenant's public-apps approval: every publication of the tenant
    /// that is not `private` becomes `private` with no items, its tuples are deleted and the
    /// access it raised is lowered again (module docs, "A revoked approval"). `ctx` is
    /// [`platform_ctx`] of the tenant. The in-memory app store calls it after it changed the
    /// approval; the Postgres app store runs [`postgres::close_after_approval_revoked`] in its
    /// own transaction instead.
    async fn on_public_apps_revoked(&self, ctx: &Context) -> Result<()>;
}

/// The context of a write the platform does in `tenant` (the closing of publications on a
/// revoked approval): the system principal ([`crate::databases::classes::system_actor`]), for
/// nobody.
pub fn platform_ctx(tenant: TenantId) -> Context {
    Context {
        tenant,
        actor: crate::databases::classes::system_actor(),
        scope: None,
        idempotency_key: None,
    }
}

// ------------------------------------------------------------------------------ service

/// What [`PublicationService`] needs.
#[derive(Clone)]
pub struct PublicationDeps {
    pub nodes: Arc<dyn NodeStore>,
    pub authz: Arc<dyn Authz>,
    pub tenants: Arc<dyn TenantStore>,
    pub apps: Arc<dyn AppStore>,
    pub databases: Arc<DatabaseService>,
    pub providers: Arc<ProviderRegistry>,
    pub store: Arc<dyn PublicationStore>,
}

/// `getProjectPublication` and `updateProjectPublication`.
#[derive(Clone)]
pub struct PublicationService {
    deps: PublicationDeps,
}

impl PublicationService {
    pub fn new(deps: PublicationDeps) -> Self {
        Self { deps }
    }

    pub fn store(&self) -> &Arc<dyn PublicationStore> {
        &self.deps.store
    }

    /// `getProjectPublication` (`GET /v1/projects/{node_id}/publication`).
    ///
    /// Needs `view` on the project folder. Returns the publication and the project folder's
    /// revision (for `ETag`).
    pub async fn get(
        &self,
        ctx: &Context,
        project_id: NodeId,
    ) -> Result<(ProjectPublication, i64)> {
        if ctx.actor.actor.kind == PrincipalKind::ShareLink {
            return Err(Error::user_required());
        }
        let d = &self.deps;
        let project = d.nodes.get(ctx, project_id).await?;
        if project.trashed_at.is_some() {
            return Err(node_rules::node_not_found());
        }
        if project.kind != NodeKind::Folder {
            // The GET declares no 422 (as `getApp` answers `not_an_app`): a node that is not a
            // folder has no project publication.
            return Err(Error::not_found("project folder"));
        }
        let pub_row = d.store.get(ctx.tenant, project_id).await?;
        let publication = match pub_row {
            Some(row) => ProjectPublication::from_row(row),
            None => ProjectPublication::private(project_id),
        };
        Ok((publication, project.revision))
    }

    /// `updateProjectPublication` (`PUT /v1/projects/{node_id}/publication`).
    ///
    /// Users only (`403 user_required`). Checks `manage` on the project folder, `If-Match`
    /// (`412`), platform public-apps approval (`403 public_apps_not_allowed`), owner/admin role
    /// (`403 tenant_admin_required`), and each item's `manage` right, ancestry inside the project
    /// folder, real node type and no-children guarantee (`422 item_not_publishable`).
    pub async fn update(
        &self,
        ctx: &Context,
        project_id: NodeId,
        req: UpdatePublicationRequest,
        if_revision: Option<i64>,
    ) -> Result<(ProjectPublication, i64)> {
        let user = require_user_actor(ctx)?;
        let d = &self.deps;

        // Project folder must exist, not be trashed, be viewable/manageable, and be a folder.
        let project = d.nodes.get(ctx, project_id).await?;
        if project.trashed_at.is_some() {
            return Err(node_rules::node_not_found());
        }
        authz::require(&*d.authz, &*d.nodes, ctx, project_id, Role::Manage).await?;
        if project.kind != NodeKind::Folder {
            return Err(validation_at(
                "/",
                "only a folder can be published as a project",
                "project_not_a_folder",
            ));
        }
        node_rules::check_revision(&project, if_revision)?;

        // Platform approval (for non-private audiences) and tenant owner/admin role.
        if req.audience != Audience::Private {
            let approved = d
                .apps
                .tenant_settings(ctx.tenant)
                .await?
                .is_some_and(|t| t.public_apps_approved);
            if !approved {
                return Err(public_apps_not_allowed());
            }
        }
        let role = d.tenants.role_of(ctx.tenant, user).await?;
        if !matches!(role, Some(MemberRole::Owner | MemberRole::Admin)) {
            return Err(tenant_admin_required());
        }

        // Validate the item list.
        if req.items.len() > MAX_ITEMS {
            return Err(validation_at(
                "/items",
                format!("at most {MAX_ITEMS} items can be listed in one publication"),
                "too_many_items",
            ));
        }
        let mut seen: HashSet<NodeId> = HashSet::with_capacity(req.items.len());
        let mut normalized: Vec<PublicationItem> = Vec::with_capacity(req.items.len());
        for (idx, item) in req.items.into_iter().enumerate() {
            if !seen.insert(item.node_id) {
                return Err(validation_at(
                    format!("/items/{idx}"),
                    "each item can appear at most once",
                    "duplicate_item",
                ));
            }
            match item.kind {
                ItemKind::Repo => {
                    return Err(item_not_publishable(
                        idx,
                        "repos cannot be published before step 4 and restricted folders",
                    ));
                }
                ItemKind::Issues => {
                    return Err(item_not_publishable(
                        idx,
                        "issues cannot be published before restricted folders",
                    ));
                }
                ItemKind::Database => {
                    // Card V-1b: a live (non-branch) database node inside the project folder may
                    // be published with a non-empty `public_schema` of existing tables or views
                    // in its own schema. Only the non-inheriting `public_schema_reader` tuple is
                    // written, never `viewer`, so child branches never inherit access.
                    let node = d.nodes.get(ctx, item.node_id).await?;
                    if node.trashed_at.is_some() {
                        return Err(node_rules::node_not_found());
                    }
                    authz::require(&*d.authz, &*d.nodes, ctx, item.node_id, Role::Manage).await?;

                    let is_database = node.kind == NodeKind::Typed
                        && node.node_type.as_deref() == Some(crate::databases::NODE_TYPE);
                    if !is_database {
                        return Err(item_not_publishable(
                            idx,
                            "only database nodes can be published as kind database",
                        ));
                    }

                    // The database must live inside the project folder (at any depth).
                    let ancestors = d.nodes.ancestors(ctx, item.node_id).await?;
                    if !ancestors.contains(&project_id) {
                        return Err(item_not_publishable(
                            idx,
                            "the item is not inside this project folder",
                        ));
                    }

                    // Load the database row: must be provisioned and MUST NOT be a branch.
                    let db_deps = d.databases.deps();
                    let Some(db_row) = db_deps.store.get(ctx.tenant, item.node_id).await? else {
                        return Err(Error::Api(
                            ApiError::new(
                                ErrorCode::Conflict,
                                "the database is still being set up",
                            )
                            .with_hint("database_not_ready"),
                        ));
                    };
                    if db_row.branch_of.is_some() {
                        return Err(item_not_publishable(
                            idx,
                            "a database branch cannot be published; publish the live database \
                             instead",
                        ));
                    }

                    // Validate `public_schema`: non-empty list of existing tables/views in the
                    // database's own schema (`public` on Postgres, `main` on SQLite).
                    let entries = item.public_schema.unwrap_or_default();
                    if entries.is_empty() {
                        return Err(validation_at(
                            format!("/items/{idx}/public_schema"),
                            "a published database needs at least one table or view in \
                             public_schema",
                            "public_schema_required",
                        ));
                    }
                    if entries.len() > MAX_PUBLIC_SCHEMA_TABLES {
                        return Err(validation_at(
                            format!("/items/{idx}/public_schema"),
                            format!(
                                "at most {MAX_PUBLIC_SCHEMA_TABLES} tables or views can be listed \
                                 in public_schema"
                            ),
                            "public_schema_too_large",
                        ));
                    }
                    let engine_impl = db_deps.engines.get(db_row.engine).ok_or_else(|| {
                        Error::Internal("the engine of the database is gone".into())
                    })?;
                    let catalog =
                        engine_impl
                            .catalog(&db_row.database_ref())
                            .await
                            .map_err(|e| match e {
                                EngineError::NotReady => Error::Api(
                                    ApiError::new(
                                        ErrorCode::Conflict,
                                        "the database is not ready yet",
                                    )
                                    .with_hint("database_not_ready"),
                                ),
                                other => Error::Internal(format!("catalog: {other}")),
                            })?;
                    let own = own_schema(db_row.engine);
                    let mut canonical = Vec::with_capacity(entries.len());
                    let mut seen_tables: HashSet<String> = HashSet::with_capacity(entries.len());
                    for (j, entry) in entries.iter().enumerate() {
                        let Some(table_name) = parse_public_schema_entry(own, entry) else {
                            return Err(validation_at(
                                format!("/items/{idx}/public_schema/{j}"),
                                format!(
                                    "each public_schema entry must be {own}.<table> in the \
                                     database's own schema"
                                ),
                                "invalid_public_schema",
                            ));
                        };
                        let found = catalog.tables.iter().find(|t| {
                            t.schema == own
                                && !t.name.to_ascii_lowercase().starts_with("ruum_")
                                && match db_row.engine {
                                    EngineKind::Postgres => t.name == table_name,
                                    EngineKind::Sqlite => t.name.eq_ignore_ascii_case(table_name),
                                }
                        });
                        let Some(t) = found else {
                            return Err(validation_at(
                                format!("/items/{idx}/public_schema/{j}"),
                                format!("table or view {entry:?} does not exist in schema {own}"),
                                "invalid_public_schema",
                            ));
                        };
                        let key = match db_row.engine {
                            EngineKind::Postgres => t.name.clone(),
                            EngineKind::Sqlite => t.name.to_ascii_lowercase(),
                        };
                        if !seen_tables.insert(key) {
                            return Err(validation_at(
                                format!("/items/{idx}/public_schema/{j}"),
                                "each table or view can appear at most once in public_schema",
                                "duplicate_public_table",
                            ));
                        }
                        canonical.push(format!("{own}.{}", t.name));
                    }

                    normalized.push(PublicationItem {
                        node_id: item.node_id,
                        kind: ItemKind::Database,
                        public_schema: Some(canonical),
                    });
                }
                ItemKind::App => {
                    if item.public_schema.is_some() {
                        return Err(validation_at(
                            format!("/items/{idx}/public_schema"),
                            "public_schema is only for database items",
                            "public_schema_not_allowed",
                        ));
                    }
                    // Look up the node in this tenant first: a node of another tenant or one the
                    // caller cannot see is `404 not_found` (isolation).
                    let node = d.nodes.get(ctx, item.node_id).await?;
                    if node.trashed_at.is_some() {
                        return Err(node_rules::node_not_found());
                    }
                    authz::require(&*d.authz, &*d.nodes, ctx, item.node_id, Role::Manage).await?;

                    // Real node type must be a typed `webapp` node (never a folder, file, link,
                    // issue, database or mismatched kind).
                    let is_webapp = node.kind == NodeKind::Typed
                        && node.node_type.as_deref() == Some(crate::apps::NODE_TYPE);
                    if !is_webapp {
                        return Err(item_not_publishable(
                            idx,
                            "only web app nodes can be published as kind app",
                        ));
                    }

                    // Server-side "no children" guarantee: the type must declare no child types
                    // and the node must have no live children.
                    if !d.providers.child_types(crate::apps::NODE_TYPE).is_empty() {
                        return Err(item_not_publishable(
                            idx,
                            "this node type can have child nodes and cannot be published",
                        ));
                    }
                    let children = d
                        .nodes
                        .list_children(
                            ctx,
                            item.node_id,
                            ChildOrder::Name,
                            PageRequest {
                                cursor: None,
                                limit: Some(1),
                            },
                        )
                        .await?;
                    if !children.items.is_empty() {
                        return Err(item_not_publishable(
                            idx,
                            "a node with child nodes cannot be published",
                        ));
                    }

                    // The item must live inside the project folder (at any depth).
                    let ancestors = d.nodes.ancestors(ctx, item.node_id).await?;
                    if !ancestors.contains(&project_id) {
                        return Err(item_not_publishable(
                            idx,
                            "the item is not inside this project folder",
                        ));
                    }

                    // The app row must exist in `apps`.
                    if d.apps.get_app(ctx.tenant, item.node_id).await?.is_none() {
                        return Err(Error::Api(
                            ApiError::new(ErrorCode::Conflict, "the app is still being set up")
                                .with_hint("try again in a few seconds"),
                        ));
                    }

                    normalized.push(PublicationItem {
                        node_id: item.node_id,
                        kind: ItemKind::App,
                        public_schema: None,
                    });
                }
            }
        }

        // Audience `private` publishes nothing and removes every tuple.
        let stored_items = if req.audience == Audience::Private {
            Vec::new()
        } else {
            normalized
        };

        let (row, rev, _change) = d
            .store
            .save(
                ctx,
                project_id,
                if_revision,
                req.audience,
                stored_items,
                user,
            )
            .await?;
        Ok((ProjectPublication::from_row(row), rev))
    }
}

/// Replaces the publication store on `services` with a fresh in-memory implementation wired to
/// `services`'s current `apps`, `authz`, `tenants` and `providers` (and attaches its cleanup hook
/// to `handles.nodes`).
pub fn install_memory(services: &mut crate::Services, handles: &crate::services::MemoryHandles) {
    let store = Arc::new(memory::MemoryPublicationStore::new(
        handles.nodes.clone(),
        services.apps.store().clone(),
        services.authz.clone(),
        handles.journal.clone(),
    ));
    handles.nodes.set_publications(store.clone());
    services
        .apps
        .store()
        .set_publication_cleanup(Some(store.clone()), services.authz.clone());
    services.publications = Arc::new(PublicationService::new(PublicationDeps {
        nodes: services.nodes.clone(),
        authz: services.authz.clone(),
        tenants: services.tenants.clone(),
        apps: services.apps.store().clone(),
        databases: services.databases.clone(),
        providers: services.providers.clone(),
        store,
    }));
}

/// Replaces the publication store on `services` with the Postgres implementation.
pub fn install_postgres(services: &mut crate::Services, pool: sqlx::PgPool) {
    let store = Arc::new(postgres::PgPublicationStore::new(
        pool,
        services.authz.clone(),
    ));
    // The Postgres app store closes publications on a revoked approval in its own transaction
    // (T-199); it only needs the engine to apply the tuple deletions after the commit.
    services
        .apps
        .store()
        .set_publication_cleanup(None, services.authz.clone());
    services.publications = Arc::new(PublicationService::new(PublicationDeps {
        nodes: services.nodes.clone(),
        authz: services.authz.clone(),
        tenants: services.tenants.clone(),
        apps: services.apps.store().clone(),
        databases: services.databases.clone(),
        providers: services.providers.clone(),
        store,
    }));
}
