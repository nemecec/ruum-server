//! Rules that the in-memory and the Postgres node stores share: the caller fields of node
//! responses, names in a folder, the trash windows, cursors and the data of journal entries.

use super::{ChildOrder, LinkKind, Node, NodeKind, OnConflict, TrashedNode};
use crate::actor::{Context, PrincipalKind};
use crate::authz::{
    self, Authz, ObjectRef, Permission, RelationshipUpdate, Role, SubjectRef, tuples,
};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, UserId};
use crate::nodes::NodeStore;
use crate::paging::Cursor;
use crate::tenants::{Limits, MemberRole, Plan};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use time::OffsetDateTime;
use uuid::Uuid;

/// The most nodes that one copy makes (a folder with its subtree).
pub const MAX_COPY_NODES: usize = 10_000;

/// The most member links in a subtree whose targets are checked when moving or restoring into
/// another folder: as many as one copy checks. `nodes::statement_times_tests` measures such a move.
pub const MAX_MOVE_MEMBER_LINKS: usize = MAX_COPY_NODES;

/// Error when a moved or restored subtree holds more than `max` member links with live or trashed
/// targets.
pub fn too_many_member_links(max: usize) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            format!("a move or restore into another folder can carry at most {max} member links"),
        )
        .with_hint(
            "make a folder in the new place and move the content there in parts; restore from the \
             trash to the old place first",
        ),
    )
}

/// `403`: a move or restore gives the people of the new folder access to what the member links
/// inside point to, and the caller may not share all of that.
pub fn links_not_shareable() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "this holds a member link to an item that you may not share, so you cannot bring it \
             into another folder",
        )
        .with_hint(
            "ask a person who may share the linked items to do it, or remove those links first",
        ),
    )
}

// ------------------------------------------------------------------ errors

pub fn name_taken(name: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::NameTaken,
            format!("the folder already has a node named {name:?}"),
        )
        .with_hint("pick another name, or send on_conflict: rename"),
    )
}

pub fn precondition_failed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PreconditionFailed,
            "the node changed since you read it",
        )
        .with_hint("read the node again and retry with its new revision in If-Match"),
    )
}

pub fn conflict(message: impl Into<String>, hint: &str) -> Error {
    Error::Api(ApiError::new(ErrorCode::Conflict, message).with_hint(hint))
}

/// `409`: other changes of the tenant's tree run for too long (card TREE-1).
pub fn tree_busy() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "other changes of the folder tree are still running",
        )
        .with_hint("try again in a few seconds")
        .with_retry_after(5),
    )
}

#[cfg(test)]
thread_local! {
    /// Tests only: how many of the next trashes and discards of the memory store on this thread
    /// answer [`tree_busy`], as Postgres does while other changes of the tree run.
    pub(crate) static BUSY: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Tests only: [`tree_busy`] while [`BUSY`] is not used up.
#[cfg(test)]
pub(crate) fn busy_for_test() -> Result<()> {
    BUSY.with(|b| match b.get() {
        0 => Ok(()),
        n => {
            b.set(n - 1);
            Err(tree_busy())
        }
    })
}

/// `409`: another change moved the node after this operation checked its place (card TREE-1,
/// AUTHZ-2). The checks and the relationships of a move or a restore depend on the old parent,
/// so the caller reads the node and starts again.
pub fn moved_meanwhile() -> Error {
    conflict(
        "the node was moved by another change at the same time",
        "read the node again, then try again",
    )
}

/// The rule of [`super::NodeStore::discard_created`] (card REPORT-4, backlog T-231): only a
/// typed node that `ctx.actor` made and changed last, not in the trash, with nothing inside it;
/// any other node is `409`.
pub fn check_discard(node: &Node, ctx: &Context, has_children: bool) -> Result<()> {
    if node.tenant_id != ctx.tenant
        || node.kind != NodeKind::Typed
        || node.trashed_at.is_some()
        || node.created_by != ctx.actor
        || node.updated_by != ctx.actor
        || has_children
        // Older: the journal no longer proves that nobody else touched it (card ERASE-1).
        || node.created_at < crate::now() - crate::retention::JOURNAL_PROOF
    {
        return Err(not_discardable());
    }
    Ok(())
}

/// Whether a trashed node is the trash of a discard of `ctx.actor` that stopped before its purge
/// (card REPORT-4, Kimi re-check 2): its own trash root, made and changed last by `ctx.actor`
/// (a restore or a trash by anyone else changes `updated_by`).
pub fn discard_stopped_after_trash(node: &Node, trash_root: Option<NodeId>, ctx: &Context) -> bool {
    node.tenant_id == ctx.tenant
        && node.kind == NodeKind::Typed
        && node.trashed_at.is_some()
        && trash_root == Some(node.id)
        && node.created_by == ctx.actor
        && node.updated_by == ctx.actor
}

/// The `409` of [`check_discard`].
pub fn not_discardable() -> Error {
    conflict(
        "the node is not an unfinished node of this caller",
        "only a typed node that the caller just made, and that nobody changed since, is discarded",
    )
}

pub fn invalid(message: impl Into<String>) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint("see the request schema in contracts/openapi.yaml"),
    )
}

