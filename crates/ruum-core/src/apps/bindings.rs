//! Bindings of web apps (card B-1; `docs/STEP3.md` "How an app runs" rules 5 and 6, design 9.4
//! and 9.10, decisions 0006-3 and 0006-5): the resolution of the targets at deploy time, the
//! deployer check, the rows of `app_bindings` and their tuples for the live and the preview
//! principals, and the end of bindings. Database bindings (card B-1d, after step 2 card D-5)
//! are in [`database`]: a masked branch per preview, an app role per binding, short-lived
//! credentials at start. API bindings (card B-3b with G-3) write
//! `app_api_scope:<target>/<api>/<scope>#consumer@app:<principal>`; calls go through the internal
//! gateway (`ruum-runtime-api`) or, for an external API, with a short-lived `app_binding` token
//! through the app gateway.
//!
//! # Resolution
//!
//! A binding's `node` is a path relative to the app node (`../garden.db`: `..` is the app's
//! folder), an absolute path in the tenant (`/Photos/Garden`) or `node:<uuid>`. It resolves in
//! the caller's tenant only, with the right of the deployer's user (the node store filters by
//! tenant; an agent's scope is applied by the deployer check below). `.` and empty segments are
//! skipped; `..` above the tenant root, more than [`MAX_PATH_SEGMENTS`] segments, a path longer
//! than [`MAX_REFERENCE_CHARS`], a malformed ID, a missing node, a node of another tenant, a node
//! in the trash, a link (a member link or a shortcut) and a node the deployer cannot see all
//! fail alike: `403 permission_denied`, hint `binding_not_allowed`, `error.details.binding` (the
//! same body for each, [`binding_not_allowed`]), the same answer as a deployer without the role.
//! A relative path needs a deployer who can see every folder above the app (the path is built
//! from their names); otherwise it fails alike too. A manifest has at most 30 bindings (the
//! schema), and a path resolves with one lookup per segment, so a deployment does at most 30 x
//! 32 lookups.
//!
//! # The deployer check (decision 0006-3)
//!
//! The deployer's right on the target is its user's role in the graph intersected with its
//! scope ([`intersect`] of the role and [`scope_cap`]: an agent's subtree, highest role and
//! expiry; no cap for a person). It must reach the binding's role, else the refusal above. The
//! rule "`edit` only on a database" ([`super::manifest::check_binding_roles`]) runs on the
//! resolved node type before the role check: a file or folder binding with `edit` is `422
//! validation_failed` with the pointer `/bindings/<name>/role`. An app never gets `manage` (the
//! schema has no such role).
//!
//! - A **node** binding (a file, a folder, any node that is not a database) gets
//!   `node:N#viewer@app:<principal>`: the principal is the app node ID for the live app and the
//!   deployment ID for a preview. A preview's node bindings are capped at `view`
//!   ([`preview_role`]).
//! - A **database** binding runs the deployer check on the live database (a database in the
//!   trash fails like a missing node; a branch as the target and a SQLite database are `422`
//!   with the pointer `/bindings/<name>/node`). A preview gets the binding's role on a masked
//!   branch of its own, the live principal a `node` row on the database; each row gets an app
//!   role on the data cluster ([`database`]). While the server's database bindings are off
//!   ([`super::install_database_bindings`] did not run) it is `409 conflict`, hint
//!   `bindings_not_ready` (fail closed).
//! - An **API** binding resolves the called app (a web app node, same rules; another node type
//!   is `422`, pointer `/bindings/<name>/node`), checks the API and each scope against the called
//!   app's live manifest (`422`, pointers `/bindings/<name>/api` and
//!   `/bindings/<name>/scopes/<i>`), then the grant (`app_api_scope#grant`: `manage` on the
//!   called app after the scope, or an active holder of the role the API names in `granted_by`;
//!   else `403 binding_not_allowed`). A preview's scopes are capped to the API's
//!   `preview_scopes` ([`preview_scopes`]; a wider request is capped, not refused: decision
//!   0006-5 "the stage `bindings` warns"). An `http` API binding then gets its row and its
//!   `app_api_scope` tuples (card B-3b); so does an `events` API binding while the switch of events
//!   is on ([`AppService::events_enabled`]), else it answers `409 bindings_not_ready` with the granted
//!   scopes in `error.details.scopes`. The entries of `events.subscribes` are checked with the
//!   bindings ([`AppService::check_subscriptions`]).
//!
//! `createAppDeployment` runs the check before its `202` ([`AppService::check_bindings`]); the
//! stage `bindings` runs it again with the same deployer, writes the rows and tuples of the
//! preview and fails closed when a target went to the trash meanwhile. A publish runs it again
//! with the publisher for the live principal (the targets the preview recorded). The live
//! grants that the release drops (their tuple no planned binding implies) end before the
//! release commits ([`AppService::revoke_unplanned_live`]); after it the new rows are written
//! and the rows whose tuple stays implied end ([`AppService::sync_live_bindings`]). A failure
//! after the commit can only leave a grant missing or a redundant row: a person's publish of
//! the live deployment compares the rows with the manifest (name, role, `on_behalf_of_user`,
//! no extra row) and syncs them, and the repair pass ends a live row that the live manifest
//! does not plan (Kimi run 13 B-1, finding 1).
//!
//! # The end of bindings
//!
//! A row ends (`revoked_at`, `revoke_reason`, `app.binding_revoked`, its tuple deleted when no
//! other active row of the principal implies it) when a published version drops it
//! (`dropped`, the publisher is the actor), a preview expires, is superseded or fails
//! (`preview_expired`), the app goes to the trash (`app_trashed`) or the target is gone
//! (`target_gone`); the platform's own ends have the app as actor (review R14). A restored app
//! keeps its bindings revoked: the restore hook runs as the platform, which does not hold the
//! deployer's right (an agent's scope, a role that may have changed); publishing the live
//! deployment again (a person) runs the deployer check and grants them anew. A purge deletes the
//! rows and their tuples, in batches of bounded transactions.
//!
//! The row is written before its tuple and revoked before its tuple goes; the Postgres store
//! does both in one transaction with the outbox. The repair pass ([`AppService::repair_bindings`],
//! run by the sweeper per tenant with a bound per round) visits the targets with an active row
//! each round, and a slow pass reads one page of the tenant's rows per round from a cursor of
//! its own and repairs a few targets of revoked rows that have no active row
//! ([`AppService::repair_revoked_targets`]), so an orphaned tuple there goes too while the
//! work of a round does not grow with the history. On each it reads every active row
//! (page by page), deletes a binding tuple whose row is revoked or missing, writes a missing
//! tuple of an active row, and ends the rows of ended previews, of gone targets, of apps in
//! the trash whose trash hook did not run (a pod of the previous release took the delivery;
//! the provider's state `suspended`, reason `trashed`, tells) and of a live principal that its
//! live manifest no longer plans.
//!
//! The repair of one target reads the active rows, then the tuples, then the rows again
//! ([`repair_updates`]): it deletes the binding tuples that the second read does not imply,
//! and writes again only the tuples that both reads imply. A revocation that commits between
//! the reads never gets its tuple back. One that commits after the second read deletes its
//! tuple after its commit; if that delete ran before the repair's write, a third read of the
//! rows after the write finds the row revoked and the repair takes its tuple back. A grant
//! that races the delete branch loses its tuple until the next round (fail closed).
//!
//! The repair deletes every `node#viewer|editor@app:*` tuple on a bound target that no active
//! row implies. Only this module writes such tuples today; a later card that writes them (R-3)
//! must write a row for each, or the repair removes it. On a database target the repair also
//! makes the app roles follow the active rows ([`database::DatabaseBindings::repair_target`]).
//!
//! Every end drops the app roles of its database rows before the rows end, and trashes the
//! preview branches that no active row uses any more ([`Ends`]). It also ends the event subscriptions
//! that stood on a live row, before the row ends and once more after it (card R-6b2,
//! [`super::events::subscriptions`]); each sync of the live rows ends with the sync of the
//! subscriptions.

use super::store::{
    BindingKind, BindingQuery, BindingRow, Environment, NewBinding, RevokeReason, RunFence,
};
use super::{AppService, NODE_TYPE};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::authz::{self, ObjectRef, Relationship, RelationshipUpdate, Role, Scope, SubjectRef};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, PrincipalId, TenantId};
use crate::nodes::{Node, NodeKind};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

pub mod database;
#[cfg(test)]
mod database_tests;
#[cfg(test)]
mod tests;

/// The most segments of a binding path.
pub const MAX_PATH_SEGMENTS: usize = 32;
/// The longest binding reference (`node_binding.node` of the schema).
pub const MAX_REFERENCE_CHARS: usize = 1000;
/// How many tenants one round of the repair pass looks at per page.
pub const REPAIR_TENANTS_PER_PAGE: u32 = 100;
/// How many bound targets of one tenant one round of the repair pass checks. Every tenant gets
/// the same bound in every round, so no tenant waits for another; a tenant with more targets
/// goes on from its cursor in the next round.
pub const REPAIR_TARGETS_PER_TENANT: u32 = 200;
/// How many targets whose rows are all revoked one round of the slow repair pass repairs per
/// tenant (it checks at most five times as many and reads one page of rows; it goes on from
/// its cursor in the next round).
pub const REPAIR_REVOKED_TARGETS_PER_TENANT: u32 = 10;
/// The rows one query reads.
const ROWS_PER_QUERY: u32 = 500;
/// How many pages of ended rows one call revokes (a bound per call; the next round goes on).
const PAGES_PER_CALL: usize = 20;
/// The rows one transaction of an app's purge deletes (Kimi run 13 B-1, finding 4).
const PURGE_ROWS_PER_CALL: u32 = 1000;

// ---------------------------------------------------------------------------- tuples

fn app_subject(principal: Uuid) -> SubjectRef {
    SubjectRef::object(ObjectRef::new("app", principal))
}

/// `app_api_scope:<target>/<api>/<scope_pipe>` (`schema.zed`: `.` becomes `|`, reversible
/// because neither API names nor scopes contain `|` or `/`; decision 0006 open question 22).
pub fn api_scope_object(target: NodeId, api: &str, scope: &str) -> ObjectRef {
    ObjectRef::new(
        "app_api_scope",
        format!("{target}/{api}/{}", scope.replace('.', "|")),
    )
}

/// `app_api_scope:<target>/<api>/<scope_pipe>#app@node:<target>`.
pub fn api_scope_app_tuple(target: NodeId, api: &str, scope: &str) -> Relationship {
    Relationship {
        object: api_scope_object(target, api, scope),
        relation: "app".into(),
        subject: SubjectRef::object(ObjectRef::node(target)),
    }
}

/// `app_api_scope:<target>/<api>/<scope_pipe>#consumer@app:<principal>`.
pub fn api_scope_consumer_tuple(
    target: NodeId,
    api: &str,
    scope: &str,
    principal: Uuid,
) -> Relationship {
    Relationship {
        object: api_scope_object(target, api, scope),
        relation: "consumer".into(),
        subject: app_subject(principal),
    }
}

/// The internal gateway URL for an API binding (`http://<binding>.<api>.ruum.internal`), with
/// each name as its DNS label ([`dns_label`]). Never carries a secret (design 9.10, decision
/// 0006-10).
pub fn api_binding_address(binding_name: &str, api: &str) -> String {
    format!(
        "http://{}.{}.ruum.internal",
        dns_label(binding_name),
        dns_label(api)
    )
}

/// The DNS label of a binding or API name: `_` becomes `-`. Names never hold `-`
/// (`^[a-z][a-z0-9_]{0,31}$`), so the map is one to one, and the label is a valid host name
/// label: Kubernetes takes only DNS-1123 names in `hostAliases` (Kimi re-check of B-3b).
pub fn dns_label(name: &str) -> String {
    name.replace('_', "-")
}