pub fn node_not_found() -> Error {
    Error::not_found("node")
}

/// Checks `If-Match`.
pub fn check_revision(node: &Node, if_revision: Option<i64>) -> Result<()> {
    match if_revision {
        Some(r) if r != node.revision => Err(precondition_failed()),
        _ => Ok(()),
    }
}

/// True for the error of a node that is not there (or not visible).
pub fn is_not_found(e: &Error) -> bool {
    matches!(e, Error::Api(a) if a.code == ErrorCode::NotFound)
}

/// The user whose node it becomes (`owner_id`): the user, or the user an agent acts for.
pub fn owner_of(ctx: &Context) -> Result<UserId> {
    ctx.actor.effective_user().ok_or_else(Error::user_required)
}

// ------------------------------------------------------------------ names

/// `name` with ` (n)` before the extension. Folders and names without an extension get it at the
/// end. The result keeps at most [`super::MAX_NAME_CHARS`] characters.
pub fn numbered(name: &str, kind: NodeKind, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && kind != NodeKind::Folder => name.split_at(i),
        _ => (name, ""),
    };
    let suffix = format!(" ({n}){ext}");
    let room = super::MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
    let stem: String = stem.chars().take(room).collect();
    format!("{}{suffix}", stem.trim_end())
}

/// The name to use in a folder whose live children have the names in `taken` (as
/// [`super::name_key`]): `wanted` when it is free; else `name_taken`, or with
/// [`OnConflict::Rename`] the first free `wanted (n)`.
pub fn pick_name(
    wanted: &str,
    kind: NodeKind,
    on_conflict: OnConflict,
    taken: &HashSet<String>,
) -> Result<String> {
    if !taken.contains(&super::name_key(wanted)) {
        return Ok(wanted.to_string());
    }
    if on_conflict == OnConflict::Fail {
        return Err(name_taken(wanted));
    }
    (2..10_000)
        .map(|n| numbered(wanted, kind, n))
        .find(|c| !taken.contains(&super::name_key(c)))
        .ok_or_else(|| name_taken(wanted))
}

// ------------------------------------------------------------------ caller fields

/// The caller's view of some nodes, from [`caller_view`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallerView {
    /// The effective role (after the scope); `None` when the caller cannot see the node.
    pub role: Option<Role>,
    pub can_share: bool,
    pub editors_can_share: bool,
}

/// The caller's effective role, `share` permission and the effective `editors_can_share` of
/// each node, with one bulk check per permission (the rules of [`authz::require`] and
/// [`authz::role_on`]).
pub async fn caller_view(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    ids: &[NodeId],
) -> Result<Vec<CallerView>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let now = crate::now();
    if ctx
        .scope
        .as_ref()
        .is_some_and(|s| s.expires_at.is_some_and(|t| t <= now))
    {
        return Ok(vec![CallerView::default(); ids.len()]);
    }
    let inside = authz::in_scope_subtree_bulk(nodes, ctx, ids).await?;
    let subject = authz::subject_of(ctx);
    let objects: Vec<ObjectRef> = ids.iter().map(|n| ObjectRef::node(*n)).collect();
    let mut by_role = Vec::new();
    for role in [Role::Manage, Role::Edit, Role::Comment] {
        by_role.push((
            role,
            authz::check_each(authz, &subject, role.permission(), &objects).await?,
        ));
    }
    // `view` of the caller's own, never the `user:*` of a publication (card PRIV-1).
    by_role.push((
        Role::View,
        authz::own_view_bulk(authz, &subject, &objects).await?,
    ));
    let share = authz::check_each(authz, &subject, "share", &objects).await?;
    let anyone = SubjectRef::user(UserId(Uuid::nil()));
    let cannot = authz::check_each(authz, &anyone, "editors_cannot_share", &objects).await?;
    let cap = authz::effective_role(Some(Role::Manage), ctx.scope.as_ref(), true, now);
    let link = ctx.actor.actor.kind == PrincipalKind::ShareLink;
    Ok((0..ids.len())
        .map(|i| {
            let graph = by_role.iter().find(|(_, v)| v[i]).map(|(r, _)| *r);
            let role = authz::effective_role(graph, ctx.scope.as_ref(), inside[i], now);
            let ecs = !cannot[i];
            let can_share = role.is_some()
                && share[i]
                && !link
                && match (&ctx.scope, cap) {
                    (None, _) => true,
                    (Some(_), Some(Role::Manage)) => true,
                    (Some(_), Some(Role::Edit)) => ecs,
                    _ => false,
                };
            CallerView {
                role,
                can_share,
                editors_can_share: ecs,
            }
        })
        .collect())
}

/// Fills `my_role`, `my_can_share` and `editors_can_share_effective` of the nodes. Returns the
/// effective roles, in order.
pub async fn decorate(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    items: &mut [Node],
) -> Result<Vec<Option<Role>>> {
    let ids: Vec<NodeId> = items.iter().map(|n| n.id).collect();
    let views = caller_view(authz, nodes, ctx, &ids).await?;
    for (n, v) in items.iter_mut().zip(&views) {
        n.my_role = v.role;
        n.my_can_share = v.role.map(|_| v.can_share);
        n.editors_can_share_effective = Some(v.editors_can_share);
    }
    Ok(views.iter().map(|v| v.role).collect())
}

/// Decorates the nodes and keeps those that the caller can see (with at least `min`).
pub async fn visible(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    mut items: Vec<Node>,
    min: Role,
) -> Result<Vec<Node>> {
    decorate(authz, nodes, ctx, &mut items).await?;
    items.retain(|n| n.my_role.is_some_and(|r| r >= min));
    Ok(items)
}

/// The most trashed nodes that one `list_trash_of_type` call checks (Kimi re-check of UI-3): a
/// caller who can see few of many trashed apps would otherwise make one request check them all.
/// It is a page size, not a cap (card LIM-1, backlog T-133; the person's decision of 2026-12-05,
/// item 3): when it runs out before the page is full, the call answers the nodes it found, also
/// none, with a cursor after the last node it checked, and the next call goes on from there. So
/// the trash works with any number of trashed nodes. Each store can set a smaller page (tests).
pub const TRASH_SCAN_PAGE: usize = 1_000;

/// The trashed nodes of `rows` (each with its trashed root) that the caller can manage, inside a
/// root that the caller can manage (`list_trash_of_type`, card UI-3): the actions on such a node
/// act on its root, so a node in a root that the caller cannot manage stays hidden.
pub async fn managed_in_root(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    rows: Vec<(Node, NodeId)>,
) -> Result<Vec<TrashedNode>> {
    let (mut items, roots): (Vec<Node>, Vec<NodeId>) = rows.into_iter().unzip();
    let node_roles = decorate(authz, nodes, ctx, &mut items).await?;
    let root_views = caller_view(authz, nodes, ctx, &roots).await?;
    Ok(items
        .into_iter()
        .zip(roots)
        .zip(node_roles.into_iter().zip(root_views))
        .filter(|(_, (node, root))| {
            node.is_some_and(|r| r >= Role::Manage) && root.role.is_some_and(|r| r >= Role::Manage)
        })
        .map(|((node, trash_root), _)| TrashedNode { node, trash_root })
        .collect())
}

/// Decorates one node.
pub async fn decorate_one(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    mut node: Node,
) -> Result<Node> {
    decorate(authz, nodes, ctx, std::slice::from_mut(&mut node)).await?;
    Ok(node)
}

/// How many targets [`require_share_targets`] checks at a time: one bulk check of the engine.
const SHARE_CHECK_BATCH: usize = 500;