/// The tuple a node/database binding row implies: `node:<target>#viewer|editor@app:<principal>`;
/// `None` for an API binding (which may imply multiple `app_api_scope` tuples: see
/// [`binding_tuples`] and [`binding_consumer_tuples`]).
pub fn binding_tuple(b: &BindingRow) -> Option<Relationship> {
    match b.kind {
        BindingKind::Api => None,
        BindingKind::Node | BindingKind::DatabaseBranch => {
            let role = b.role?;
            Some(Relationship {
                object: ObjectRef::node(b.target_node_id),
                relation: role.relation().to_string(),
                subject: app_subject(b.principal_id),
            })
        }
    }
}

/// Every tuple written when a binding row is granted:
/// - Node / database branch: `node:<target>#viewer|editor@app:<principal>`.
/// - API binding (card B-3b): for each scope, `app_api_scope:<target>/<api>/<scope|>#app@node:<target>`
///   and `app_api_scope:<target>/<api>/<scope|>#consumer@app:<principal>`.
pub fn binding_tuples(b: &BindingRow) -> Vec<Relationship> {
    match b.kind {
        BindingKind::Node | BindingKind::DatabaseBranch => binding_tuple(b).into_iter().collect(),
        BindingKind::Api => {
            let Some(api) = b.api.as_deref() else {
                return Vec::new();
            };
            let mut out = Vec::with_capacity(b.scopes.len() * 2);
            for scope in &b.scopes {
                out.push(api_scope_app_tuple(b.target_node_id, api, scope));
                out.push(api_scope_consumer_tuple(
                    b.target_node_id,
                    api,
                    scope,
                    b.principal_id,
                ));
            }
            out
        }
    }
}

/// The principal-owned tuples of a binding row (the ones deleted when the row is revoked or
/// dropped, once no other active row of the same principal implies them):
/// - Node / database branch: `node:<target>#viewer|editor@app:<principal>`.
/// - API binding: `app_api_scope:<target>/<api>/<scope|>#consumer@app:<principal>` (never the
///   shared `#app@node:<target>` tuple).
pub fn binding_consumer_tuples(b: &BindingRow) -> Vec<Relationship> {
    match b.kind {
        BindingKind::Node | BindingKind::DatabaseBranch => binding_tuple(b).into_iter().collect(),
        BindingKind::Api => {
            let Some(api) = b.api.as_deref() else {
                return Vec::new();
            };
            b.scopes
                .iter()
                .map(|scope| api_scope_consumer_tuple(b.target_node_id, api, scope, b.principal_id))
                .collect()
        }
    }
}

/// `app:<principal>#tenant@tenant:<tenant>` and `app:<principal>#app_node@node:<app>`
/// (`schema.zed`, step 3 notes).
pub fn principal_tuples(tenant: TenantId, app: NodeId, principal: Uuid) -> Vec<Relationship> {
    let object = ObjectRef::new("app", principal);
    vec![
        Relationship {
            object: object.clone(),
            relation: "tenant".into(),
            subject: SubjectRef::object(ObjectRef::tenant(tenant)),
        },
        Relationship {
            object,
            relation: "app_node".into(),
            subject: SubjectRef::object(ObjectRef::node(app)),
        },
    ]
}

/// The plain environment variables of the granted bindings (`RUUM_BINDING_<NAME>`, the manifest
/// text of `bindings`): for a file or folder, the node ID for the runtime API; for an API binding
/// (card B-3b), its internal gateway address `http://<binding>.<api>.ruum.internal` (never a
/// secret). Database bindings get their short-lived URLs in [`database`].
pub fn binding_env(rows: &[BindingRow]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = rows
        .iter()
        .filter(|b| b.is_active())
        .filter_map(|b| match b.kind {
            BindingKind::Node => Some((
                format!("RUUM_BINDING_{}", b.name.to_ascii_uppercase()),
                b.target_node_id.to_string(),
            )),
            BindingKind::Api => b.api.as_deref().map(|api| {
                (
                    format!("RUUM_BINDING_{}", b.name.to_ascii_uppercase()),
                    api_binding_address(&b.name, api),
                )
            }),
            BindingKind::DatabaseBranch => None,
        })
        .collect();
    env.sort();
    env.dedup_by(|a, b| a.0 == b.0);
    env
}

// ---------------------------------------------------------------------------- rules

/// What a resolved binding gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedKind {
    /// A role on a node that is not a database.
    Node,
    /// A role on a database (card B-1d).
    Database,
    /// Scopes of another app's API (card B-3).
    Api,
}

/// A binding whose target is resolved and whose deployer check passed.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub name: String,
    pub kind: ResolvedKind,
    pub target: NodeId,
    /// The role the principal gets (after the preview cap); `None` for an API binding.
    pub role: Option<Role>,
    pub api: Option<String>,
    /// The scopes the principal gets (after the preview cap).
    pub scopes: Vec<String>,
    pub on_behalf_of_user: bool,
    /// The binding cannot be given now: an `events` API binding while the switch of events is off, a
    /// database binding while the database bindings are off ([`refuse_not_ready`]).
    pub pending: bool,
}

fn same_scopes(a: &[String], b: &[String]) -> bool {
    let sa: std::collections::BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let sb: std::collections::BTreeSet<&str> = b.iter().map(String::as_str).collect();
    sa == sb
}

impl Resolved {
    /// The same grant as the row `b` (the row of the same principal stays at a publish). A
    /// live database binding is a `node` row on the database (card B-1d); an API binding is an
    /// `api` row with the same target, API, scopes and `delegate` flag (card B-3b).
    fn same_as(&self, b: &BindingRow) -> bool {
        if self.pending {
            return false;
        }
        match self.kind {
            ResolvedKind::Node | ResolvedKind::Database => {
                b.kind == BindingKind::Node
                    && b.name == self.name
                    && b.target_node_id == self.target
                    && b.role == self.role
                    && b.on_behalf_of_user == self.on_behalf_of_user
            }
            ResolvedKind::Api => {
                b.kind == BindingKind::Api
                    && b.name == self.name
                    && b.target_node_id == self.target
                    && b.api == self.api
                    && same_scopes(&b.scopes, &self.scopes)
                    && b.on_behalf_of_user == self.on_behalf_of_user
            }
        }
    }

    /// Whether this resolved binding grants active rows and tuples (node, database, or HTTP API).
    pub fn grants_active(&self) -> bool {
        !self.pending
    }

    /// A node or a database binding: a role on its target, a row of the principal.
    pub fn grants_role(&self) -> bool {
        matches!(self.kind, ResolvedKind::Node | ResolvedKind::Database) && !self.pending
    }

    /// The principal-owned SpiceDB tuples implied for `principal` by this planned binding.
    fn consumer_tuples(&self, principal: Uuid) -> Vec<Relationship> {
        if self.pending {
            return Vec::new();
        }
        match self.kind {
            ResolvedKind::Node | ResolvedKind::Database => self
                .role
                .map(|role| Relationship {
                    object: ObjectRef::node(self.target),
                    relation: role.relation().to_string(),
                    subject: app_subject(principal),
                })
                .into_iter()
                .collect(),
            ResolvedKind::Api => {
                let Some(api) = self.api.as_deref() else {
                    return Vec::new();
                };
                self.scopes
                    .iter()
                    .map(|scope| api_scope_consumer_tuple(self.target, api, scope, principal))
                    .collect()
            }
        }
    }
}

/// The highest role a scope leaves on a node: no cap without a scope; none when the scope
/// expired or the node is outside its subtree; else its `max_role`.
pub fn scope_cap(
    scope: Option<&Scope>,
    in_subtree: bool,
    now: time::OffsetDateTime,
) -> Option<Role> {
    match scope {
        None => Some(Role::Manage),
        Some(s) if s.expires_at.is_some_and(|t| t <= now) || !in_subtree => None,
        Some(s) => Some(s.max_role),
    }
}

/// The deployer's right: its user's role intersected with the scope's cap (decision 0006-3).
pub fn intersect(user: Option<Role>, cap: Option<Role>) -> Option<Role> {
    Some(user?.min(cap?))
}

/// A preview's node bindings are capped at `view` (decision 0006-5).
pub fn preview_role(role: Role) -> Role {
    role.min(Role::View)
}

/// A preview's API binding gets only the scopes that the called API lists in
/// `preview_scopes` (none without the list; decision 0006-5).
pub fn preview_scopes(requested: &[String], preview: Option<&Vec<Value>>) -> Vec<String> {
    let allowed: Vec<&str> = preview
        .map(|p| p.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    requested
        .iter()
        .filter(|s| allowed.contains(&s.as_str()))
        .cloned()
        .collect()
}

/// A binding reference of the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeRef {
    /// `node:<uuid>`.
    Id(NodeId),
    /// An absolute path, normalized (no `.`, `..` or empty segments).
    Absolute(Vec<String>),
    /// A path relative to the app node, as written (segments split at `/`).
    Relative(Vec<String>),
}

/// Applies the segments of `rel` to `base` (`.` and empty segments skipped, `..` one up);
/// `None` above the root or beyond [`MAX_PATH_SEGMENTS`].
pub fn normalize(mut base: Vec<String>, rel: &[String]) -> Option<Vec<String>> {
    for s in rel {
        match s.as_str() {
            "" | "." => {}
            ".." => {
                base.pop()?;
            }
            name => base.push(name.to_string()),
        }
        if base.len() > MAX_PATH_SEGMENTS {
            return None;
        }
    }
    Some(base)
}

/// Reads a binding reference; `None` when it is malformed or too long.
pub fn parse_node_ref(s: &str) -> Option<NodeRef> {
    if s.is_empty() || s.chars().count() > MAX_REFERENCE_CHARS {
        return None;
    }
    if let Some(id) = s.strip_prefix("node:") {
        // The canonical hyphenated form only.
        let u = Uuid::parse_str(id).ok()?;
        return (u.hyphenated().to_string() == id.to_ascii_lowercase())
            .then_some(NodeRef::Id(NodeId(u)));
    }
    let segs: Vec<String> = s.split('/').map(str::to_string).collect();
    if segs.len() > MAX_PATH_SEGMENTS + 1 {
        return None;
    }
    if s.starts_with('/') {
        normalize(Vec::new(), &segs).map(NodeRef::Absolute)
    } else {
        Some(NodeRef::Relative(segs))
    }
}

/// `403 permission_denied`, hint `binding_not_allowed`: the same body for a deployer without
/// the role and for every target that does not resolve (see the module docs).
pub fn binding_not_allowed(name: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "the deployer must hold this binding's role on its target (an agent: within its \
             scope); the target is not found, or the deployer lacks that role",
        )
        .with_hint("binding_not_allowed")
        .with_details(json!({ "binding": name })),
    )
}

/// The refusal of a binding to an API of another app at an automatic rollback. Its message goes into
/// an issue that people without a right on the other app can read: one text for every reason, and it
/// names neither the binding nor the other app.
fn api_binding_not_kept(name: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "the older version has a binding to another app that cannot be given again now. Either \
             the live version does not have this binding, or the other app does not offer it any \
             more, or the person who gave it may not give it any more. A person who may give it can \
             go back by hand",
        )
        .with_hint("binding_not_allowed")
        .with_details(json!({ "binding": name })),
    )
}

/// `422 validation_failed` of one binding, with its pointer.
fn binding_invalid(name: &str, pointer: String, code: &str, message: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            format!("app.yaml is not valid: {message}"),
        )
        .with_hint(pointer.clone())
        .with_details(json!({
            "stage": "bindings",
            "pointer": pointer,
            "binding": name,
            "code": code,
        })),
    )
}