/// Requires `Permission::Share` on every target of a member link in a moved or restored subtree,
/// with the rules of [`authz::require`] but bulk checks, so the work for many links stays small.
/// It stops at the first batch with a target that the caller may not share. The answer is
/// [`links_not_shareable`], also for a target that the caller cannot see: they see the moved
/// node, so `not_found` would name the wrong thing.
pub async fn require_share_targets(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    targets: &[NodeId],
) -> Result<()> {
    let subject = authz::subject_of(ctx);
    // The highest role that the scope leaves (`Manage` without a scope).
    let cap = authz::effective_role(Some(Role::Manage), ctx.scope.as_ref(), true, crate::now());
    let inside = authz::in_scope_subtree_bulk(nodes, ctx, targets).await?;
    let targets: Vec<(NodeId, bool)> = targets.iter().copied().zip(inside).collect();
    for batch in targets.chunks(SHARE_CHECK_BATCH) {
        let objects: Vec<ObjectRef> = batch.iter().map(|(n, _)| ObjectRef::node(*n)).collect();
        let share = authz::check_each(authz, &subject, "share", &objects).await?;
        for (&(target, inside), share) in batch.iter().zip(share) {
            if share
                && cap == Some(Role::Manage)
                && ctx.actor.actor.kind != PrincipalKind::ShareLink
                && inside
            {
                continue;
            }
            // The single check decides, also for a scope with a lower role.
            match authz::require(authz, nodes, ctx, target, Permission::Share).await {
                Ok(()) => {}
                Err(Error::Api(e))
                    if matches!(e.code, ErrorCode::NotFound | ErrorCode::PermissionDenied) =>
                {
                    return Err(links_not_shareable());
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ relationships

/// The tuples of a new node: its parent and its tenant, and the `collection` tuple of a member
/// link.
pub fn created_tuples(node: &Node) -> Vec<RelationshipUpdate> {
    let mut v = vec![RelationshipUpdate::Touch(tuples::node_tenant(
        node.id,
        node.tenant_id,
    ))];
    if let Some(p) = node.parent_id {
        v.push(RelationshipUpdate::Touch(tuples::node_parent(node.id, p)));
    }
    if let Some(t) = member_target(node) {
        v.push(RelationshipUpdate::Touch(tuples::member_link(
            t,
            node.parent_id.unwrap_or(node.id),
        )));
    }
    v
}

/// The error when a change would make member links form a loop.
///
/// `view` follows `parent->view` and `collection->view` (`schema.zed`). A member link in folder
/// F to target T makes T depend on F. When F is T or inside T, or member links chain back to T
/// in another way, the graph has a loop: SpiceDB then fails every check that walks it ("max
/// depth exceeded"), and so does the in-memory engine. The stores refuse such links (create,
/// move, restore) and copy them as shortcuts.
pub fn member_link_loop() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::ValidationFailed,
            "a member link cannot be inside its own target, directly or through other member links",
        )
        .with_hint("put the link in a folder outside the target, or use a shortcut link"),
    )
}

/// The target of a member link.
pub fn member_target(node: &Node) -> Option<NodeId> {
    match (node.kind, node.link_kind, node.link_target) {
        (NodeKind::Link, Some(LinkKind::Member), Some(t)) => Some(t),
        _ => None,
    }
}

// ------------------------------------------------------------------ trash

/// The trash windows of a tenant (section 4.3).
#[derive(Clone, Copy, Debug)]
pub struct TrashWindows {
    pub trash_days: u32,
    pub admin_restore_days: u32,
}

impl TrashWindows {
    pub fn of(limits: &Limits) -> Self {
        Self {
            trash_days: limits.trash_days,
            admin_restore_days: limits.admin_restore_days.max(limits.trash_days),
        }
    }

    pub fn of_plan(plan: Plan) -> Self {
        Self::of(&crate::tenants::plan_limits(plan))
    }

    /// When the system purges a node trashed at `at`.
    pub fn purge_after(&self, at: OffsetDateTime) -> OffsetDateTime {
        at + time::Duration::days(i64::from(self.admin_restore_days))
    }

    /// Whether only tenant admins may purge by hand (team plans).
    pub fn purge_needs_admin(&self) -> bool {
        self.admin_restore_days > self.trash_days
    }

    /// The oldest `trashed_at` that a caller sees and restores.
    pub fn oldest(&self, admin: bool, now: OffsetDateTime) -> OffsetDateTime {
        let days = if admin {
            self.admin_restore_days
        } else {
            self.trash_days
        };
        now - time::Duration::days(i64::from(days))
    }

    /// Checks that the caller may restore a node trashed at `at`.
    pub fn check_restore(
        &self,
        at: OffsetDateTime,
        admin: bool,
        now: OffsetDateTime,
    ) -> Result<()> {
        if at >= self.oldest(false, now) {
            return Ok(());
        }
        if at >= self.oldest(true, now) {
            if admin {
                return Ok(());
            }
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "the trash period of this node is over; only tenant admins can restore it",
                )
                .with_hint("ask a tenant admin to restore it"),
            ));
        }
        Err(node_not_found())
    }

    /// Checks that the caller may purge by hand.
    pub fn check_purge(&self, admin: bool) -> Result<()> {
        if self.purge_needs_admin() && !admin {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "on this plan only tenant admins can delete from the trash for good",
                )
                .with_hint("leave it in the trash; it is purged at the end of the trash period"),
            ));
        }
        Ok(())
    }
}