/// A JSON pointer token (RFC 6901).
pub(crate) fn token(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

/// `409 conflict`, hint `bindings_not_ready`, for the first pending binding: `events` API
/// bindings wait for the switch of events, database bindings for a server whose database bindings
/// are on (card B-1d; fail closed). Node bindings pass.
pub fn refuse_not_ready(resolved: &[Resolved]) -> Result<()> {
    for r in resolved {
        if !r.pending {
            continue;
        }
        let (what, mut details) = match r.kind {
            ResolvedKind::Node => continue,
            ResolvedKind::Database => (
                "database bindings are not available yet; deploy without them for now",
                json!({}),
            ),
            ResolvedKind::Api => (
                "API bindings are not available yet; deploy without them for now",
                json!({ "scopes": r.scopes, "api": r.api }),
            ),
        };
        details["binding"] = json!(r.name);
        details["pointer"] = json!(format!("/bindings/{}", token(&r.name)));
        return Err(Error::Api(
            ApiError::new(ErrorCode::Conflict, what)
                .with_hint("bindings_not_ready")
                .with_details(details),
        ));
    }
    Ok(())
}

/// The context of the platform's own actions on an app: the app is the actor (review R14).
pub fn app_ctx(tenant: TenantId, app: NodeId) -> Context {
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

/// What a live manifest plans for one binding (without target resolution).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BindingShape {
    Node {
        role: Option<Role>,
        obo: bool,
    },
    Api {
        api: String,
        scopes: std::collections::BTreeSet<String>,
        delegate: bool,
    },
}

/// The shape of each binding of a live manifest, by name.
pub(crate) type Shapes = BTreeMap<String, BindingShape>;

/// What a live manifest gives each binding, by name: the shape that an active row of the live
/// principal must have. The target is not here: it needs the deployer's right to resolve.
pub(crate) fn live_shapes(m: &Value) -> Shapes {
    m.get("bindings")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(name, b)| {
                    if let Some(api) = b.get("api").and_then(Value::as_str) {
                        let scopes: std::collections::BTreeSet<String> = b
                            .get("scopes")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let delegate = b.get("delegate").and_then(Value::as_bool).unwrap_or(false);
                        (
                            name.clone(),
                            BindingShape::Api {
                                api: api.to_string(),
                                scopes,
                                delegate,
                            },
                        )
                    } else {
                        let role = match b.get("role").and_then(Value::as_str) {
                            Some("view") => Some(Role::View),
                            Some("edit") => Some(Role::Edit),
                            _ => None,
                        };
                        let obo = b
                            .get("on_behalf_of_user")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        (name.clone(), BindingShape::Node { role, obo })
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether an active row of the live principal is one that `shapes` (of the live manifest)
/// still plans.
pub(crate) fn planned_by(shapes: &Shapes, b: &BindingRow) -> bool {
    match shapes.get(&b.name) {
        Some(BindingShape::Node { role, obo }) => {
            b.kind == BindingKind::Node && b.role == *role && b.on_behalf_of_user == *obo
        }
        Some(BindingShape::Api {
            api,
            scopes,
            delegate,
        }) => {
            let row_scopes: std::collections::BTreeSet<&str> =
                b.scopes.iter().map(String::as_str).collect();
            let want_scopes: std::collections::BTreeSet<&str> =
                scopes.iter().map(String::as_str).collect();
            b.kind == BindingKind::Api
                && b.api.as_deref() == Some(api.as_str())
                && row_scopes == want_scopes
                && b.on_behalf_of_user == *delegate
        }
        None => false,
    }
}

/// Whether a manifest has bindings.
pub fn has_bindings(m: &Value) -> bool {
    m.get("bindings")
        .and_then(Value::as_object)
        .is_some_and(|o| !o.is_empty())
}

/// A row as an `AppBinding` of the contract (`name`, `kind`, `target_node_id`, `role`, `api`,
/// `scopes`, `granted_by`). `target_name` is left out: it is optional, and the caller may not
/// see the target.
pub fn app_binding_json(b: &BindingRow) -> Value {
    json!({
        "name": b.name,
        "kind": b.kind.as_str(),
        "target_node_id": b.target_node_id,
        "role": b.role,
        "api": b.api,
        "scopes": b.scopes,
        "granted_by": b.granted_by,
    })
}

// ---------------------------------------------------------------------------- the service

/// What one page of the binding repair did: the fixes, the cursor of the next page, and the first
/// error. A target that fails does not stop the others.
struct RepairPage<C> {
    fixed: usize,
    next: Option<C>,
    failed: Option<Error>,
}

impl<C> RepairPage<C> {
    fn new() -> Self {
        RepairPage {
            fixed: 0,
            next: None,
            failed: None,
        }
    }

    fn add(&mut self, one: Result<usize>) {
        match one {
            Ok(n) => self.fixed += n,
            Err(e) => {
                self.failed.get_or_insert(e);
            }
        }
    }

    /// The fixes and the cursor, or the first error.
    fn all(self) -> Result<(usize, Option<C>)> {
        match self.failed {
            Some(e) => Err(e),
            None => Ok((self.fixed, self.next)),
        }
    }
}

impl AppService {
    /// The deployer's right on `node` ([`intersect`] of its user's graph role and
    /// [`scope_cap`]).
    async fn deployer_role(&self, ctx: &Context, node: NodeId) -> Result<Option<Role>> {
        let d = self.deps();
        let user = authz::graph_role(&*d.authz, &authz::subject_of(ctx), node).await?;
        let in_subtree = match ctx.scope.as_ref().and_then(|s| s.subtree) {
            Some(_) => authz::in_scope_subtree(&*d.nodes, ctx, node).await?,
            None => true,
        };
        Ok(intersect(
            user,
            scope_cap(ctx.scope.as_ref(), in_subtree, crate::now()),
        ))
    }

    /// The path of the app node as names from the tenant root, when the deployer's user sees
    /// every folder above it (else `None`).
    async fn app_path(&self, user_ctx: &Context, app: NodeId) -> Result<Option<Vec<String>>> {
        let nodes = &self.deps().nodes;
        let above = nodes.ancestors(user_ctx, app).await?;
        let path = match nodes.path_of(user_ctx, app).await {
            Ok(p) => p,
            Err(Error::Api(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let segs: Vec<String> = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        // The display path leaves out the folders the caller cannot see.
        Ok((segs.len() == above.len()).then_some(segs))
    }

    /// The node a reference names, as the deployer's user sees it; `None` for every reference
    /// that does not resolve (see the module docs).
    pub(crate) async fn resolve_target(
        &self,
        user_ctx: &Context,
        app: NodeId,
        reference: &str,
        known: Option<NodeId>,
    ) -> Result<Option<Node>> {
        let nodes = &self.deps().nodes;
        let by_path = |segs: Vec<String>| async move {
            nodes
                .get_by_path(user_ctx, &format!("/{}", segs.join("/")))
                .await
        };
        let found = match known {
            Some(id) => nodes.get(user_ctx, id).await,
            None => match parse_node_ref(reference) {
                None => return Ok(None),
                Some(NodeRef::Id(id)) => nodes.get(user_ctx, id).await,
                Some(NodeRef::Absolute(segs)) => by_path(segs).await,
                Some(NodeRef::Relative(rel)) => {
                    let Some(base) = self.app_path(user_ctx, app).await? else {
                        return Ok(None);
                    };
                    match normalize(base, &rel) {
                        Some(segs) => by_path(segs).await,
                        None => return Ok(None),
                    }
                }
            },
        };
        match found {
            Ok(n) if n.trashed_at.is_none() && n.kind != NodeKind::Link => Ok(Some(n)),
            Ok(_) | Err(Error::Api(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The parsed manifest of the live deployment of `app`, if it has one.
    pub(crate) async fn live_manifest_of(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Option<Value>> {
        let store = &self.deps().store;
        let Some(row) = store.get_app(tenant, app).await? else {
            return Ok(None);
        };
        match row.live_deployment_id {
            Some(live) => Ok(store
                .get_deployment(tenant, app, live)
                .await?
                .and_then(|d| d.manifest)),
            None => Ok(None),
        }
    }

    /// Whether an API of this protocol can be bound: `events` only with the switch of events.
    fn serves_protocol(&self, protocol: &str) -> bool {
        protocol == "http" || (protocol == "events" && self.events_enabled())
    }

    /// Resolves every binding of `manifest` and runs the deployer check and the role rules of
    /// the module docs for the principal of `env`, in the order of the binding names; the
    /// first refusal is the answer. `known` gives targets recorded before (the preview's rows
    /// at a publish); the other bindings resolve from the manifest. Database and API bindings
    /// come back too: [`refuse_not_ready`] refuses them.
    pub(crate) async fn check_bindings(
        &self,
        ctx: &Context,
        app: NodeId,
        manifest: &Value,
        env: Environment,
        known: &BTreeMap<String, NodeId>,
    ) -> Result<Vec<Resolved>> {
        let Some(map) = manifest.get("bindings").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        if map.len() > 30 {
            return Err(binding_invalid(
                "",
                "/bindings".into(),
                "too_many_bindings",
                "an app has at most 30 bindings",
            ));
        }
        // Resolution with the user's right; the scope comes in with the deployer check.
        let user_ctx = Context {
            scope: None,
            ..ctx.clone()
        };
        let mut names: Vec<&String> = map.keys().collect();
        names.sort();
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let b = &map[name.as_str()];
            out.push(
                self.check_one(ctx, &user_ctx, app, name, b, env, known.get(name).copied())
                    .await?,
            );
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn check_one(
        &self,
        ctx: &Context,
        user_ctx: &Context,
        app: NodeId,
        name: &str,
        b: &Value,
        env: Environment,
        known: Option<NodeId>,
    ) -> Result<Resolved> {
        let reference = b.get("node").and_then(Value::as_str).unwrap_or_default();
        let Some(node) = self.resolve_target(user_ctx, app, reference, known).await? else {
            return Err(binding_not_allowed(name));
        };
        let deployer = self.deployer_role(ctx, node.id).await?;
        if deployer.is_none() {
            return Err(binding_not_allowed(name));
        }
        if let Some(api) = b.get("api").and_then(Value::as_str) {
            return self
                .check_api(ctx, name, b, api, &node, deployer, env)
                .await;
        }
        let role = match b.get("role").and_then(Value::as_str) {
            Some("view") => Role::View,
            Some("edit") => Role::Edit,
            _ => {
                return Err(binding_invalid(
                    name,
                    format!("/bindings/{}/role", token(name)),
                    "role_unknown",
                    "a binding's role is view or edit",
                ));
            }
        };
        let node_type = typed_type(&node);
        // `edit` only on a database: the rule of the manifest with the resolved type.
        let one = json!({ "bindings": { name: b } });
        let problems = super::manifest::check_binding_roles(&one, |_| node_type.clone());
        if let Some(p) = problems.first() {
            return Err(binding_invalid(
                name,
                p.pointer.clone(),
                &p.code,
                &p.message,
            ));
        }
        // The deployer holds the binding's role (decision 0006-3).
        if deployer < Some(role) {
            return Err(binding_not_allowed(name));
        }
        let kind = if node_type.as_deref() == Some("database") {
            ResolvedKind::Database
        } else {
            ResolvedKind::Node
        };
        // A database binding (card B-1d): the live database of the tenant, a postgres one.
        let pending = match (kind, self.db()) {
            (ResolvedKind::Database, Some(db)) => {
                db.check_target(ctx.tenant, name, node.id).await?;
                false
            }
            (ResolvedKind::Database, None) => true,
            _ => false,
        };
        // A preview's node bindings are capped at `view`; a preview's database binding keeps
        // its role, on a masked branch of its own.
        let granted = match (env, kind) {
            (Environment::Preview, ResolvedKind::Node) => preview_role(role),
            _ => role,
        };
        Ok(Resolved {
            name: name.to_string(),
            kind,
            target: node.id,
            role: Some(granted),
            api: None,
            scopes: Vec::new(),
            on_behalf_of_user: b
                .get("on_behalf_of_user")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            pending,
        })
    }

    /// Whether `ctx` may grant scopes on `target`'s API `api` (with its manifest spec `spec` and
    /// precomputed `deployer` role on `target`): `manage` on `target` (after any agent scope), or
    /// an active holder of the role that `spec.granted_by` names (for an agent, only while its
    /// scope covers `target` and allows `manage`, so a narrower agent scope cannot escalate via
    /// its user's app role; decision 0006-3).
    pub(crate) async fn can_grant_api_spec(
        &self,
        ctx: &Context,
        target: NodeId,
        spec: &Value,
        deployer: Option<Role>,
    ) -> Result<bool> {
        if deployer >= Some(Role::Manage) {
            return Ok(true);
        }
        // An agent whose scope cannot reach `Manage` on `target` cannot grant API scopes via its
        // user's `granted_by` role (decision 0006-3: user right intersected with agent scope).
        if ctx
            .scope
            .as_ref()
            .is_some_and(|s| s.max_role < Role::Manage)
        {
            return Ok(false);
        }
        if deployer.is_none() {
            return Ok(false);
        }
        match spec.get("granted_by").and_then(Value::as_str) {
            Some(role) => {
                self.deps()
                    .authz
                    .check(
                        &authz::subject_of(ctx),
                        "has",
                        &super::roles::role_object(target, role),
                        None,
                    )
                    .await
            }
            None => Ok(false),
        }
    }

    /// Checks whether a human approver (`decideAppApproval`) may grant an API binding on `target`
    /// for `api`.
    pub(crate) async fn can_approve_api_binding(
        &self,
        ctx: &Context,
        target: NodeId,
        api: &str,
    ) -> Result<bool> {
        let deployer = self.deployer_role(ctx, target).await?;
        let Some(live) = self.live_manifest_of(ctx.tenant, target).await? else {
            return Ok(false);
        };
        let Some(spec) = live.pointer(&format!("/apis/{}", token(api))) else {
            return Ok(false);
        };
        self.can_grant_api_spec(ctx, target, spec, deployer).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn check_api(
        &self,
        ctx: &Context,
        name: &str,
        b: &Value,
        api: &str,
        node: &Node,
        deployer: Option<Role>,
        env: Environment,
    ) -> Result<Resolved> {
        let t = token(name);
        // The binding's address names the binding and the API as DNS labels (`dns_label`: `-`
        // for `_`); a name that ends in `_` has none, so the sandbox could not resolve it (Kimi
        // re-checks of B-3b). API bindings are new with B-3b, so no earlier manifest binds such
        // a name.
        for (n, pointer) in [
            (name, format!("/bindings/{t}")),
            (api, format!("/bindings/{t}/api")),
        ] {
            if n.ends_with('_') {
                return Err(binding_invalid(
                    name,
                    pointer,
                    "name_not_dns",
                    "an API binding's name and its API's name cannot end in _ (the binding's \
                     address is a DNS name)",
                ));
            }
        }
        if typed_type(node).as_deref() != Some(NODE_TYPE) {
            return Err(binding_invalid(
                name,
                format!("/bindings/{t}/node"),
                "not_an_app",
                "the target of an API binding is a web app",
            ));
        }
        let live = self.live_manifest_of(ctx.tenant, node.id).await?;
        let Some(spec) = live
            .as_ref()
            .and_then(|m| m.pointer(&format!("/apis/{}", token(api))))
        else {
            return Err(binding_invalid(
                name,
                format!("/bindings/{t}/api"),
                "api_unknown",
                "the called app's live version has no API of this name",
            ));
        };
        let offered: Vec<&str> = spec
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let requested: Vec<String> = b
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        for (i, s) in requested.iter().enumerate() {
            if !offered.contains(&s.as_str()) {
                return Err(binding_invalid(
                    name,
                    format!("/bindings/{t}/scopes/{i}"),
                    "scope_unknown",
                    "the called API has no scope of this name",
                ));
            }
        }
        // `app_api_scope#grant`: `manage` on the called app (after the scope), or an active
        // holder of the role that the API names in `granted_by`.
        if !self
            .can_grant_api_spec(ctx, node.id, spec, deployer)
            .await?
        {
            return Err(binding_not_allowed(name));
        }
        let scopes = match env {
            Environment::Preview => preview_scopes(
                &requested,
                spec.get("preview_scopes").and_then(Value::as_array),
            ),
            Environment::Live => requested,
        };
        // HTTP API bindings (internal and external) are built in card B-3b + G-3; bindings to event
        // APIs wait for the switch of events (`pending: true` -> `409 bindings_not_ready`).
        let protocol = spec
            .get("protocol")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let delegate = b.get("delegate").and_then(Value::as_bool).unwrap_or(false);
        Ok(Resolved {
            name: name.to_string(),
            kind: ResolvedKind::Api,
            target: node.id,
            role: None,
            api: Some(api.to_string()),
            scopes,
            on_behalf_of_user: delegate,
            pending: !self.serves_protocol(protocol),
        })
    }

    /// Writes the rows and tuples of a preview's node and API bindings: the principal is the
    /// deployment (a preview's tuples are its own).
    async fn grant_preview(
        &self,
        ctx: &Context,
        app: NodeId,
        deployment: Uuid,
        resolved: &[Resolved],
    ) -> Result<Vec<BindingRow>> {
        let rows: Vec<NewBinding> = resolved
            .iter()
            .filter(|r| matches!(r.kind, ResolvedKind::Node | ResolvedKind::Api) && !r.pending)
            .map(|r| NewBinding {
                id: Uuid::now_v7(),
                app_node_id: app,
                deployment_id: deployment,
                principal_id: deployment,
                name: r.name.clone(),
                kind: match r.kind {
                    ResolvedKind::Api => BindingKind::Api,
                    _ => BindingKind::Node,
                },
                target_node_id: r.target,
                role: r.role,
                api: r.api.clone(),
                scopes: r.scopes.clone(),
                on_behalf_of_user: r.on_behalf_of_user,
            })
            .collect();
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        self.deps()
            .store
            .grant_bindings(ctx, &*self.deps().authz, rows)
            .await
    }

    /// The stage `bindings` of a preview: the check again (the same deployer), the rows and
    /// tuples, and a fail-closed end when a target went to the trash meanwhile (what was
    /// written is revoked).
    pub(crate) async fn bindings_stage(
        &self,
        ctx: &Context,
        app: NodeId,
        deployment: Uuid,
        manifest: &Value,
    ) -> Result<Vec<BindingRow>> {
        let resolved = self
            .check_bindings(ctx, app, manifest, Environment::Preview, &BTreeMap::new())
            .await?;
        refuse_not_ready(&resolved)?;
        self.check_subscriptions(ctx.tenant, app, manifest, &resolved)
            .await?;
        let mut granted = self.grant_preview(ctx, app, deployment, &resolved).await?;
        // The database bindings (card B-1d): a masked branch each, its row and its role. A
        // failure ends what was written (the role before the row, an unused branch trashed).
        if let Some(db) = self.db()
            && resolved.iter().any(|r| r.kind == ResolvedKind::Database)
        {
            let draft = self
                .deps()
                .store
                .get_deployment(ctx.tenant, app, deployment)
                .await?
                .and_then(|d| d.draft);
            for r in resolved.iter().filter(|r| r.kind == ResolvedKind::Database) {
                match self
                    .grant_preview_database(ctx, &db, app, deployment, draft.as_deref(), r)
                    .await
                {
                    Ok(row) => granted.push(row),
                    Err(e) => {
                        // The row of this binding, if it was written, ends with the others.
                        // The answer stays `e`: a failure of this clean-up is logged, and the
                        // end of the run (`end_preview_bindings`) and the repair finish it.
                        let clean = async {
                            let mine = self.preview_rows(ctx.tenant, deployment).await?;
                            self.ends()
                                .revoke(
                                    &app_ctx(ctx.tenant, app),
                                    &mine,
                                    RevokeReason::PreviewExpired,
                                )
                                .await
                        }
                        .await;
                        if let Err(c) = clean {
                            tracing::warn!(tenant = %ctx.tenant, %app, %deployment, error = %c,
                                "could not end the rows of a failed stage `bindings`; \
                                 the end of the run and the repair will");
                        }
                        return Err(e);
                    }
                }
            }
        }
        let user_ctx = Context {
            scope: None,
            ..ctx.clone()
        };
        for b in &granted {
            let live = self
                .resolve_target(&user_ctx, app, "", Some(b.target_node_id))
                .await?;
            if live.is_none() {
                self.ends()
                    .revoke(
                        &app_ctx(ctx.tenant, app),
                        &granted,
                        RevokeReason::PreviewExpired,
                    )
                    .await?;
                return Err(binding_not_allowed(&b.name));
            }
        }
        Ok(granted)
    }

    /// [`Self::check_publish_bindings`] for the repair of a release that stopped, on the nodes that
    /// its record names. `None` when it does not name one for every binding: nothing is
    /// looked up by its path again, since another node could have that path now.
    pub(crate) async fn check_recorded_bindings(
        &self,
        ctx: &Context,
        app: NodeId,
        manifest: &Value,
        targets: &BTreeMap<String, NodeId>,
    ) -> Result<Option<Vec<Resolved>>> {
        let names = manifest.get("bindings").and_then(Value::as_object);
        if names.is_some_and(|m| m.keys().any(|name| !targets.contains_key(name))) {
            return Ok(None);
        }
        self.check_bindings(ctx, app, manifest, Environment::Live, targets)
            .await
            .map(Some)
    }

    /// The nodes of the live bindings that `app` has now, by name.
    pub(crate) async fn live_targets(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<BTreeMap<String, NodeId>> {
        let rows = self.active_live_rows(tenant, app).await?;
        Ok(rows
            .into_iter()
            .map(|b| (b.name, b.target_node_id))
            .collect())
    }

    /// The databases that `app` is bound to live now, sorted, each one once.
    pub(crate) async fn live_databases(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Vec<NodeId>> {
        let mut found = std::collections::BTreeSet::new();
        for b in self.active_live_rows(tenant, app).await? {
            if let Some(db) = self.db()
                && db.is_database_row(&b).await?
            {
                found.insert(b.target_node_id);
            }
        }
        Ok(found.into_iter().collect())
    }

    /// Whether `app` had exactly the binding `planned` (its name too: two bindings can swap their
    /// databases) while the release of `to` was live. The release that a row names decides, never
    /// a time: releases and rows take their times from different clocks (Kimi review of W-3d,
    /// round 4). Either the target made the row, or the row is active since a release before the
    /// target. A binding that came from an older release, ended after the target and came back is
    /// not proven: the safe side.
    pub(super) async fn was_bound_live(
        &self,
        tenant: TenantId,
        app: NodeId,
        planned: &Resolved,
        to: &super::rollback::RollbackTarget,
    ) -> Result<bool> {
        let rows = self
            .deps()
            .store
            .list_bindings(
                tenant,
                &BindingQuery {
                    app: Some(app),
                    principal: Some(app.0),
                    target: Some(planned.target),
                    limit: ROWS_PER_QUERY,
                    ..Default::default()
                },
            )
            .await?;
        Ok(rows.iter().any(|b| {
            planned.same_as(b)
                && (b.deployment_id == to.deployment.id
                    || (b.revoked_at.is_none() && !to.is_before(b.deployment_id)))
        }))
    }

    /// The bindings of a publish: the check with the publisher for the live principal, on the
    /// targets that `dep` recorded (the others resolve from the manifest). The caller refuses
    /// database and API bindings ([`refuse_not_ready`]) where they would go live.
    pub(crate) async fn check_publish_bindings(
        &self,
        ctx: &Context,
        app: NodeId,
        dep: Uuid,
        manifest: &Value,
    ) -> Result<Vec<Resolved>> {
        if !has_bindings(manifest) {
            return Ok(Vec::new());
        }
        let rows = self
            .deps()
            .store
            .list_bindings(
                ctx.tenant,
                &BindingQuery {
                    app: Some(app),
                    deployment: Some(dep),
                    limit: ROWS_PER_QUERY,
                    ..Default::default()
                },
            )
            .await?;
        // A preview's database binding recorded its branch: the live principal binds the
        // branch's source, the live database (card B-1d).
        let sources = self.branch_sources(ctx.tenant, &rows).await?;
        let known: BTreeMap<String, NodeId> = rows
            .into_iter()
            .filter(|b| matches!(b.kind, BindingKind::Node | BindingKind::Api))
            .map(|b| (b.name, b.target_node_id))
            .chain(sources)
            .collect();
        self.check_bindings(ctx, app, manifest, Environment::Live, &known)
            .await
    }

    /// The live bindings of `prev_manifest` for an automatic rollback (card W-3c). The app is
    /// the actor and has no right to grant anything (decision 0006-3), so only bindings that the
    /// live principal holds now (same name, role and `on_behalf_of_user`, on a target that is
    /// not in the trash, and for a database a target the data plane still accepts) are kept.
    /// Any other binding fails closed with `binding_not_allowed`: the rollback then stays
    /// undone and the issue asks a person to roll back.
    ///
    /// The target is the one the live principal holds now (`target_node_id` of the active row
    /// with that name and role), not the target the previous deployment recorded. This is on
    /// purpose: the binding name is the app's interface, the target can move between releases
    /// (a person rebinds `db` to another database), and the rollback restores the previous
    /// code, never older data access. It grants nothing new: every kept binding is a subset of
    /// what the app holds at the moment of the rollback (review of round 2, finding 8). A binding
    /// to an API of another app is checked as the person who gave it, with the rights that person
    /// has now (card T-771, [`Self::giver_may_still_grant_api`]). Since card
    /// W-3d a database that moved stops the automatic rollback ([`Self::was_bound_live`]).
    pub(super) async fn check_auto_rollback_bindings(
        &self,
        app_ctx: &Context,
        app: NodeId,
        prev_manifest: &Value,
    ) -> Result<Vec<Resolved>> {
        let Some(map) = prev_manifest.get("bindings").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        if map.is_empty() {
            return Ok(Vec::new());
        }
        if map.len() > 30 {
            return Err(binding_invalid(
                "",
                "/bindings".into(),
                "too_many_bindings",
                "an app has at most 30 bindings",
            ));
        }
        let active = self.active_live_rows(app_ctx.tenant, app).await?;
        let mut names: Vec<&String> = map.keys().collect();
        names.sort();
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let b = &map[name.as_str()];
            if let Some(api) = b.get("api").and_then(Value::as_str) {
                let delegate = b.get("delegate").and_then(Value::as_bool).unwrap_or(false);
                let requested: Vec<String> = b
                    .get("scopes")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if requested.is_empty() {
                    return Err(api_binding_not_kept(name));
                }
                // Automatic rollback keeps an API binding only when the live principal holds an
                // active API binding with the same name, API, delegate flag and a superset of
                // scopes, and only when the person who gave it may still give it (card T-771). The
                // app itself has no right on the other app, and mostly cannot even see it.
                let Some(a) = active.iter().find(|a| {
                    a.kind == BindingKind::Api
                        && a.name == *name
                        && a.api.as_deref() == Some(api)
                        && a.on_behalf_of_user == delegate
                        && requested.iter().all(|s| a.scopes.contains(s))
                }) else {
                    return Err(api_binding_not_kept(name));
                };
                let live = self
                    .live_manifest_of(app_ctx.tenant, a.target_node_id)
                    .await?;
                let Some(spec) = live
                    .as_ref()
                    .and_then(|m| m.pointer(&format!("/apis/{}", token(api))))
                else {
                    return Err(api_binding_not_kept(name));
                };
                let protocol = spec
                    .get("protocol")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let offered: Vec<&str> = spec
                    .get("scopes")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if !self.serves_protocol(protocol)
                    || !requested.iter().all(|s| offered.contains(&s.as_str()))
                {
                    return Err(api_binding_not_kept(name));
                }
                if !self
                    .giver_may_still_grant_api(app_ctx.tenant, a, spec)
                    .await?
                {
                    return Err(api_binding_not_kept(name));
                }
                out.push(Resolved {
                    name: name.to_string(),
                    kind: ResolvedKind::Api,
                    target: a.target_node_id,
                    role: None,
                    api: Some(api.to_string()),
                    scopes: requested,
                    on_behalf_of_user: delegate,
                    pending: false,
                });
                continue;
            }
            let role = match b.get("role").and_then(Value::as_str) {
                Some("view") => Role::View,
                Some("edit") => Role::Edit,
                _ => {
                    return Err(binding_invalid(
                        name,
                        format!("/bindings/{}/role", token(name)),
                        "role_unknown",
                        "a binding's role is view or edit",
                    ));
                }
            };
            let obo = b
                .get("on_behalf_of_user")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // A binding that the live principal does not hold now: the automatic rollback has
            // no person whose right could grant it again, so it fails closed and a person rolls
            // back by hand.
            let Some(a) = active.iter().find(|a| {
                a.kind == BindingKind::Node
                    && a.name == *name
                    && a.role == Some(role)
                    && a.on_behalf_of_user == obo
            }) else {
                return Err(binding_not_allowed(name));
            };
            let node = match self.deps().nodes.get(app_ctx, a.target_node_id).await {
                Ok(n) if n.trashed_at.is_none() => n,
                Ok(_) => return Err(binding_not_allowed(name)),
                Err(Error::Api(e))
                    if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) =>
                {
                    return Err(binding_not_allowed(name));
                }
                Err(e) => return Err(e),
            };
            let node_type = typed_type(&node);
            let one = json!({ "bindings": { name: b } });
            let problems = super::manifest::check_binding_roles(&one, |_| node_type.clone());
            if let Some(p) = problems.first() {
                return Err(binding_invalid(
                    name,
                    p.pointer.clone(),
                    &p.code,
                    &p.message,
                ));
            }
            let kind = if node_type.as_deref() == Some("database") {
                ResolvedKind::Database
            } else {
                ResolvedKind::Node
            };
            let pending = match (kind, self.db()) {
                (ResolvedKind::Database, Some(db)) => {
                    db.check_target(app_ctx.tenant, name, node.id).await?;
                    false
                }
                (ResolvedKind::Database, None) => true,
                _ => false,
            };
            out.push(Resolved {
                name: name.to_string(),
                kind,
                target: node.id,
                role: Some(role),
                api: None,
                scopes: Vec::new(),
                on_behalf_of_user: obo,
                pending,
            });
        }
        refuse_not_ready(&out)?;
        Ok(out)
    }

    /// Whether the person who gave the API binding `row` may give it now, as at a publish: a member
    /// or guest of the space who sees the bound app, which is not in the trash, and who has
    /// `manage` on it or the role that its API names (`spec`). For a binding that an agent gave it
    /// is the agent's person. Nobody's other right counts.
    async fn giver_may_still_grant_api(
        &self,
        tenant: TenantId,
        row: &BindingRow,
        spec: &Value,
    ) -> Result<bool> {
        let d = self.deps();
        let Some(person) = row.granted_by.effective_user() else {
            return Ok(false);
        };
        if d.tenants.role_of(tenant, person).await?.is_none() {
            return Ok(false);
        }
        let as_person = Context {
            tenant,
            actor: Actor::user(person),
            scope: None,
            idempotency_key: None,
        };
        match d.nodes.get(&as_person, row.target_node_id).await {
            Ok(n) if n.trashed_at.is_none() && typed_type(&n).as_deref() == Some(NODE_TYPE) => {}
            Ok(_) => return Ok(false),
            Err(Error::Api(e))
                if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) =>
            {
                return Ok(false);
            }
            // An outage is no answer: the watcher tries again.
            Err(e) => return Err(e),
        }
        let role = self.deployer_role(&as_person, row.target_node_id).await?;
        self.can_grant_api_spec(&as_person, row.target_node_id, spec, role)
            .await
    }

    /// The live principal's active rows (at most 30 bindings per manifest; more only after a
    /// failure, which the next sync ends).
    async fn active_live_rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<BindingRow>> {
        self.deps()
            .store
            .list_bindings(
                tenant,
                &BindingQuery {
                    app: Some(app),
                    principal: Some(app.0),
                    active_only: true,
                    limit: ROWS_PER_QUERY,
                    ..Default::default()
                },
            )
            .await
    }

    /// The first half of a release's sync, run under the live switch before the release
    /// commits (Kimi run 13 B-1, finding 1): every active row of the live principal whose
    /// tuple no planned binding implies is revoked (`dropped`, the publisher as actor). When
    /// this fails, the release does not happen; when the release fails after it, the old
    /// version lost a grant it still plans (fail closed), which a person's publish of the
    /// live deployment gives back ([`Self::live_bindings_complete`]). So a committed release
    /// never leaves a dropped grant active. Rows whose tuple stays implied (a renamed binding,
    /// a changed `on_behalf_of_user`) end after the release, in [`Self::sync_live_bindings`],
    /// so the tuple never goes away in between. A database row is the exception (Kimi run 17
    /// B-1d, finding 1): its app role belongs to the row, not to the tuple, so a row on a
    /// planned database that no planned binding keeps as it is (dropped while another binding
    /// keeps the tuple, renamed, or with another `on_behalf_of_user`) ends here too, and its
    /// role goes before the release commits.
    pub(crate) async fn revoke_unplanned_live(
        &self,
        ctx: &Context,
        app: NodeId,
        planned: &[Resolved],
        run: RunFence,
    ) -> Result<()> {
        let implied: std::collections::HashSet<Relationship> = planned
            .iter()
            .filter(|r| r.grants_active())
            .flat_map(|r| r.consumer_tuples(app.0))
            .collect();
        let databases: std::collections::HashSet<NodeId> = planned
            .iter()
            .filter(|r| r.kind == ResolvedKind::Database && r.grants_role())
            .map(|r| r.target)
            .collect();
        let dropped: Vec<BindingRow> = self
            .active_live_rows(ctx.tenant, app)
            .await?
            .into_iter()
            .filter(|a| {
                let tuples = binding_consumer_tuples(a);
                tuples.is_empty()
                    || tuples.iter().any(|t| !implied.contains(t))
                    || (databases.contains(&a.target_node_id)
                        && !planned.iter().any(|r| r.same_as(a)))
            })
            .collect();
        if !dropped.is_empty() {
            // A database row's role is dropped before its row ends (card B-1d).
            self.ends()
                .revoke_of_run(ctx, &dropped, RevokeReason::Dropped, Some(run))
                .await?;
        }
        Ok(())
    }

    /// Makes the live principal's rows follow `planned` (a publish or a rollback, or the
    /// publish of the live deployment again after a restore): a planned binding that has an
    /// active row stays; a new one gets a row and its tuple (deployment `live`); an active row
    /// that is not planned is revoked (`dropped`, the publisher as actor). New rows come first,
    /// so a tuple that a changed binding keeps never goes away in between. `run`: the release or
    /// the repair that writes, which stops when its record is not its own any more.
    pub(crate) async fn sync_live_bindings(
        &self,
        ctx: &Context,
        app: NodeId,
        live: Uuid,
        planned: &[Resolved],
        run: Option<RunFence>,
    ) -> Result<()> {
        let d = self.deps();
        let active = self.active_live_rows(ctx.tenant, app).await?;
        let mut kept: Vec<Uuid> = Vec::new();
        let mut new = Vec::new();
        for r in planned.iter().filter(|r| r.grants_active()) {
            match active
                .iter()
                .find(|a| r.same_as(a) && !kept.contains(&a.id))
            {
                Some(a) => kept.push(a.id),
                None => new.push(NewBinding {
                    id: Uuid::now_v7(),
                    app_node_id: app,
                    deployment_id: live,
                    principal_id: app.0,
                    name: r.name.clone(),
                    kind: match r.kind {
                        ResolvedKind::Api => BindingKind::Api,
                        _ => BindingKind::Node,
                    },
                    target_node_id: r.target,
                    role: r.role,
                    api: r.api.clone(),
                    scopes: r.scopes.clone(),
                    on_behalf_of_user: r.on_behalf_of_user,
                }),
            }
        }
        let databases: std::collections::HashSet<String> = planned
            .iter()
            .filter(|r| r.kind == ResolvedKind::Database && r.grants_role())
            .map(|r| r.name.clone())
            .collect();
        if !new.is_empty() {
            let made = d
                .store
                .grant_bindings_of_run(ctx, &*d.authz, new, run)
                .await?;
            // The app role of each new database row, after its row (card B-1d).
            if let Some(db) = self.db() {
                for b in made.iter().filter(|b| databases.contains(&b.name)) {
                    db.ensure_role(&*d.store, b).await?;
                }
            }
        }
        let dropped: Vec<BindingRow> = active
            .into_iter()
            .filter(|a| !kept.contains(&a.id))
            .collect();
        if !dropped.is_empty() {
            self.ends()
                .revoke_of_run(ctx, &dropped, RevokeReason::Dropped, run)
                .await?;
        }
        // Also when no row changed: a release may change only `events.subscribes`.
        self.sync_event_subscriptions(ctx.tenant, app).await?;
        Ok(())
    }

    /// Whether the live principal's active rows are exactly what `manifest` plans: one row
    /// per binding with its role and `on_behalf_of_user`, and no other row (Kimi run 13 B-1,
    /// finding 1: names alone let a stale or changed row pass, and a manifest without
    /// bindings passed always). The target needs the deployer's right to resolve and is not
    /// compared: a row whose target a release changed is revoked before that release commits
    /// ([`Self::revoke_unplanned_live`]).
    pub(crate) async fn live_bindings_complete(
        &self,
        tenant: TenantId,
        app: NodeId,
        manifest: &Value,
    ) -> Result<bool> {
        let want = live_shapes(manifest);
        let active = self.active_live_rows(tenant, app).await?;
        let names: std::collections::BTreeSet<&String> = active.iter().map(|a| &a.name).collect();
        Ok(names.len() == active.len()
            && active.len() == want.len()
            && active.iter().all(|a| planned_by(&want, a)))
    }

    /// The rows of the preview `dep` (for the approval of an agent's publish).
    pub(crate) async fn preview_rows(
        &self,
        tenant: TenantId,
        dep: Uuid,
    ) -> Result<Vec<BindingRow>> {
        self.deps()
            .store
            .list_bindings(
                tenant,
                &BindingQuery {
                    principal: Some(dep),
                    active_only: true,
                    limit: ROWS_PER_QUERY,
                    ..Default::default()
                },
            )
            .await
    }

    /// Ends the active rows of the tenant's previews that ended (of one app, or all):
    /// `preview_expired`, the app as actor. Returns how many ended.
    pub(crate) async fn end_preview_bindings(
        &self,
        tenant: TenantId,
        app: Option<NodeId>,
    ) -> Result<usize> {
        end_preview_rows(&self.ends(), tenant, app).await
    }

    /// How this service ends rows ([`Ends`]).
    pub(crate) fn ends(&self) -> Ends<'_> {
        let d = self.deps();
        Ends {
            store: &*d.store,
            authz: &*d.authz,
            nodes: &*d.nodes,
            events: &*d.events,
            db: self.db(),
        }
    }

    /// One round of the repair pass for one tenant (see the module docs), over at most
    /// `budget` bound targets after `after`. Returns how many fixes it made and the cursor of
    /// the next round (`None` when it reached the end).
    pub async fn repair_bindings(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        budget: u32,
    ) -> Result<(usize, Option<NodeId>)> {
        self.repair_page(tenant, after, budget).await?.all()
    }

    /// [`Self::repair_bindings`], with the cursor also when a target failed: a target that fails
    /// each time must not keep the repair from the targets after it.
    async fn repair_page(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        budget: u32,
    ) -> Result<RepairPage<NodeId>> {
        let mut page = RepairPage::new();
        page.add(self.end_preview_bindings(tenant, None).await);
        let targets = self
            .deps()
            .store
            .binding_targets(tenant, after, budget)
            .await?;
        // The live apps with `events.subscribes` that have a binding on one of these targets.
        let mut subscribers = std::collections::BTreeSet::new();
        for target in &targets {
            page.add(self.repair_target(tenant, *target).await);
            page.add(
                self.subscribers_on(tenant, *target, &mut subscribers)
                    .await
                    .map(|()| 0),
            );
        }
        for app in subscribers {
            page.add(self.repair_subscriptions_of(tenant, app).await);
        }
        if targets.len() as u32 >= budget {
            page.next = targets.last().copied();
        }
        Ok(page)
    }

    /// The slow repair pass for one tenant (Kimi re-checks of the run 13 B-1 fixes): it
    /// reads one page of the tenant's binding rows in ID order after `after` (active or not;
    /// the primary key serves it), and for each target of a revoked row in that page that has
    /// no active row (the partial index), it runs the repair of the target. Such a target has
    /// no active row, so each binding tuple on it is an orphan (a crash, a stuck outbox, a
    /// manual write) and goes, with the same three reads as the main pass. One call reads at
    /// most one page, checks at most `5 * budget` targets and repairs at most `budget`, so
    /// the work of a round stays bounded however long the history is; the cursor goes round
    /// the history. Returns how many fixes it made and the cursor of the next round (`None`
    /// at the end).
    pub async fn repair_revoked_targets(
        &self,
        tenant: TenantId,
        after: Option<Uuid>,
        budget: u32,
    ) -> Result<(usize, Option<Uuid>)> {
        self.repair_revoked_page(tenant, after, budget).await?.all()
    }

    /// [`Self::repair_revoked_targets`], with the cursor also when a target failed.
    async fn repair_revoked_page(
        &self,
        tenant: TenantId,
        after: Option<Uuid>,
        budget: u32,
    ) -> Result<RepairPage<Uuid>> {
        let store = &self.deps().store;
        let page = store
            .list_bindings(
                tenant,
                &BindingQuery {
                    after,
                    limit: ROWS_PER_QUERY,
                    ..Default::default()
                },
            )
            .await?;
        let mut seen = std::collections::HashSet::new();
        let mut answer = RepairPage::new();
        let (mut repaired, mut checked) = (0u32, 0u32);
        let mut last = after;
        for b in &page {
            if !b.is_active() && !seen.contains(&b.target_node_id) {
                if repaired >= budget || checked >= budget.saturating_mul(5) {
                    // The next round starts at this row.
                    answer.next = last;
                    return Ok(answer);
                }
                seen.insert(b.target_node_id);
                checked += 1;
                let active = store
                    .list_bindings(
                        tenant,
                        &BindingQuery {
                            target: Some(b.target_node_id),
                            active_only: true,
                            limit: 1,
                            ..Default::default()
                        },
                    )
                    .await?;
                if active.is_empty() {
                    answer.add(self.repair_target(tenant, b.target_node_id).await);
                    repaired += 1;
                    // A preview's branch that its end could not trash (card B-1d).
                    if let Some(db) = self.db() {
                        db.trash_unused_branches(
                            &**store,
                            &*self.deps().nodes,
                            tenant,
                            std::slice::from_ref(b),
                        )
                        .await;
                    }
                }
            }
            last = Some(b.id);
        }
        if page.len() as u32 >= ROWS_PER_QUERY {
            answer.next = last;
        }
        Ok(answer)
    }

    /// Adds the live apps with a binding on `target` whose live version has `events.subscribes`.
    async fn subscribers_on(
        &self,
        tenant: TenantId,
        target: NodeId,
        found: &mut std::collections::BTreeSet<NodeId>,
    ) -> Result<()> {
        // No version with `events` is accepted before the switch of events.
        if !self.events_enabled() {
            return Ok(());
        }
        let rows = self.active_on(tenant, target).await?;
        for b in rows.iter().filter(|b| b.principal_id == b.app_node_id.0) {
            if !found.contains(&b.app_node_id)
                && let Some(m) = self.live_manifest_of(tenant, b.app_node_id).await?
                && super::events::subscriptions::subscribes(&m)
            {
                found.insert(b.app_node_id);
            }
        }
        Ok(())
    }

    async fn repair_target(&self, tenant: TenantId, target: NodeId) -> Result<usize> {
        self.repair_target_with(tenant, target, &|_| Box::pin(async {}))
            .await
    }

    /// Every active row on `target`, page by page (Kimi run 13 B-1, finding 2): the repair
    /// deletes the tuples that these rows do not imply, so a truncated read would delete
    /// valid grants.
    async fn active_on(&self, tenant: TenantId, target: NodeId) -> Result<Vec<BindingRow>> {
        let mut all: Vec<BindingRow> = Vec::new();
        loop {
            let page = self
                .deps()
                .store
                .list_bindings(
                    tenant,
                    &BindingQuery {
                        target: Some(target),
                        active_only: true,
                        after: all.last().map(|b| b.id),
                        limit: ROWS_PER_QUERY,
                        ..Default::default()
                    },
                )
                .await?;
            let full = page.len() as u32 >= ROWS_PER_QUERY;
            all.extend(page);
            if !full {
                return Ok(all);
            }
        }
    }

    /// [`Self::repair_target`] with `between_reads`, a test seam for the race of a revocation:
    /// it runs with `1` after the first read of the rows (before the read of the tuples) and
    /// with `2` after the second read of the rows (before the write); with `0` after live rows
    /// that the live manifest does not plan were found (before they end, a release race).
    pub(crate) async fn repair_target_with(
        &self,
        tenant: TenantId,
        target: NodeId,
        between_reads: &(dyn Fn(u8) -> futures::future::BoxFuture<'static, ()> + Send + Sync),
    ) -> Result<usize> {
        let d = self.deps();
        let mut rows = self.active_on(tenant, target).await?;
        // A gone target: its rows end (the node store answers without a permission check).
        if let Some(first) = rows.first() {
            match d
                .nodes
                .ancestors(&app_ctx(tenant, first.app_node_id), target)
                .await
            {
                Ok(_) => {}
                Err(Error::Api(e)) if e.code == ErrorCode::NotFound => {
                    return revoke_grouped(&self.ends(), tenant, &rows, RevokeReason::TargetGone)
                        .await;
                }
                Err(e) => return Err(e),
            }
        }
        // Rows of an app in the trash whose trash hook did not end them (a pod of the previous
        // release took the delivery): they end now.
        let trashed = self.rows_of_trashed_apps(tenant, &rows).await?;
        let mut fixed = 0;
        if !trashed.is_empty() {
            fixed +=
                revoke_grouped(&self.ends(), tenant, &trashed, RevokeReason::AppTrashed).await?;
            rows = self.active_on(tenant, target).await?;
        }
        // Rows of a live principal that its live manifest no longer plans (a release whose
        // sync failed after it committed, or a release before the fix of Kimi run 13 B-1
        // finding 1): they end now (`dropped`, the app as actor).
        let stale = self.unplanned_live_rows(tenant, &rows).await?;
        if !stale.is_empty() {
            between_reads(0).await;
            fixed += self.end_unplanned_live_rows(tenant, &stale).await?;
            rows = self.active_on(tenant, target).await?;
        }
        between_reads(1).await;
        let have = d.authz.read(&ObjectRef::node(target)).await?;
        let again = self.active_on(tenant, target).await?;
        between_reads(2).await;
        let updates = repair_updates(&rows, &have, &again);
        let touched: Vec<Relationship> = updates
            .iter()
            .filter_map(|u| match u {
                RelationshipUpdate::Touch(r) => Some(r.clone()),
                _ => None,
            })
            .collect();
        let n = updates.len();
        if n > 0 {
            tracing::warn!(%tenant, %target, fixes = n, "the binding repair fixed tuples");
            d.authz.write(updates).await?;
        }
        // A revocation that committed after the second read: its own delete of the tuple
        // runs after its commit, so it may have run before the touch above. Read the rows a
        // third time and take back every touched tuple that no active row implies now.
        if !touched.is_empty() {
            let last = self.active_on(tenant, target).await?;
            let implied: std::collections::HashSet<Relationship> =
                last.iter().filter_map(binding_tuple).collect();
            let undo: Vec<RelationshipUpdate> = touched
                .into_iter()
                .filter(|r| !implied.contains(r))
                .map(RelationshipUpdate::Delete)
                .collect();
            if !undo.is_empty() {
                d.authz.write(undo).await?;
            }
        }
        // Repair `app_api_scope` consumer tuples on `target` (card B-3b): collect every
        // `(api, scope)` mentioned by active rows on `target` or declared by `target`'s live
        // manifest, read their tuples in the engine, delete any `#consumer@app:*` not implied by
        // `again_api`, and touch any `#app` + `#consumer` implied by both `first_api` and
        // `again_api` that is missing (same three-read race protection as node tuples above).
        let api_fixes = self.repair_api_scopes(tenant, target, &rows).await?;
        // The app roles of a database target follow its active rows (card B-1d, D5-8).
        let roles = match self.db() {
            Some(db) => db.repair_target(&*d.store, tenant, target).await?,
            None => 0,
        };
        Ok(fixed + n + api_fixes + roles)
    }

    /// Repairs `app_api_scope` tuples of `target` (card B-3b).
    async fn repair_api_scopes(
        &self,
        tenant: TenantId,
        target: NodeId,
        first_rows: &[BindingRow],
    ) -> Result<usize> {
        use std::collections::{BTreeSet, HashSet};
        let d = self.deps();
        let mut scope_keys: BTreeSet<(String, String)> = BTreeSet::new();
        for b in first_rows.iter().filter(|b| b.kind == BindingKind::Api) {
            if let Some(api) = b.api.as_deref() {
                for s in &b.scopes {
                    scope_keys.insert((api.to_string(), s.clone()));
                }
            }
        }
        if let Some(live) = self.live_manifest_of(tenant, target).await? {
            for a in super::apis::manifest_apis(&live) {
                for s in a.scopes {
                    scope_keys.insert((a.name.clone(), s));
                }
            }
        }
        if scope_keys.is_empty() {
            return Ok(0);
        }
        let mut have: Vec<Relationship> = Vec::new();
        for (api, scope) in &scope_keys {
            have.extend(d.authz.read(&api_scope_object(target, api, scope)).await?);
        }
        let again = self.active_on(tenant, target).await?;
        let first_implied: HashSet<Relationship> = first_rows
            .iter()
            .filter(|b| b.kind == BindingKind::Api)
            .flat_map(binding_consumer_tuples)
            .collect();
        let again_consumers: Vec<Relationship> = again
            .iter()
            .filter(|b| b.kind == BindingKind::Api)
            .flat_map(binding_consumer_tuples)
            .collect();
        let again_set: HashSet<&Relationship> = again_consumers.iter().collect();
        let have_set: HashSet<&Relationship> = have.iter().collect();
        let mut updates = Vec::new();
        let mut deleted = HashSet::new();
        for rel in &have {
            let is_consumer = rel.object.object_type == "app_api_scope"
                && rel.relation == "consumer"
                && rel.subject.object.object_type == "app"
                && rel.subject.relation.is_none();
            if is_consumer && !again_set.contains(rel) && deleted.insert(rel.clone()) {
                updates.push(RelationshipUpdate::Delete(rel.clone()));
            }
        }
        let mut touched = Vec::new();
        let mut touched_set = HashSet::new();
        for b in again.iter().filter(|b| b.kind == BindingKind::Api) {
            let Some(api) = b.api.as_deref() else {
                continue;
            };
            for scope in &b.scopes {
                let consumer = api_scope_consumer_tuple(target, api, scope, b.principal_id);
                if first_implied.contains(&consumer)
                    && !have_set.contains(&consumer)
                    && touched_set.insert(consumer.clone())
                {
                    let app_rel = api_scope_app_tuple(target, api, scope);
                    if !have_set.contains(&app_rel) {
                        updates.push(RelationshipUpdate::Touch(app_rel));
                    }
                    updates.push(RelationshipUpdate::Touch(consumer.clone()));
                    touched.push(consumer);
                }
            }
        }
        let n = updates.len();
        if n > 0 {
            tracing::warn!(%tenant, %target, fixes = n, "the binding repair fixed API scope tuples");
            d.authz.write(updates).await?;
        }
        if !touched.is_empty() {
            let last = self.active_on(tenant, target).await?;
            let implied: HashSet<Relationship> = last
                .iter()
                .filter(|b| b.kind == BindingKind::Api)
                .flat_map(binding_consumer_tuples)
                .collect();
            let undo: Vec<RelationshipUpdate> = touched
                .into_iter()
                .filter(|r| !implied.contains(r))
                .map(RelationshipUpdate::Delete)
                .collect();
            if !undo.is_empty() {
                d.authz.write(undo).await?;
            }
        }
        Ok(n)
    }

    /// Ends the rows of `stale` (found by [`Self::unplanned_live_rows`] without a lock) that
    /// are still active and still unplanned under the live switch of their app (Kimi re-check
    /// of the run 13 B-1 fixes): a release that ran after they were found (a rollback whose
    /// sync kept one of them) is seen here, so the repair never ends a row that the live
    /// manifest plans now. Returns how many rows ended.
    async fn end_unplanned_live_rows(
        &self,
        tenant: TenantId,
        stale: &[BindingRow],
    ) -> Result<usize> {
        let mut by_app: BTreeMap<NodeId, std::collections::HashSet<Uuid>> = BTreeMap::new();
        for b in stale {
            by_app.entry(b.app_node_id).or_default().insert(b.id);
        }
        let mut n = 0;
        for (app, ids) in by_app {
            let _switch = self.lock_live_switch(tenant, app).await?;
            let current: Vec<BindingRow> = self
                .active_live_rows(tenant, app)
                .await?
                .into_iter()
                .filter(|b| ids.contains(&b.id))
                .collect();
            let still = self.unplanned_live_rows(tenant, &current).await?;
            if !still.is_empty() {
                n += revoke_grouped(&self.ends(), tenant, &still, RevokeReason::Dropped).await?;
            }
        }
        Ok(n)
    }

    /// The rows in `rows` of a live principal that the app's live manifest does not plan
    /// ([`planned_by`]). `rows` is read before the manifest: a row granted for a newer release
    /// is granted after that release commits, so the manifest read here is at least as new as
    /// the release of every row in `rows`, and a valid row is never ended. An app without a
    /// live deployment keeps its rows (no live row exists without a release).
    async fn unplanned_live_rows(
        &self,
        tenant: TenantId,
        rows: &[BindingRow],
    ) -> Result<Vec<BindingRow>> {
        let mut shapes: BTreeMap<NodeId, Option<Shapes>> = BTreeMap::new();
        let mut out = Vec::new();
        for b in rows.iter().filter(|b| b.principal_id == b.app_node_id.0) {
            if let std::collections::btree_map::Entry::Vacant(e) = shapes.entry(b.app_node_id) {
                let live = self.live_manifest_of(tenant, b.app_node_id).await?;
                e.insert(live.as_ref().map(live_shapes));
            }
            if let Some(Some(want)) = shapes.get(&b.app_node_id)
                && !planned_by(want, b)
            {
                out.push(b.clone());
            }
        }
        Ok(out)
    }

    /// The rows in `rows` of apps that are in the trash. The repair runs as the platform and
    /// cannot read a trashed node (that needs `manage`), so it reads the provider's state of
    /// the app: `suspended` with the reason `trashed` is what the trash delivery reports, also
    /// in a release before card B-1, and the restore delivery reports `ready`. Only rows
    /// written before that report end: a row written after it belongs to a publish after a
    /// restore whose delivery has not run yet.
    async fn rows_of_trashed_apps(
        &self,
        tenant: TenantId,
        rows: &[BindingRow],
    ) -> Result<Vec<BindingRow>> {
        let mut apps: BTreeMap<NodeId, Option<time::OffsetDateTime>> = BTreeMap::new();
        for b in rows {
            if apps.contains_key(&b.app_node_id) {
                continue;
            }
            let since = self
                .deps()
                .typed
                .get(tenant, b.app_node_id)
                .await?
                .filter(|t| {
                    t.state == crate::providers::ProviderState::Suspended
                        && t.reason.as_deref() == Some("trashed")
                })
                .map(|t| t.state_at);
            apps.insert(b.app_node_id, since);
        }
        Ok(rows
            .iter()
            .filter(|b| matches!(apps.get(&b.app_node_id), Some(Some(at)) if b.created_at <= *at))
            .cloned()
            .collect())
    }

    /// One round of the repair pass over every tenant with bindings (the sweeper): each tenant
    /// gets [`REPAIR_TARGETS_PER_TENANT`] targets with an active row and
    /// [`REPAIR_REVOKED_TARGETS_PER_TENANT`] targets whose rows are all revoked, and goes on
    /// from its two cursors next round.
    pub async fn repair_bindings_round(&self) -> Result<usize> {
        let mut after = None;
        let mut fixed = 0;
        loop {
            let tenants = self
                .deps()
                .store
                .binding_tenants(after, REPAIR_TENANTS_PER_PAGE)
                .await?;
            for t in &tenants {
                let cursor = repair_cursors().get(t).copied();
                match self
                    .repair_page(*t, cursor, REPAIR_TARGETS_PER_TENANT)
                    .await
                {
                    Ok(page) => {
                        fixed += page.fixed;
                        if let Some(e) = page.failed {
                            tracing::warn!(tenant = %t, error = %e, "the binding repair failed");
                        }
                        let mut c = repair_cursors();
                        match page.next {
                            Some(n) => c.insert(*t, n),
                            None => c.remove(t),
                        };
                    }
                    Err(e) => {
                        tracing::warn!(tenant = %t, error = %e, "the binding repair failed");
                    }
                }
                match self.repair_subscribed_apps(*t).await {
                    Ok(n) => fixed += n,
                    Err(e) => {
                        tracing::warn!(tenant = %t, error = %e,
                            "the repair of event subscriptions failed");
                    }
                }
                let cursor = revoked_cursors().get(t).copied();
                match self
                    .repair_revoked_page(*t, cursor, REPAIR_REVOKED_TARGETS_PER_TENANT)
                    .await
                {
                    Ok(page) => {
                        fixed += page.fixed;
                        if let Some(e) = page.failed {
                            tracing::warn!(tenant = %t, error = %e,
                            "the binding repair of revoked targets failed");
                        }
                        let mut c = revoked_cursors();
                        match page.next {
                            Some(n) => c.insert(*t, n),
                            None => c.remove(t),
                        };
                    }
                    Err(e) => {
                        tracing::warn!(tenant = %t, error = %e,
                            "the binding repair of revoked targets failed");
                    }
                }
            }
            if (tenants.len() as u32) < REPAIR_TENANTS_PER_PAGE {
                break;
            }
            after = tenants.last().copied();
        }
        Ok(fixed)
    }

    /// The trash, restore and purge hooks of bindings (register them with the provider).
    pub fn binding_hooks(&self) -> BindingHooks {
        BindingHooks {
            store: self.deps().store.clone(),
            authz: self.deps().authz.clone(),
            nodes: self.deps().nodes.clone(),
            events: self.deps().events.clone(),
            db: self.db_bindings.clone(),
            live_locks: self.live_locks.clone(),
            typed: self.deps().typed.clone(),
            switch_wait: TRASH_SWITCH_WAIT,
        }
    }
}

/// The tuple updates of the repair of one target: `first` and `again` are the active rows
/// read before and after `have`, the binding tuples of the engine on the target.
///
/// - A binding tuple (`node#viewer|editor@app:*`) that no row of `again` implies goes. A
///   tuple is applied only after its row commits, so a tuple in `have` that belongs to an
///   active row has that row in `again`.
/// - A tuple that both `first` and `again` imply and that is not in `have` comes back. A row
///   revoked between the reads is not in `again`, so its tuple does not come back (a
///   revocation is real); a row granted between the reads is not in `first`, and its own
///   grant writes its tuple.
pub fn repair_updates(
    first: &[BindingRow],
    have: &[Relationship],
    again: &[BindingRow],
) -> Vec<RelationshipUpdate> {
    use std::collections::HashSet;
    let first: HashSet<Relationship> = first.iter().filter_map(binding_tuple).collect();
    let again_list: Vec<Relationship> = again.iter().filter_map(binding_tuple).collect();
    let again: HashSet<&Relationship> = again_list.iter().collect();
    let have_set: HashSet<&Relationship> = have.iter().collect();
    let mut updates = Vec::new();
    let mut deleted = HashSet::new();
    for rel in have {
        let is_binding = rel.subject.object.object_type == "app"
            && rel.subject.relation.is_none()
            && matches!(rel.relation.as_str(), "viewer" | "editor");
        if is_binding && !again.contains(rel) && deleted.insert(rel) {
            updates.push(RelationshipUpdate::Delete(rel.clone()));
        }
    }
    let mut touched = HashSet::new();
    for rel in &again_list {
        if first.contains(rel) && !have_set.contains(rel) && touched.insert(rel) {
            updates.push(RelationshipUpdate::Touch(rel.clone()));
        }
    }
    updates
}

/// The cursors of the repair pass, per tenant (this process).
fn repair_cursors() -> std::sync::MutexGuard<'static, std::collections::HashMap<TenantId, NodeId>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<TenantId, NodeId>>> =
        std::sync::OnceLock::new();
    C.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The cursors of the slow repair pass over targets whose rows are all revoked, per tenant
/// (this process).
fn revoked_cursors() -> std::sync::MutexGuard<'static, std::collections::HashMap<TenantId, Uuid>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<TenantId, Uuid>>> =
        std::sync::OnceLock::new();
    C.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The node type of a typed node.
fn typed_type(n: &Node) -> Option<String> {
    (n.kind == NodeKind::Typed)
        .then(|| n.node_type.clone())
        .flatten()
}

/// How rows end: the app roles of database rows first (card B-1d: the role goes before its
/// row), then the rows and their tuples ([`super::store::AppStore::revoke_bindings`]), then the
/// preview branches that no active row uses any more (trashed by the platform).
pub(crate) struct Ends<'a> {
    store: &'a dyn super::store::AppStore,
    authz: &'a dyn authz::Authz,
    nodes: &'a dyn crate::nodes::NodeStore,
    events: &'a dyn super::events::EventStore,
    db: Option<Arc<database::DatabaseBindings>>,
}

impl Ends<'_> {
    fn subscriptions(&self) -> super::events::subscriptions::Subscriptions<'_> {
        super::events::subscriptions::Subscriptions {
            events: self.events,
            store: self.store,
        }
    }

    /// Ends `rows` (those still active) with `ctx` as the actor. Returns the rows it ended.
    pub(crate) async fn revoke(
        &self,
        ctx: &Context,
        rows: &[BindingRow],
        reason: RevokeReason,
    ) -> Result<Vec<BindingRow>> {
        self.revoke_of_run(ctx, rows, reason, None).await
    }

    /// [`Self::revoke`] for a release or the repair of one, while its record is its own.
    pub(crate) async fn revoke_of_run(
        &self,
        ctx: &Context,
        rows: &[BindingRow],
        reason: RevokeReason,
        run: Option<RunFence>,
    ) -> Result<Vec<BindingRow>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        self.subscriptions().end_with(ctx.tenant, rows).await?;
        if let Some(db) = &self.db {
            db.drop_roles(ctx.tenant, rows).await?;
            #[cfg(test)]
            database::Pause::hold(&db.pause_after_drop).await;
        }
        let ids: Vec<Uuid> = rows.iter().map(|b| b.id).collect();
        let ended = self
            .store
            .revoke_bindings_of_run(ctx, self.authz, &ids, reason, run)
            .await?;
        // Again after the revoke: a sync that read a row as active before it may have written the
        // subscription again. The rows have ended, so a failure here is logged; the round of upkeep
        // ends what is left.
        if let Err(e) = self.subscriptions().end_with(ctx.tenant, rows).await {
            tracing::warn!(tenant = %ctx.tenant, error = %e,
                "could not end the event subscriptions of ended bindings again");
        }
        if let Some(db) = &self.db {
            // Again after the revoke (Kimi run 17 B-1d, finding 2): a repair or a grant that
            // read a row as active before the revoke may have made its role again after the
            // first drop ([`database::DatabaseBindings::ensure_role`]). The rows have ended, so
            // a failure here is logged; the repair of the database drops the role.
            if let Err(e) = db.drop_roles(ctx.tenant, rows).await {
                tracing::warn!(tenant = %ctx.tenant, error = %e,
                    "could not drop the app roles of ended bindings again");
            }
            db.trash_unused_branches(self.store, self.nodes, ctx.tenant, &ended)
                .await;
        }
        Ok(ended)
    }
}

/// Revokes `rows` per app (each with the app as actor). Returns how many ended.
async fn revoke_grouped(
    ends: &Ends<'_>,
    tenant: TenantId,
    rows: &[BindingRow],
    reason: RevokeReason,
) -> Result<usize> {
    let mut by_app: BTreeMap<NodeId, Vec<BindingRow>> = BTreeMap::new();
    for b in rows {
        by_app.entry(b.app_node_id).or_default().push(b.clone());
    }
    let mut n = 0;
    for (app, rows) in by_app {
        n += ends
            .revoke(&app_ctx(tenant, app), &rows, reason)
            .await?
            .len();
    }
    Ok(n)
}

async fn end_preview_rows(ends: &Ends<'_>, tenant: TenantId, app: Option<NodeId>) -> Result<usize> {
    let mut n = 0;
    for _ in 0..PAGES_PER_CALL {
        let rows = ends
            .store
            .ended_preview_bindings(tenant, app, ROWS_PER_QUERY)
            .await?;
        if rows.is_empty() {
            break;
        }
        n += revoke_grouped(ends, tenant, &rows, RevokeReason::PreviewExpired).await?;
        if (rows.len() as u32) < ROWS_PER_QUERY {
            break;
        }
    }
    Ok(n)
}

/// The trash, restore and purge hooks of bindings ([`AppService::binding_hooks`]).
pub struct BindingHooks {
    store: Arc<dyn super::store::AppStore>,
    authz: Arc<dyn authz::Authz>,
    nodes: Arc<dyn crate::nodes::NodeStore>,
    events: Arc<dyn super::events::EventStore>,
    db: database::DbSlot,
    live_locks: Arc<super::deployments::LiveLocks>,
    typed: Arc<dyn crate::providers::store::TypedNodeStore>,
    /// [`TRASH_SWITCH_WAIT`]; the tests set a shorter one.
    pub(crate) switch_wait: std::time::Duration,
}

/// The trash hook found the live switch of the app taken. A `503`, not the `409` of a publish: the
/// delivery worker ends a trash delivery at a `409` and never sends it again.
fn trash_waits_for_a_release() -> Error {
    Error::api(
        ErrorCode::Unavailable,
        "a publish or a rollback of this app is running; the trash hook runs again",
    )
}

/// How long the trash hook waits for a release of the app that runs (it is delivered again when
/// that takes longer).
const TRASH_SWITCH_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

impl BindingHooks {
    fn ends(&self) -> Ends<'_> {
        Ends {
            store: &*self.store,
            authz: &*self.authz,
            nodes: &*self.nodes,
            events: &*self.events,
            db: self.db.read().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }
}

#[async_trait::async_trait]
impl super::provider::LifecycleHook for BindingHooks {
    /// Every active row of the app ends (`app_trashed`, the app as actor): at once, and again
    /// under the app's live switch, so a release or the repair of a cut release (card PUBLISH-2)
    /// that ran meanwhile leaves no grant behind. A busy switch fails the hook with an error that
    /// the delivery worker retries ([`trash_waits_for_a_release`]).
    async fn app_trashed(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.end_all(tenant, app).await?;
        let _local = tokio::time::timeout(
            self.switch_wait,
            self.live_locks.of(tenant, app).lock_owned(),
        )
        .await
        .map_err(|_| trash_waits_for_a_release())?;
        let _store = self
            .store
            .lock_live_switch(tenant, app, self.switch_wait)
            .await
            .map_err(|e| match e {
                // The switch is taken by another server.
                Error::Api(a) if a.code == ErrorCode::Conflict => trash_waits_for_a_release(),
                e => e,
            })?;
        // A release that lost its switch may still restore a database: the trash waits for that, and
        // then it does nothing more.
        let trash = self.typed.last_trash(tenant, app).await?;
        self.store.disown_release_runs(tenant, app, trash).await?;
        self.end_all(tenant, app).await
    }

    /// Nothing comes back by itself (see the module docs).
    async fn app_restored(&self, _tenant: TenantId, _app: NodeId) -> Result<()> {
        Ok(())
    }
}

impl BindingHooks {
    /// Ends the active rows of the app. When the app is back already, only those from before the
    /// restore: the later ones are of a publish after it (both times are of the database's clock).
    /// A release from before the trash writes none after it ([`super::store::RunFence`]), and its
    /// record stays for the sweeper, which gives nothing back and tells about its migrations (card
    /// PUBLISH-2).
    async fn end_all(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let until = match self.nodes.is_trashed(&app_ctx(tenant, app), app).await {
            Ok(false) => self.typed.last_restore_at(tenant, app).await?,
            Ok(true) => None,
            // Purged since.
            Err(e) if crate::nodes::rules::is_not_found(&e) => None,
            Err(e) => return Err(e),
        };
        let mut after = None;
        for _ in 0..PAGES_PER_CALL {
            let mut rows = self
                .store
                .list_bindings(
                    tenant,
                    &BindingQuery {
                        app: Some(app),
                        active_only: true,
                        after,
                        limit: ROWS_PER_QUERY,
                        ..Default::default()
                    },
                )
                .await?;
            let Some(last) = rows.last() else {
                // Also a subscription whose binding ended before, and whose own end failed.
                let ends = self.ends();
                let none = Default::default();
                ends.subscriptions().end_without(tenant, app, &none).await?;
                return Ok(());
            };
            after = Some(last.id);
            if let Some(until) = until {
                rows.retain(|b| b.created_at <= until);
            }
            revoke_grouped(&self.ends(), tenant, &rows, RevokeReason::AppTrashed).await?;
        }
        Err(Error::Internal(
            "the trash of an app did not end all its bindings; the hook runs again".into(),
        ))
    }
}

#[async_trait::async_trait]
impl super::provider::PurgeHook for BindingHooks {
    /// Deletes the rows in bounded batches, each in its own transaction, until none is left.
    /// The app roles of the active rows go first (card B-1d; after the trash hook there are
    /// none, unless that hook did not run).
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        if let Some(db) = self.ends().db {
            let mut after = None;
            loop {
                let rows = self
                    .store
                    .list_bindings(
                        tenant,
                        &BindingQuery {
                            app: Some(app),
                            active_only: true,
                            after,
                            limit: ROWS_PER_QUERY,
                            ..Default::default()
                        },
                    )
                    .await?;
                db.drop_roles(tenant, &rows).await?;
                if (rows.len() as u32) < ROWS_PER_QUERY {
                    break;
                }
                after = rows.last().map(|b| b.id);
            }
        }
        loop {
            let n = self
                .store
                .delete_app_bindings(tenant, &*self.authz, app, PURGE_ROWS_PER_CALL)
                .await?;
            if (n as u32) < PURGE_ROWS_PER_CALL {
                return Ok(());
            }
        }
    }
}