/// Whether the tenant role counts as a tenant admin for the trash.
pub fn is_admin(role: Option<MemberRole>) -> bool {
    role.is_some_and(|r| r >= MemberRole::Admin)
}

// ------------------------------------------------------------------ cursors

fn encode<T: Serialize>(prefix: &str, v: &T) -> Cursor {
    let json = serde_json::to_string(v).unwrap_or_default();
    Cursor(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{prefix}{json}")))
}

fn decode<T: for<'de> Deserialize<'de>>(prefix: &str, c: &Cursor) -> Result<T> {
    let bad = crate::paging::bad_cursor;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c.0.as_bytes())
        .map_err(|_| bad())?;
    let text = String::from_utf8(bytes).map_err(|_| bad())?;
    let json = text.strip_prefix(prefix).ok_or_else(bad)?;
    serde_json::from_str(json).map_err(|_| bad())
}

/// The position of a child in a child list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildKey {
    /// 0 for folders, 1 for other kinds (folders first by name).
    pub k: i32,
    /// The lower-case name.
    pub n: String,
    /// `updated_at` in Unix microseconds.
    pub t: i64,
    pub s: i64,
    pub i: Uuid,
}

impl ChildKey {
    pub fn of(n: &Node) -> Self {
        Self {
            k: i32::from(n.kind != NodeKind::Folder),
            n: super::name_key(&n.name),
            t: micros(n.updated_at),
            s: n.size_bytes,
            i: n.id.0,
        }
    }

    /// The order of a child list: by name (folders first), by `updated_at` (newest first) or
    /// by size (largest first); ties by ID.
    pub fn cmp(order: ChildOrder, a: &Self, b: &Self) -> std::cmp::Ordering {
        match order {
            ChildOrder::Name => (a.k, &a.n, a.i).cmp(&(b.k, &b.n, b.i)),
            ChildOrder::UpdatedAt => b.t.cmp(&a.t).then(a.i.cmp(&b.i)),
            ChildOrder::Size => b.s.cmp(&a.s).then(a.i.cmp(&b.i)),
        }
    }

    /// The cursor of an earlier release (tests: the lists refuse it).
    #[cfg(test)]
    pub fn cursor(&self) -> Cursor {
        encode("c1.", self)
    }
}

/// `t` in Unix microseconds (Postgres keeps microseconds).
pub fn micros(t: OffsetDateTime) -> i64 {
    (t.unix_timestamp_nanos() / 1000) as i64
}

/// The trash cursor of an earlier release (tests: the lists refuse it).
#[cfg(test)]
pub fn trash_cursor(at: OffsetDateTime, id: NodeId) -> Cursor {
    encode("t1.", &(micros(at), id.0))
}

/// An offset cursor (the template gallery, which everybody sees whole).
pub fn offset_cursor(offset: u64) -> Cursor {
    encode("o1.", &offset)
}

pub fn parse_offset_cursor(c: &Cursor) -> Result<u64> {
    decode("o1.", c)
}

/// The tag cursor of an earlier release (tests: the lists refuse it).
#[cfg(test)]
pub fn key_cursor(key: &str, id: Uuid) -> Cursor {
    encode("k1.", &(key, id))
}

// ------------------------------------------------------------------ journal data

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// The data of `node.created`.
pub fn created_data(n: &Node, copied_from: Option<NodeId>) -> Value {
    json!({
        "parent_id": n.parent_id,
        "name": n.name,
        "kind": n.kind,
        "type": n.node_type,
        "link_kind": n.link_kind,
        "link_target": n.link_target,
        "copied_from": copied_from,
    })
}

pub fn renamed_data(parent: Option<NodeId>, old: &str, new: &str) -> Value {
    json!({ "parent_id": parent, "old_name": old, "new_name": new })
}

pub fn moved_data(old_parent: NodeId, new_parent: NodeId, old: &str, new: &str) -> Value {
    json!({
        "old_parent_id": old_parent,
        "new_parent_id": new_parent,
        "old_name": old,
        "new_name": new,
    })
}

pub fn copied_data(source: NodeId, parent: NodeId, name: &str, count: usize) -> Value {
    json!({ "source_id": source, "parent_id": parent, "name": name, "node_count": count })
}

pub fn trashed_data(
    parent: Option<NodeId>,
    name: &str,
    count: usize,
    purge_after: OffsetDateTime,
) -> Value {
    json!({
        "parent_id": parent,
        "name": name,
        "subtree_count": count,
        "purge_after": rfc3339(purge_after),
    })
}

/// The `409` of a purge of expired trash for a root whose trash period is not over
/// ([`super::trash_sweep`]).
pub fn trash_period_not_over() -> Error {
    conflict(
        "the trash period of the node is not over",
        "the node stays in the trash until then",
    )
}

pub fn restored_data(parent: NodeId, old_parent: NodeId, name: &str) -> Value {
    json!({ "parent_id": parent, "old_parent_id": old_parent, "name": name })
}

pub fn purged_data(name: &str, count: usize, expired: bool) -> Value {
    json!({
        "name": name,
        "subtree_count": count,
        "reason": if expired { "expired" } else { "by_request" },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_names_keep_the_extension() {
        assert_eq!(numbered("plan.txt", NodeKind::File, 2), "plan (2).txt");
        assert_eq!(numbered("Garden", NodeKind::Folder, 3), "Garden (3)");
        assert_eq!(numbered("v1.2", NodeKind::Folder, 2), "v1.2 (2)");
        assert_eq!(numbered(".env", NodeKind::File, 2), ".env (2)");
        let long = "a".repeat(255);
        assert_eq!(numbered(&long, NodeKind::File, 2).chars().count(), 255);
    }

    #[test]
    fn pick_name_renames_or_fails() {
        let taken: HashSet<String> = ["plan.txt", "plan (2).txt"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            pick_name("Plan.TXT", NodeKind::File, OnConflict::Rename, &taken).unwrap(),
            "Plan (3).TXT"
        );
        assert!(pick_name("PLAN.txt", NodeKind::File, OnConflict::Fail, &taken).is_err());
        assert_eq!(
            pick_name("other", NodeKind::File, OnConflict::Fail, &taken).unwrap(),
            "other"
        );
    }

    /// Card ERASE-1: a service removes its unfinished node only while the journal still holds
    /// every entry of it.
    #[test]
    fn a_node_as_old_as_the_journal_is_not_discarded() {
        let ctx = Context {
            tenant: crate::ids::TenantId::new(),
            actor: crate::actor::Actor::user(UserId::new()),
            scope: None,
            idempotency_key: None,
        };
        let made = |days: i64| Node {
            id: NodeId::new(),
            tenant_id: ctx.tenant,
            parent_id: Some(NodeId::new()),
            name: "Unfinished".into(),
            kind: NodeKind::Typed,
            node_type: Some("issue".into()),
            link_kind: None,
            link_target: None,
            head_version: None,
            owner_id: UserId::new(),
            size_bytes: 0,
            revision: 1,
            trashed_at: None,
            created_at: crate::now() - time::Duration::days(days),
            updated_at: crate::now(),
            created_by: ctx.actor,
            updated_by: ctx.actor,
            my_role: None,
            my_can_share: None,
            editors_can_share: None,
            editors_can_share_effective: None,
        };
        assert!(check_discard(&made(0), &ctx, false).is_ok());
        assert!(check_discard(&made(88), &ctx, false).is_ok());
        assert!(check_discard(&made(90), &ctx, false).is_err());
    }

    #[test]
    fn cursors_round_trip() {
        let k = ChildKey {
            k: 1,
            n: "plan".into(),
            t: 5,
            s: 7,
            i: Uuid::now_v7(),
        };
        assert!(parse_offset_cursor(&k.cursor()).is_err());
        assert_eq!(parse_offset_cursor(&offset_cursor(42)).unwrap(), 42);
    }

    #[test]
    fn trash_windows() {
        let w = TrashWindows {
            trash_days: 30,
            admin_restore_days: 60,
        };
        let now = crate::now();
        assert!(w.check_restore(now, false, now).is_ok());
        let old = now - time::Duration::days(40);
        assert!(w.check_restore(old, false, now).is_err());
        assert!(w.check_restore(old, true, now).is_ok());
        assert!(
            w.check_restore(now - time::Duration::days(61), true, now)
                .is_err()
        );
        assert!(w.purge_needs_admin());
        assert!(w.check_purge(false).is_err());
    }
}
