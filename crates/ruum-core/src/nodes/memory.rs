//! In-memory node tree, for unit tests and for running without Docker.
//!
//! It follows the same rules as the Postgres store ([`super::rules`]) and passes the same
//! conformance suite. Relationships go straight to the engine (no outbox in memory); journal
//! entries go to the shared [`MemoryJournal`].
//!
//! The tenant store is set after construction ([`MemoryNodeStore::set_tenants`]): it gives the
//! plan (trash windows) and the tenant role of the caller (admins). Without it the store uses the
//! `personal` plan and treats nobody as a tenant admin.
//!
//! File content: the blobs and versions area sets the head version of a file with
//! [`MemoryNodeStore::set_head`], and copies content for `copyNode` through
//! [`MemoryNodeStore::set_content_copy`] ([`ContentCopy`]).
//!
//! Typed nodes: the store writes their `typed_nodes` rows (and manifest versions) and their hook
//! deliveries into the [`MemoryTypedNodeStore`] set with [`MemoryNodeStore::set_typed`], under
//! the write lock of the change, so a delivery exists exactly when its journal entry does.

use super::large::{Admission, LargeTurns};
use super::rules::{self, ChildKey, TrashWindows};
use super::*;
use crate::authz::{self, Authz, ObjectRef, Permission, RelationshipUpdate, tuples};
use crate::error::{Error, ErrorCode};
use crate::journal::memory::MemoryJournal;
use crate::journal::{EventType, NewEntry};
use crate::providers::store::{MemoryTypedNodeStore, NewDelivery, NewTypedNode};
use crate::providers::{DataCopy, HookKind};
use crate::tenants::{Plan, RootCreated, Tenant, TenantStore};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

#[derive(Clone, Debug)]
struct Row {
    /// The node without the caller fields.
    node: Node,
    trash_root: Option<NodeId>,
    purge_after: Option<OffsetDateTime>,
}

impl Row {
    /// Whether this is a root of the trash whose trash period is over ([`super::trash_sweep`]).
    fn trash_is_over(&self, now: OffsetDateTime, oldest: OffsetDateTime) -> bool {
        self.trash_root == Some(self.node.id)
            && self.purge_after.is_some_and(|t| t <= now)
            && self.node.trashed_at.is_some_and(|t| t < oldest)
    }
}

#[derive(Debug, Default)]
struct State {
    rows: HashMap<NodeId, Row>,
}

/// A change that a check must see before it is made ([`State::view_reaches`]).
#[derive(Default)]
struct Pending {
    /// New parents.
    parents: HashMap<NodeId, NodeId>,
    /// Trashed nodes that come back.
    revived: HashSet<NodeId>,
}

impl State {
    fn row(&self, tenant: TenantId, id: NodeId) -> Result<&Row> {
        self.rows
            .get(&id)
            .filter(|r| r.node.tenant_id == tenant)
            .ok_or_else(rules::node_not_found)
    }

    fn row_mut(&mut self, tenant: TenantId, id: NodeId) -> Result<&mut Row> {
        self.rows
            .get_mut(&id)
            .filter(|r| r.node.tenant_id == tenant)
            .ok_or_else(rules::node_not_found)
    }

    fn live(&self, tenant: TenantId, id: NodeId) -> Result<&Row> {
        self.row(tenant, id)
            .ok()
            .filter(|r| r.node.trashed_at.is_none())
            .ok_or_else(rules::node_not_found)
    }

    fn children(&self, tenant: TenantId, parent: NodeId) -> impl Iterator<Item = &Row> {
        self.rows
            .values()
            .filter(move |r| r.node.tenant_id == tenant && r.node.parent_id == Some(parent))
    }

    fn live_children(&self, tenant: TenantId, parent: NodeId) -> impl Iterator<Item = &Row> {
        self.children(tenant, parent)
            .filter(|r| r.node.trashed_at.is_none())
    }

    fn taken(&self, tenant: TenantId, parent: NodeId, except: Option<NodeId>) -> HashSet<String> {
        self.live_children(tenant, parent)
            .filter(|r| Some(r.node.id) != except)
            .map(|r| name_key(&r.node.name))
            .collect()
    }

    /// The node and its descendants, parents before children. With `live_only`, trashed
    /// descendants (and what is below them) are left out.
    fn subtree(&self, tenant: TenantId, root: NodeId, live_only: bool) -> Vec<NodeId> {
        let mut out = vec![root];
        let mut queue = VecDeque::from([root]);
        while let Some(p) = queue.pop_front() {
            let mut kids: Vec<&Row> = self
                .children(tenant, p)
                .filter(|r| !live_only || r.node.trashed_at.is_none())
                .collect();
            kids.sort_by_key(|r| r.node.id);
            for k in kids {
                out.push(k.node.id);
                queue.push_back(k.node.id);
            }
        }
        out
    }

    /// Distinct targets of member links in the subtree of `root` (live and trashed) whose target
    /// still exists in `tenant`. Fails with [`rules::too_many_member_links`] when the subtree
    /// holds more than `max` such links.
    fn subtree_member_targets(
        &self,
        tenant: TenantId,
        root: NodeId,
        max: usize,
    ) -> Result<HashSet<NodeId>> {
        let mut targets = HashSet::new();
        let mut count = 0usize;
        let mut queue = VecDeque::from([root]);
        while let Some(cur) = queue.pop_front() {
            if let Some(r) = self.rows.get(&cur).filter(|r| r.node.tenant_id == tenant)
                && let Some(tg) = rules::member_target(&r.node)
                && self.row(tenant, tg).is_ok()
            {
                count += 1;
                if count > max {
                    return Err(rules::too_many_member_links(max));
                }
                targets.insert(tg);
            }
            for k in self.children(tenant, cur) {
                queue.push_back(k.node.id);
            }
        }
        Ok(targets)
    }

    /// Whether a live member link in `folder` points at `target`.
    fn has_member_link(&self, tenant: TenantId, folder: NodeId, target: NodeId) -> bool {
        self.live_children(tenant, folder)
            .any(|r| rules::member_target(&r.node) == Some(target))
    }

    /// Whether the sweep of the expired trash may purge this root ([`super::trash_sweep`]): its trash
    /// period is over, and so is the period of everything inside it that went to the trash before it,
    /// on its own.
    fn purge_is_due(&self, root: &Row, now: OffsetDateTime, oldest: OffsetDateTime) -> bool {
        root.trash_is_over(now, oldest)
            && self
                .subtree(root.node.tenant_id, root.node.id, false)
                .iter()
                .filter_map(|n| self.rows.get(n))
                .all(|r| r.trash_root != Some(r.node.id) || r.trash_is_over(now, oldest))
    }

    /// Whether `goal` can be reached from `from` along the edges that the graph follows for
    /// `view` (`parent->view`, `collection->view`): from a node to its parent, and from the
    /// target of a live member link to the folder that holds the link. `pending` describes a
    /// change that is not made yet.
    fn view_reaches(
        &self,
        tenant: TenantId,
        from: NodeId,
        goal: NodeId,
        pending: &Pending,
    ) -> bool {
        let parent_of = |r: &Row| {
            pending
                .parents
                .get(&r.node.id)
                .copied()
                .or(r.node.parent_id)
        };
        let mut folders: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        for r in self.rows.values().filter(|r| r.node.tenant_id == tenant) {
            let live = r.node.trashed_at.is_none() || pending.revived.contains(&r.node.id);
            if let (true, Some(t), Some(p)) = (live, rules::member_target(&r.node), parent_of(r)) {
                folders.entry(t).or_default().push(p);
            }
        }
        let mut seen = HashSet::new();
        let mut stack = vec![from];
        while let Some(x) = stack.pop() {
            if x == goal {
                return true;
            }
            if !seen.insert(x) {
                continue;
            }
            if let Some(r) = self.rows.get(&x) {
                stack.extend(parent_of(r));
            }
            if let Some(f) = folders.get(&x) {
                stack.extend(f.iter().copied());
            }
        }
        false
    }

    /// Whether the new edges (`(a, b)`: the view of `a` follows `b`) close a loop in the state
    /// after the change `pending` (see [`rules::member_link_loop`]). The state before has no
    /// loop, so a new loop goes through a new edge.
    fn closes_view_loop(
        &self,
        tenant: TenantId,
        edges: &[(NodeId, NodeId)],
        pending: &Pending,
    ) -> bool {
        edges
            .iter()
            .any(|&(a, b)| a == b || self.view_reaches(tenant, b, a, pending))
    }

    fn ancestors(&self, tenant: TenantId, id: NodeId) -> Result<Vec<NodeId>> {
        let mut out = Vec::new();
        let mut cur = self.row(tenant, id)?.node.parent_id;
        while let Some(p) = cur {
            if out.contains(&p) || out.len() > 10_000 {
                return Err(Error::Internal("nodes: a cycle in the tree".into()));
            }
            out.push(p);
            cur = self.rows.get(&p).and_then(|r| r.node.parent_id);
        }
        out.reverse();
        Ok(out)
    }
}

/// The in-memory store.
pub struct MemoryNodeStore {
    authz: Arc<dyn Authz>,
    journal: Arc<MemoryJournal>,
    tenants: OnceLock<Arc<dyn TenantStore>>,
    content: OnceLock<Arc<dyn ContentCopy>>,
    typed: OnceLock<Arc<MemoryTypedNodeStore>>,
    hooks: OnceLock<Arc<dyn TypedHooks>>,
    publications: std::sync::RwLock<Option<Arc<dyn crate::publication::PublicationCleanup>>>,
    state: Mutex<State>,
    /// Held across a whole write, so the checks and the change of one write see one state.
    writes: Arc<tokio::sync::Mutex<()>>,
    /// The most trashed nodes one `list_trash_of_type` call checks (`rules::TRASH_SCAN_PAGE`).
    trash_scan_page: std::sync::atomic::AtomicUsize,
    /// The most member links checked when moving or restoring a subtree into another folder
    /// (`rules::MAX_MOVE_MEMBER_LINKS`).
    max_move_member_links: std::sync::atomic::AtomicUsize,
    /// The limit of large moves, restores and copies.
    large: LargeTurns,
    /// The key that seals paging cursors.
    cursor_key: std::sync::RwLock<[u8; 32]>,
    /// Tests only: the next typed node creation fails after the node is made (the step that
    /// reads the node back), as a Postgres row read after the commit can.
    #[cfg(test)]
    fail_after_create: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for MemoryNodeStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryNodeStore").finish_non_exhaustive()
    }
}

impl MemoryNodeStore {
    /// The store over the shared in-memory engine and journal (`Services::in_memory` builds
    /// them once).
    pub fn new(authz: Arc<dyn Authz>, journal: Arc<MemoryJournal>) -> Self {
        Self {
            authz,
            journal,
            tenants: OnceLock::new(),
            content: OnceLock::new(),
            typed: OnceLock::new(),
            hooks: OnceLock::new(),
            publications: std::sync::RwLock::new(None),
            state: Mutex::new(State::default()),
            writes: Arc::default(),
            trash_scan_page: std::sync::atomic::AtomicUsize::new(rules::TRASH_SCAN_PAGE),
            max_move_member_links: std::sync::atomic::AtomicUsize::new(
                rules::MAX_MOVE_MEMBER_LINKS,
            ),
            large: LargeTurns::default(),
            cursor_key: std::sync::RwLock::new(rand::random()),
            #[cfg(test)]
            fail_after_create: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Sets how many trashed nodes one `list_trash_of_type` call checks (at least 1; tests use
    /// a small page, card LIM-1).
    pub fn set_trash_scan_page(&self, n: usize) {
        self.trash_scan_page
            .store(n.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    /// Sets how many member links a move or restore into another folder checks (at least 1;
    /// tests use a small bound).
    pub fn set_max_move_member_links(&self, n: usize) {
        self.max_move_member_links
            .store(n.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    /// The limit of large moves, restores and copies ([`super::large`]).
    pub fn large_turns(&self) -> &LargeTurns {
        &self.large
    }

    fn max_move_links(&self) -> usize {
        self.max_move_member_links
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn cursor_key(&self) -> [u8; 32] {
        *self.cursor_key.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Tests only: the next typed node creation makes the node and then fails.
    #[cfg(test)]
    pub(crate) fn fail_next_create_after_commit(&self) {
        self.fail_after_create
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Sets the tenant store (plans and tenant roles). Only the first call counts.
    pub fn set_tenants(&self, tenants: Arc<dyn TenantStore>) {
        let _ = self.tenants.set(tenants);
    }

    /// Sets the content copy of the versions area, for copies of files with content. Only the
    /// first call counts.
    pub fn set_content_copy(&self, content: Arc<dyn ContentCopy>) {
        let _ = self.content.set(content);
    }

    /// Sets the store of the `typed_nodes` rows, for [`NodeStore::create_typed`]. Only the first
    /// call counts.
    pub fn set_typed(&self, typed: Arc<MemoryTypedNodeStore>) {
        let _ = self.typed.set(typed);
    }

    /// Sets the publication cleanup hook (card V-1a: moving out of a project, trashing or
    /// purging removes affected items from `project_publications` and deletes their tuples).
    pub fn set_publications(&self, publications: Arc<dyn crate::publication::PublicationCleanup>) {
        *self.publications.write().unwrap_or_else(|e| e.into_inner()) = Some(publications);
    }

    fn publications(&self) -> Option<Arc<dyn crate::publication::PublicationCleanup>> {
        self.publications
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Checks `if_revision` against a live node's revision and bumps it atomically under the
    /// state lock (for `updateProjectPublication` `If-Match`).
    pub(crate) fn bump_revision_if_matches(
        &self,
        ctx: &Context,
        id: NodeId,
        if_revision: Option<i64>,
    ) -> Result<i64> {
        let mut st = self.st();
        let row = st.live(ctx.tenant, id)?;
        rules::check_revision(&row.node, if_revision)?;
        let r = st.row_mut(ctx.tenant, id)?;
        touch(&mut r.node, ctx);
        Ok(r.node.revision)
    }

    /// Sets the head version and the size of a file (for the blobs and versions area: a new
    /// version, a restore). Bumps the revision; writes no journal entry (the caller writes
    /// `version.created` with the returned revision). No permission check.
    pub fn set_head(
        &self,
        ctx: &Context,
        id: NodeId,
        head: Option<VersionId>,
        size: i64,
    ) -> Result<Node> {
        self.set_head_if_revision(ctx, id, head, size, None)
    }

    /// [`Self::set_head`]; with `if_revision` only while that is the revision of the live node.
    pub fn set_head_if_revision(
        &self,
        ctx: &Context,
        id: NodeId,
        head: Option<VersionId>,
        size: i64,
        if_revision: Option<i64>,
    ) -> Result<Node> {
        let mut st = self.st();
        let row = st.row_mut(ctx.tenant, id)?;
        if if_revision.is_some() {
            if row.node.trashed_at.is_some() {
                return Err(Error::not_found("node"));
            }
            rules::check_revision(&row.node, if_revision)?;
        }
        if row.node.kind != NodeKind::File && row.node.kind != NodeKind::Typed {
            return Err(rules::invalid("only files and typed nodes have content"));
        }
        row.node.head_version = head;
        row.node.size_bytes = size.max(0);
        touch(&mut row.node, ctx);
        Ok(row.node.clone())
    }

    /// The node in any tenant, also a trashed one, without the caller fields and without a
    /// permission check. For tests and inspection only.
    pub fn peek(&self, id: NodeId) -> Option<Node> {
        self.st().rows.get(&id).map(|r| r.node.clone())
    }

    /// The live child of `parent` with this name (case-insensitive), without a permission
    /// check. For tests and inspection only.
    pub fn peek_child(&self, parent: NodeId, name: &str) -> Option<Node> {
        let name = name.to_lowercase();
        self.st()
            .rows
            .values()
            .find(|r| {
                r.node.parent_id == Some(parent)
                    && r.node.trashed_at.is_none()
                    && r.node.name.to_lowercase() == name
            })
            .map(|r| r.node.clone())
    }

    /// The live nodes of a tenant, without the caller fields (for search and tags).
    pub(crate) fn live_nodes(&self, tenant: TenantId) -> Vec<Node> {
        self.st()
            .rows
            .values()
            .filter(|r| r.node.tenant_id == tenant && r.node.trashed_at.is_none())
            .map(|r| r.node.clone())
            .collect()
    }

    /// The live node, without the caller fields and without a permission check.
    pub(crate) fn live_node(&self, tenant: TenantId, id: NodeId) -> Option<Node> {
        self.st().live(tenant, id).ok().map(|r| r.node.clone())
    }

    /// Whether the node exists, live or in the trash, without a permission check (for tags).
    pub(crate) fn has_node(&self, tenant: TenantId, id: NodeId) -> bool {
        self.st().row(tenant, id).is_ok()
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("nodes lock")
    }

    /// Sets the name of a node directly, bypassing `validate_name` (tests of nodes stored before a
    /// newer name rule).
    #[cfg(test)]
    pub(super) fn set_raw_name(&self, id: NodeId, name: String) {
        if let Some(r) = self.st().rows.get_mut(&id) {
            r.node.name = name;
        }
    }

    /// Sets the times of a root of the trash and of what went with it (for tests of the purge).
    #[cfg(test)]
    pub(super) fn set_trash_times(
        &self,
        root: NodeId,
        trashed_at: OffsetDateTime,
        purge_after: OffsetDateTime,
    ) {
        for r in self.st().rows.values_mut() {
            if r.trash_root == Some(root) {
                r.node.trashed_at = Some(trashed_at);
                r.purge_after = Some(purge_after);
            }
        }
    }

    fn hooks(&self) -> Option<&dyn TypedHooks> {
        self.hooks.get().map(|h| &**h)
    }

    /// Writes hook deliveries (card P-3). A store without the typed node store writes none.
    fn enqueue(&self, deliveries: Vec<NewDelivery>) -> Result<()> {
        let Some(typed) = self.typed.get() else {
            return Ok(());
        };
        for d in deliveries {
            typed.enqueue(d)?;
        }
        Ok(())
    }

    /// The deliveries of `hook` for the typed nodes among `ids`, from the journal entry
    /// `change` with `data`.
    fn deliveries_of(
        &self,
        st: &State,
        ctx: &Context,
        hook: HookKind,
        ids: &[NodeId],
        change: &ChangeInfo,
        data: &serde_json::Value,
    ) -> Vec<NewDelivery> {
        let refs: Vec<(NodeId, String)> = ids
            .iter()
            .filter_map(|n| st.rows.get(n).and_then(|r| typed::typed_ref(&r.node)))
            .collect();
        typed::deliveries(self.hooks(), ctx, hook, &refs, change.seq, change.at, data)
    }

    fn row(&self, tenant: TenantId, id: NodeId) -> Result<Row> {
        self.st().row(tenant, id).cloned()
    }

    fn live(&self, tenant: TenantId, id: NodeId) -> Result<Row> {
        self.st().live(tenant, id).cloned()
    }

    /// [`NodeStore::trash`] after its role check (also [`NodeStore::discard_created`], with
    /// `discard`: then, under the write lock, the node must still be untouched by anyone but
    /// `ctx.actor`: [`rules::check_discard`], nothing inside it, and no journal entry of the node
    /// by another actor, such as a grant, a share link or a tag).
    async fn trash_unchecked(
        &self,
        ctx: &Context,
        id: NodeId,
        if_revision: Option<i64>,
        discard: bool,
    ) -> Result<Written<Node>> {
        let row = self.row(ctx.tenant, id)?;
        if row.node.parent_id.is_none() {
            return Err(Error::Api(
                crate::error::ApiError::new(
                    crate::error::ErrorCode::PermissionDenied,
                    "the root folder cannot be trashed",
                )
                .with_hint("trash the nodes inside it"),
            ));
        }
        if row.node.trashed_at.is_some() {
            return Ok(Written {
                value: self.out(ctx, row.node).await?,
                change: no_change(ctx),
            });
        }
        let windows = self.windows(ctx.tenant).await?;
        let _w = self.writes.lock().await;
        let mut updates = Vec::new();
        let done = {
            let mut st = self.st();
            let row = st.row(ctx.tenant, id)?.clone();
            if discard {
                let has_children = st.children(ctx.tenant, id).next().is_some();
                rules::check_discard(&row.node, ctx, has_children)?;
                let touched = self
                    .journal
                    .entries(ctx.tenant)
                    .iter()
                    .any(|e| e.node_id == Some(id) && e.actor != ctx.actor);
                if touched {
                    return Err(rules::not_discardable());
                }
            }
            if row.node.trashed_at.is_some() {
                Err(row.node)
            } else {
                rules::check_revision(&row.node, if_revision)?;
                let now = crate::now();
                let purge_after = windows.purge_after(now);
                let ids = st.subtree(ctx.tenant, id, true);
                let mut links = Vec::new();
                for n in &ids {
                    let r = st.row_mut(ctx.tenant, *n)?;
                    r.node.trashed_at = Some(now);
                    r.trash_root = Some(id);
                    r.purge_after = Some(purge_after);
                    touch(&mut r.node, ctx);
                    if let (Some(t), Some(p)) = (rules::member_target(&r.node), r.node.parent_id) {
                        links.push((t, p));
                    }
                }
                for (t, p) in links {
                    if !st.has_member_link(ctx.tenant, p, t) {
                        updates.push(RelationshipUpdate::Delete(tuples::member_link(t, p)));
                    }
                }
                let node = st.row(ctx.tenant, id)?.node.clone();
                let data = rules::trashed_data(node.parent_id, &node.name, ids.len(), purge_after);
                let change = self.append(
                    ctx,
                    id,
                    Some(node.revision),
                    EventType::NodeTrashed,
                    data.clone(),
                )?;
                // Each typed node of the subtree gets its own `trashed` (decision 0004-18).
                let ds = self.deliveries_of(&st, ctx, HookKind::Trashed, &ids, &change, &data);
                self.enqueue(ds)?;
                Ok((node, change, ids))
            }
        };
        let (node, change, trashed_ids) = match done {
            Ok(v) => v,
            Err(node) => (node, no_change(ctx), Vec::new()),
        };
        if !trashed_ids.is_empty()
            && let Some(pubs) = self.publications()
        {
            updates.extend(pubs.on_trashed(ctx, &trashed_ids).await?);
        }
        self.relate(updates).await?;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn require(
        &self,
        ctx: &Context,
        id: NodeId,
        p: impl Into<Permission> + Send,
    ) -> Result<()> {
        authz::require(&*self.authz, self, ctx, id, p).await
    }

    async fn out(&self, ctx: &Context, node: Node) -> Result<Node> {
        let mut v = self.present(ctx, vec![node], None).await?;
        v.pop()
            .ok_or_else(|| Error::Internal("nodes: present".into()))
    }

    /// Fills the caller fields and `editors_can_share`, and keeps the nodes the caller sees with
    /// at least `min` (all of them when `min` is `None`). The in-memory sharing store keeps the
    /// node setting `editors_can_share` in the engine only, so it is read from there.
    pub(crate) async fn present(
        &self,
        ctx: &Context,
        mut items: Vec<Node>,
        min: Option<Role>,
    ) -> Result<Vec<Node>> {
        rules::decorate(&*self.authz, self, ctx, &mut items).await?;
        if let Some(min) = min {
            items.retain(|n| n.my_role.is_some_and(|r| r >= min));
        }
        for n in &mut items {
            let rels = self.authz.read(&ObjectRef::node(n.id)).await?;
            let has = |rel: &str| rels.iter().any(|r| r.relation == rel);
            n.editors_can_share = if has("editors_share_off") {
                Some(false)
            } else if has("editors_share_on") {
                Some(true)
            } else {
                None
            };
        }
        Ok(items)
    }

    async fn windows(&self, tenant: TenantId) -> Result<TrashWindows> {
        let plan = match self.tenants.get() {
            Some(t) => t.find(tenant).await?.plan,
            None => Plan::Personal,
        };
        Ok(TrashWindows::of_plan(plan))
    }

    async fn is_admin(&self, ctx: &Context) -> Result<bool> {
        let (Some(t), Some(user)) = (self.tenants.get(), ctx.actor.effective_user()) else {
            return Ok(false);
        };
        Ok(rules::is_admin(t.role_of(ctx.tenant, user).await?))
    }

    fn append(
        &self,
        ctx: &Context,
        node: NodeId,
        revision: Option<i64>,
        event: EventType,
        data: serde_json::Value,
    ) -> Result<ChangeInfo> {
        let e = self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(node),
                revision,
                event,
                data,
            },
        )?;
        // The commit of this store: what follows (the rights, the caller's view) can fail.
        crate::identity::idempotency::store_committed();
        Ok(ChangeInfo {
            seq: Some(e.seq),
            actor: ctx.actor,
            at: e.at,
        })
    }

    async fn relate(&self, updates: Vec<RelationshipUpdate>) -> Result<()> {
        if !updates.is_empty() {
            self.authz.write(updates).await?;
        }
        Ok(())
    }

    /// The trashed root, with its permission checked (`manage`), for restore and purge.
    async fn trashed_root(&self, ctx: &Context, id: NodeId) -> Result<Row> {
        let row = self.row(ctx.tenant, id)?;
        self.require(ctx, id, Role::Manage).await?;
        if row.node.trashed_at.is_none() {
            return Err(rules::conflict(
                "the node is not in the trash",
                "trash it first",
            ));
        }
        if row.trash_root != Some(id) {
            return Err(rules::conflict(
                "the node was trashed with a folder above it",
                "restore or purge the folder that was trashed (see GET /v1/trash)",
            ));
        }
        Ok(row)
    }

    /// Purges a trashed root and everything below it. With `expired`, only a root whose trash
    /// period is over ([`super::trash_sweep`]). The caller holds the write lock, so the list of nodes
    /// stays true until they go.
    pub(super) async fn purge_root(
        &self,
        ctx: &Context,
        id: NodeId,
        expired: bool,
    ) -> Result<ChangeInfo> {
        let now = crate::now();
        let oldest = if expired {
            Some(self.windows(ctx.tenant).await?.oldest(true, now))
        } else {
            None
        };
        let (ids, name, links, typed_nodes) = {
            let st = self.st();
            let row = st.row(ctx.tenant, id)?;
            // Restored between the caller's checks and the write lock (FILES-7).
            if row.trash_root != Some(id) {
                return Err(rules::conflict(
                    "the node is not a trashed root",
                    "read the trash again",
                ));
            }
            if oldest.is_some_and(|oldest| !st.purge_is_due(row, now, oldest)) {
                return Err(rules::trash_period_not_over());
            }
            let ids = st.subtree(ctx.tenant, id, false);
            let links: Vec<(NodeId, NodeId)> = ids
                .iter()
                .filter_map(|n| st.rows.get(n))
                .filter_map(|r| Some((rules::member_target(&r.node)?, r.node.parent_id?)))
                .collect();
            let typed_nodes: Vec<(NodeId, String)> = ids
                .iter()
                .filter_map(|n| st.rows.get(n).and_then(|r| typed::typed_ref(&r.node)))
                .collect();
            (ids, row.node.name.clone(), links, typed_nodes)
        };
        let mut updates = Vec::new();
        for n in &ids {
            for r in self.authz.read(&ObjectRef::node(*n)).await? {
                updates.push(RelationshipUpdate::Delete(r));
            }
        }
        let change = {
            let mut st = self.st();
            for n in &ids {
                st.rows.remove(n);
            }
            for (target, folder) in links {
                if !st.has_member_link(ctx.tenant, folder, target) {
                    updates.push(RelationshipUpdate::Delete(tuples::member_link(
                        target, folder,
                    )));
                }
            }
            let data = rules::purged_data(&name, ids.len(), expired);
            let change = self.append(ctx, id, None, EventType::NodePurged, data.clone())?;
            // Each typed node of the subtree gets its own `purged` (decision 0004-18). The
            // provider deletes the content; the typed node store forgets the row when the
            // delivery is delivered.
            self.enqueue(typed::deliveries(
                self.hooks(),
                ctx,
                HookKind::Purged,
                &typed_nodes,
                change.seq,
                change.at,
                &data,
            ))?;
            change
        };
        self.relate(updates).await?;
        if let Some(pubs) = self.publications() {
            pubs.on_purged(ctx.tenant, &ids);
        }
        // The versions of purged files go too, so garbage collection can free their chunks.
        if let Some(content) = self.content.get() {
            content.purged(&ids);
        }
        Ok(change)
    }
}

/// Bumps the revision and the `updated_*` fields of a node.
fn touch(node: &mut Node, ctx: &Context) {
    node.revision += 1;
    node.updated_at = crate::now();
    node.updated_by = ctx.actor;
}

#[async_trait]
impl crate::versions::HeadUpdate for MemoryNodeStore {
    async fn set_head_if_revision(
        &self,
        ctx: &Context,
        node: NodeId,
        version: VersionId,
        size_bytes: i64,
        if_revision: Option<i64>,
    ) -> Result<Node> {
        MemoryNodeStore::set_head_if_revision(
            self,
            ctx,
            node,
            Some(version),
            size_bytes,
            if_revision,
        )
    }
}

impl RootCreated for MemoryNodeStore {
    fn root_created(&self, tenant: &Tenant, owner: UserId) {
        let actor = Actor::user(owner);
        let node = Node {
            id: tenant.root_node_id,
            tenant_id: tenant.id,
            parent_id: None,
            name: ROOT_NAME.to_string(),
            kind: NodeKind::Folder,
            node_type: None,
            link_kind: None,
            link_target: None,
            head_version: None,
            owner_id: owner,
            size_bytes: 0,
            revision: 1,
            trashed_at: None,
            created_at: tenant.created_at,
            updated_at: tenant.created_at,
            created_by: actor,
            updated_by: actor,
            my_role: None,
            my_can_share: None,
            editors_can_share: None,
            editors_can_share_effective: None,
        };
        self.st().rows.insert(
            node.id,
            Row {
                node,
                trash_root: None,
                purge_after: None,
            },
        );
    }
}

impl MemoryNodeStore {
    /// [`NodeStore::create_typed`] (`typed_parent` false: the parent is a folder) and
    /// [`NodeStore::create_typed_child`] (`typed_parent` true: the parent is a typed node).
    async fn create_typed_in(
        &self,
        ctx: &Context,
        id: NodeId,
        req: NewTyped,
        typed_parent: bool,
        checked_owner: Option<UserId>,
    ) -> Result<Written<Node>> {
        let name = validate_name(&req.name)?;
        // A type's own operation that checked the right to create names the owner
        // ([`NodeStore::create_typed_checked`]); else the caller needs `edit` on the parent.
        let owner = match checked_owner {
            Some(o) => o,
            None => rules::owner_of(ctx)?,
        };
        let typed = self
            .typed
            .get()
            .cloned()
            .ok_or_else(|| Error::Internal("nodes: no typed node store".into()))?;
        if checked_owner.is_none() {
            self.require(ctx, req.parent_id, Role::Edit).await?;
        }
        let parent = self.live(ctx.tenant, req.parent_id)?;
        let want = if typed_parent {
            NodeKind::Typed
        } else {
            NodeKind::Folder
        };
        if parent.node.kind != want {
            return Err(rules::invalid(if typed_parent {
                "the parent is not a typed node"
            } else {
                "the parent is not a folder"
            }));
        }
        let (bytes, hash) = typed_manifest_bytes(&req.manifest);
        let _w = self.writes.lock().await;
        let (node, change) = {
            let mut st = self.st();
            st.live(ctx.tenant, req.parent_id)?;
            if st.rows.contains_key(&id) {
                // As the primary key of `nodes` refuses it in Postgres.
                return Err(Error::Internal("nodes: the node ID exists".into()));
            }
            let taken = st.taken(ctx.tenant, req.parent_id, None);
            let name = rules::pick_name(&name, NodeKind::Typed, req.on_conflict, &taken)?;
            let now = crate::now();
            let version = VersionId::new();
            let node = Node {
                id,
                tenant_id: ctx.tenant,
                parent_id: Some(req.parent_id),
                name,
                kind: NodeKind::Typed,
                node_type: Some(req.node_type.clone()),
                link_kind: None,
                link_target: None,
                head_version: Some(version),
                owner_id: owner,
                size_bytes: 0,
                revision: 1,
                trashed_at: None,
                created_at: now,
                updated_at: now,
                created_by: ctx.actor,
                updated_by: ctx.actor,
                my_role: None,
                my_can_share: None,
                editors_can_share: None,
                editors_can_share_effective: None,
            };
            // The `typed_nodes` row and the first manifest version, then the node: one unit.
            typed.insert(
                NewTypedNode {
                    tenant_id: ctx.tenant,
                    node_id: node.id,
                    provider: req.provider.clone(),
                    type_name: req.node_type.clone(),
                    desired_version: version,
                },
                req.manifest.clone(),
                ctx.actor.into(),
            )?;
            st.rows.insert(
                node.id,
                Row {
                    node: node.clone(),
                    trash_root: None,
                    purge_after: None,
                },
            );
            self.append(
                ctx,
                node.id,
                Some(node.revision),
                EventType::NodeCreated,
                rules::created_data(&node, None),
            )?;
            let change = self.append(
                ctx,
                node.id,
                Some(node.revision),
                EventType::VersionCreated,
                typed_version_created_data(version, None, bytes.len(), &hash),
            )?;
            (node, change)
        };
        self.relate(rules::created_tuples(&node)).await?;
        #[cfg(test)]
        if self
            .fail_after_create
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal(
                "test: the read after the node creation failed".into(),
            ));
        }
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }
}

impl MemoryNodeStore {
    /// The nodes that a copy of `id` makes, parents before children, or why it cannot be copied.
    fn sources_of_copy(&self, ctx: &Context, id: NodeId) -> Result<Vec<Node>> {
        let sources: Vec<Node> = {
            let st = self.st();
            // Broken links (the target was purged) are not copied; a copy does not descend
            // into a typed node (its branches stay behind, decision 0004-18).
            typed::copy_sources(
                st.subtree(ctx.tenant, id, true)
                    .iter()
                    .filter_map(|n| st.rows.get(n).map(|r| r.node.clone()))
                    .filter(|n| n.link_target.is_none_or(|t| st.row(ctx.tenant, t).is_ok()))
                    .collect(),
            )
        };
        if sources.first().is_none_or(|n| n.id != id) {
            return Err(rules::invalid(
                "the link target is gone; a broken link is not copied",
            ));
        }
        if sources.len() > rules::MAX_COPY_NODES {
            return Err(rules::invalid(format!(
                "a copy makes at most {} nodes",
                rules::MAX_COPY_NODES
            )));
        }
        Ok(sources)
    }
}

#[async_trait]
impl NodeStore for MemoryNodeStore {
    fn set_typed_hooks(&self, hooks: Arc<dyn TypedHooks>) {
        let _ = self.hooks.set(hooks);
    }

    fn set_cursor_key(&self, key: [u8; 32]) {
        *self.cursor_key.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    async fn root(&self, ctx: &Context) -> Result<Node> {
        let root = self
            .st()
            .rows
            .values()
            .find(|r| r.node.tenant_id == ctx.tenant && r.node.parent_id.is_none())
            .map(|r| r.node.clone())
            .ok_or_else(rules::node_not_found)?;
        // The root is not secret: a caller who cannot see it gets 403.
        match self.require(ctx, root.id, Role::View).await {
            Err(e) if rules::is_not_found(&e) => return Err(Error::permission_denied()),
            other => other?,
        }
        self.out(ctx, root).await
    }

    async fn create(&self, ctx: &Context, req: NewNode) -> Result<Written<Node>> {
        let name = validate_name(&req.name)?;
        let link = check_new_kind(&req)?;
        let owner = rules::owner_of(ctx)?;
        self.require(ctx, req.parent_id, Role::Edit).await?;
        let parent = self.live(ctx.tenant, req.parent_id)?;
        typed::check_parent(&parent.node, "the parent is not a folder")?;
        if let Some(l) = &link {
            self.live(ctx.tenant, l.target)?;
            let p = match l.kind {
                LinkKind::Shortcut => Permission::View,
                LinkKind::Member => Permission::Share,
            };
            self.require(ctx, l.target, p).await?;
        }
        let _w = self.writes.lock().await;
        let (node, change) = {
            let mut st = self.st();
            st.live(ctx.tenant, req.parent_id)?;
            if let Some(l) = link.as_ref().filter(|l| l.kind == LinkKind::Member)
                && st.closes_view_loop(
                    ctx.tenant,
                    &[(l.target, req.parent_id)],
                    &Pending::default(),
                )
            {
                return Err(rules::member_link_loop());
            }
            let taken = st.taken(ctx.tenant, req.parent_id, None);
            let name = rules::pick_name(&name, req.kind, req.on_conflict, &taken)?;
            let now = crate::now();
            let node = Node {
                id: NodeId::new(),
                tenant_id: ctx.tenant,
                parent_id: Some(req.parent_id),
                name,
                kind: req.kind,
                node_type: req.node_type.clone(),
                link_kind: link.as_ref().map(|l| l.kind),
                link_target: link.as_ref().map(|l| l.target),
                head_version: None,
                owner_id: owner,
                size_bytes: 0,
                revision: 1,
                trashed_at: None,
                created_at: now,
                updated_at: now,
                created_by: ctx.actor,
                updated_by: ctx.actor,
                my_role: None,
                my_can_share: None,
                editors_can_share: None,
                editors_can_share_effective: None,
            };
            st.rows.insert(
                node.id,
                Row {
                    node: node.clone(),
                    trash_root: None,
                    purge_after: None,
                },
            );
            let change = self.append(
                ctx,
                node.id,
                Some(node.revision),
                EventType::NodeCreated,
                rules::created_data(&node, None),
            )?;
            (node, change)
        };
        self.relate(rules::created_tuples(&node)).await?;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn create_typed(&self, ctx: &Context, req: NewTyped) -> Result<Written<Node>> {
        self.create_typed_in(ctx, NodeId::new(), req, false, None)
            .await
    }

    async fn create_typed_as(
        &self,
        ctx: &Context,
        id: NodeId,
        req: NewTyped,
    ) -> Result<Written<Node>> {
        self.create_typed_in(ctx, id, req, false, None).await
    }

    async fn create_typed_checked(
        &self,
        ctx: &Context,
        id: NodeId,
        req: NewTyped,
        owner: UserId,
    ) -> Result<Written<Node>> {
        self.create_typed_in(ctx, id, req, false, Some(owner)).await
    }

    async fn create_typed_child(&self, ctx: &Context, req: NewTyped) -> Result<Written<Node>> {
        self.create_typed_in(ctx, NodeId::new(), req, true, None)
            .await
    }

    async fn get(&self, ctx: &Context, id: NodeId) -> Result<Node> {
        let row = self.row(ctx.tenant, id)?;
        if row.node.trashed_at.is_some() {
            // The trash is for those who may restore.
            self.require(ctx, id, Role::Manage)
                .await
                .map_err(|e| match e {
                    Error::Api(_) => rules::node_not_found(),
                    other => other,
                })?;
        } else {
            self.require(ctx, id, Role::View).await?;
        }
        self.out(ctx, row.node).await
    }

    async fn get_by_path(&self, ctx: &Context, path: &str) -> Result<Node> {
        let names = split_path(path).map_err(|_| rules::node_not_found())?;
        let node = {
            let st = self.st();
            let mut cur = st
                .rows
                .values()
                .find(|r| r.node.tenant_id == ctx.tenant && r.node.parent_id.is_none())
                .ok_or_else(rules::node_not_found)?;
            for n in &names {
                let key = name_key(n);
                cur = st
                    .live_children(ctx.tenant, cur.node.id)
                    .find(|r| name_key(&r.node.name) == key)
                    .ok_or_else(rules::node_not_found)?;
            }
            cur.node.clone()
        };
        self.require(ctx, node.id, Role::View).await?;
        self.out(ctx, node).await
    }

    async fn list_children(
        &self,
        ctx: &Context,
        parent: NodeId,
        order: ChildOrder,
        page: PageRequest,
    ) -> Result<Page<Node>> {
        let key = self.cursor_key();
        let op = format!("listChildren:{}:{order:?}", parent.0.simple());
        let after = page
            .cursor
            .as_ref()
            .map(|c| crate::paging::open_value::<ChildKey>(&key, &op, ctx, c))
            .transpose()?;
        self.require(ctx, parent, Role::View).await?;
        let limit = page.limit() as usize;
        let mut rows: Vec<(ChildKey, Node)> = {
            let st = self.st();
            let p = st.live(ctx.tenant, parent)?;
            // A typed node lists the children its type makes (database branches, card P-3).
            if p.node.kind != NodeKind::Folder && !typed::is_typed(&p.node) {
                return Err(rules::invalid("the node is not a folder"));
            }
            st.live_children(ctx.tenant, parent)
                .map(|r| (ChildKey::of(&r.node), r.node.clone()))
                .collect()
        };
        rows.sort_by(|a, b| ChildKey::cmp(order, &a.0, &b.0));
        let rows_ref = &rows;
        let (pairs, next) = crate::paging::scan_page(
            limit,
            // Who sees the folder sees its children, so a full page never ends early.
            crate::paging::DEFAULT_SCAN_PAGE.max(limit + 1),
            after,
            |after: Option<ChildKey>, take| async move {
                let chunk: Vec<(ChildKey, Node)> = rows_ref
                    .iter()
                    .filter(|(k, _)| {
                        after
                            .as_ref()
                            .is_none_or(|a| ChildKey::cmp(order, k, a).is_gt())
                    })
                    .take(take)
                    .cloned()
                    .collect();
                Ok(chunk)
            },
            |(k, _): &(ChildKey, Node)| k.clone(),
            |batch| async move {
                let keys: HashMap<NodeId, ChildKey> =
                    batch.iter().map(|(k, n)| (n.id, k.clone())).collect();
                let nodes: Vec<Node> = batch.into_iter().map(|(_, n)| n).collect();
                let seen = self.present(ctx, nodes, Some(Role::View)).await?;
                Ok(seen
                    .into_iter()
                    .filter_map(|n| keys.get(&n.id).cloned().map(|k| (k, n)))
                    .collect::<Vec<(ChildKey, Node)>>())
            },
            |(k, _): &(ChildKey, Node)| k.clone(),
        )
        .await?;
        let items = pairs.into_iter().map(|(_, n)| n).collect();
        let next_cursor = next.map(|k| crate::paging::seal_value(&key, &op, ctx, &k));
        Ok(Page { items, next_cursor })
    }

    async fn rename(
        &self,
        ctx: &Context,
        id: NodeId,
        name: String,
        on_conflict: OnConflict,
        if_revision: Option<i64>,
    ) -> Result<Written<Node>> {
        let name = normalize_segment(&name)?;
        let current = self.live(ctx.tenant, id)?.node.name;
        self.require(ctx, id, Role::Edit).await?;
        let name = validate_name_of(&name, Some(&current))?;
        let _w = self.writes.lock().await;
        let done = {
            let mut st = self.st();
            let row = st.live(ctx.tenant, id)?.clone();
            let Some(parent) = row.node.parent_id else {
                return Err(rules::invalid("the root folder cannot be renamed"));
            };
            rules::check_revision(&row.node, if_revision)?;
            if row.node.name == name {
                Err(row.node)
            } else {
                let taken = st.taken(ctx.tenant, parent, Some(id));
                let name = rules::pick_name(&name, row.node.kind, on_conflict, &taken)?;
                let r = st.row_mut(ctx.tenant, id)?;
                let old = std::mem::replace(&mut r.node.name, name.clone());
                touch(&mut r.node, ctx);
                let node = r.node.clone();
                let data = rules::renamed_data(Some(parent), &old, &name);
                let change = self.append(
                    ctx,
                    id,
                    Some(node.revision),
                    EventType::NodeRenamed,
                    data.clone(),
                )?;
                let ds = self.deliveries_of(&st, ctx, HookKind::Renamed, &[id], &change, &data);
                self.enqueue(ds)?;
                Ok((node, change))
            }
        };
        let (node, change) = match done {
            Ok(v) => v,
            Err(node) => (node, no_change(ctx)),
        };
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn move_node(
        &self,
        ctx: &Context,
        id: NodeId,
        req: MoveRequest,
    ) -> Result<Written<Node>> {
        self.move_admitted(ctx, id, req, None).await
    }

    async fn move_admitted(
        &self,
        ctx: &Context,
        id: NodeId,
        req: MoveRequest,
        held: Option<&Admission>,
    ) -> Result<Written<Node>> {
        let wanted = req.name.as_deref().map(normalize_segment).transpose()?;
        let row = self.live(ctx.tenant, id)?;
        self.require(ctx, id, Role::Manage).await?;
        let wanted = wanted
            .map(|n| validate_name_of(&n, Some(&row.node.name)))
            .transpose()?;
        let Some(old_parent) = row.node.parent_id else {
            return Err(rules::invalid("the root folder cannot be moved"));
        };
        self.require(ctx, req.parent_id, Role::Edit).await?;
        let dest = self.live(ctx.tenant, req.parent_id)?;
        typed::check_parent(&dest.node, "the new parent is not a folder")?;
        // A child of a typed node (a database branch) stays with it (decision 0004-18).
        if old_parent != req.parent_id
            && self
                .row(ctx.tenant, old_parent)
                .is_ok_and(|p| typed::is_typed(&p.node))
        {
            return Err(typed::child_stays());
        }
        if req.parent_id == id
            || self
                .st()
                .ancestors(ctx.tenant, req.parent_id)?
                .contains(&id)
        {
            return Err(rules::invalid(
                "a folder cannot move into itself or its own subtree",
            ));
        }
        // Once before the work below, and again under the lock.
        rules::check_revision(&row.node, req.if_revision)?;
        let (checked_targets, _large) = if old_parent != req.parent_id {
            let targets =
                self.st()
                    .subtree_member_targets(ctx.tenant, id, self.max_move_links())?;
            let turn = self.large.take_in(ctx, held, targets.len())?;
            let list: Vec<NodeId> = targets.iter().copied().collect();
            rules::require_share_targets(&*self.authz, self, ctx, &list).await?;
            (targets, turn)
        } else {
            (HashSet::new(), None)
        };
        let _w = self.writes.lock().await;
        let mut updates = Vec::new();
        let done = {
            let mut st = self.st();
            let row = st.live(ctx.tenant, id)?.clone();
            st.live(ctx.tenant, req.parent_id)?;
            rules::check_revision(&row.node, req.if_revision)?;
            // The checks above and the tuples below depend on the old parent (AUTHZ-2).
            if row.node.parent_id != Some(old_parent) {
                return Err(rules::moved_meanwhile());
            }
            let now_targets = if old_parent != req.parent_id {
                let now_targets =
                    st.subtree_member_targets(ctx.tenant, id, self.max_move_links())?;
                if now_targets.iter().any(|tg| !checked_targets.contains(tg)) {
                    return Err(rules::moved_meanwhile());
                }
                now_targets
            } else {
                HashSet::new()
            };
            let wanted = wanted.unwrap_or_else(|| row.node.name.clone());
            if old_parent == req.parent_id && row.node.name == wanted {
                Err(row.node)
            } else {
                if old_parent != req.parent_id {
                    let mut edges = vec![(id, req.parent_id)];
                    edges.extend(rules::member_target(&row.node).map(|t| (t, req.parent_id)));
                    let pending = Pending {
                        parents: HashMap::from([(id, req.parent_id)]),
                        ..Pending::default()
                    };
                    if st.closes_view_loop(ctx.tenant, &edges, &pending) {
                        return Err(rules::member_link_loop());
                    }
                }
                let taken = st.taken(ctx.tenant, req.parent_id, Some(id));
                let name = rules::pick_name(&wanted, row.node.kind, req.on_conflict, &taken)?;
                let r = st.row_mut(ctx.tenant, id)?;
                r.node.parent_id = Some(req.parent_id);
                r.node.name = name.clone();
                touch(&mut r.node, ctx);
                let node = r.node.clone();
                if old_parent != req.parent_id {
                    updates.push(RelationshipUpdate::Delete(tuples::node_parent(
                        id, old_parent,
                    )));
                    updates.push(RelationshipUpdate::Touch(tuples::node_parent(
                        id,
                        req.parent_id,
                    )));
                    if let Some(t) = rules::member_target(&node) {
                        if !st.has_member_link(ctx.tenant, old_parent, t) {
                            updates.push(RelationshipUpdate::Delete(tuples::member_link(
                                t, old_parent,
                            )));
                        }
                        if now_targets.contains(&t) {
                            updates.push(RelationshipUpdate::Touch(tuples::member_link(
                                t,
                                req.parent_id,
                            )));
                        }
                    }
                }
                let data = rules::moved_data(old_parent, req.parent_id, &row.node.name, &name);
                let change = self.append(
                    ctx,
                    id,
                    Some(node.revision),
                    EventType::NodeMoved,
                    data.clone(),
                )?;
                let ds = self.deliveries_of(&st, ctx, HookKind::Moved, &[id], &change, &data);
                self.enqueue(ds)?;
                let moved_info = if old_parent != req.parent_id {
                    let sub = st.subtree(ctx.tenant, id, true);
                    let mut ancs = HashMap::with_capacity(sub.len());
                    for n in &sub {
                        ancs.insert(*n, st.ancestors(ctx.tenant, *n)?);
                    }
                    Some((sub, ancs))
                } else {
                    None
                };
                Ok((node, change, moved_info))
            }
        };
        let (node, change, moved_info) = match done {
            Ok(v) => v,
            Err(node) => (node, no_change(ctx), None),
        };
        if let (Some((sub, ancs)), Some(pubs)) = (moved_info, self.publications()) {
            updates.extend(pubs.on_moved(ctx, &sub, &ancs).await?);
        }
        self.relate(updates).await?;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn admit(&self, ctx: &Context, id: NodeId, work: LargeWork) -> Result<Admission> {
        let items = match work {
            LargeWork::Move => {
                self.row(ctx.tenant, id)?;
                self.require(ctx, id, Role::Manage).await?;
                self.st()
                    .subtree_member_targets(ctx.tenant, id, self.max_move_links())?
                    .len()
            }
            LargeWork::Copy => {
                self.live(ctx.tenant, id)?;
                self.require(ctx, id, Role::View).await?;
                self.sources_of_copy(ctx, id)?.len()
            }
        };
        self.large.admit(ctx, items)
    }

    async fn copy(&self, ctx: &Context, id: NodeId, req: CopyRequest) -> Result<Written<Node>> {
        self.copy_admitted(ctx, id, req, None).await
    }

    async fn copy_admitted(
        &self,
        ctx: &Context,
        id: NodeId,
        req: CopyRequest,
        held: Option<&Admission>,
    ) -> Result<Written<Node>> {
        self.copy_admitted_if_revision(ctx, id, req, held, None)
            .await
    }

    async fn copy_admitted_if_revision(
        &self,
        ctx: &Context,
        id: NodeId,
        req: CopyRequest,
        held: Option<&Admission>,
        if_revision: Option<i64>,
    ) -> Result<Written<Node>> {
        let wanted = req.name.as_deref().map(normalize_segment).transpose()?;
        let owner = rules::owner_of(ctx)?;
        let current = self.live(ctx.tenant, id)?.node.name;
        self.require(ctx, id, Role::View).await?;
        let wanted = wanted
            .map(|n| validate_name_of(&n, Some(&current)))
            .transpose()?;
        self.require(ctx, req.parent_id, Role::Edit).await?;
        let dest = self.live(ctx.tenant, req.parent_id)?;
        typed::check_parent(&dest.node, "the new parent is not a folder")?;
        if req.parent_id == id
            || self
                .st()
                .ancestors(ctx.tenant, req.parent_id)?
                .contains(&id)
        {
            return Err(rules::invalid(
                "a folder cannot be copied into itself or its own subtree",
            ));
        }
        let sources = self.sources_of_copy(ctx, id)?;
        let _large = self.large.take_in(ctx, held, sources.len())?;
        let content = self.content.get().cloned();
        if content.is_none()
            && sources
                .iter()
                .any(|n| n.kind == NodeKind::File && n.head_version.is_some())
        {
            // A store without the versions area (`set_content_copy`; `Services::in_memory` sets
            // it) cannot copy content.
            return Err(Error::not_implemented("copying file content in memory"));
        }
        // Typed nodes (card P-3): each copy is a new typed node of the same provider, with the
        // data that the caller may have (decision 0004-7), after the rules for a new typed node.
        let mut copies: HashMap<NodeId, (String, DataCopy, serde_json::Value)> = HashMap::new();
        if sources.iter().any(typed::is_typed) {
            let (Some(hooks), Some(store)) = (self.hooks.get().cloned(), self.typed.get()) else {
                return Err(typed::copy_not_available());
            };
            for src in sources.iter().filter(|n| typed::is_typed(n)) {
                let type_name = src.node_type.clone().unwrap_or_default();
                let provider = hooks
                    .provider_for(&type_name, HookKind::Copied)
                    .ok_or_else(typed::copy_not_available)?;
                hooks.check_new_typed(ctx, &type_name).await?;
                let manifest = src
                    .head_version
                    .and_then(|v| store.manifest(ctx.tenant, v))
                    .ok_or_else(|| {
                        Error::Internal("nodes: a typed node without its manifest".into())
                    })?;
                let data = typed::copy_data(&*self.authz, self, ctx, src.id).await?;
                copies.insert(src.id, (provider, data, manifest));
            }
        }
        // Member links stay member links only where the caller may share the target.
        let targets: Vec<NodeId> = sources.iter().filter_map(rules::member_target).collect();
        let views = rules::caller_view(&*self.authz, self, ctx, &targets).await?;
        let shares: HashSet<NodeId> = targets
            .iter()
            .zip(&views)
            .filter(|(_, v)| v.can_share)
            .map(|(t, _)| *t)
            .collect();
        // The plan counts of the typed copies (card LIMITS-3, T-319): the limit lock of the
        // tenant, before the write lock (the order of a create), kept until the copies are
        // written.
        let limits = match self.hooks.get() {
            Some(hooks) if !copies.is_empty() => {
                let typed: Vec<Node> = sources
                    .iter()
                    .filter(|n| typed::is_typed(n))
                    .cloned()
                    .collect();
                hooks.admit_copies(ctx, &typed).await?
            }
            _ => None,
        };

        let _w = self.writes.lock().await;
        let now = crate::now();
        let mut map: HashMap<NodeId, NodeId> = HashMap::new();
        let mut made: Vec<(Node, NodeId)> = Vec::new();
        {
            let mut st = self.st();
            if if_revision.is_some() {
                let src = st.live(ctx.tenant, id)?;
                rules::check_revision(&src.node, if_revision)?;
            }
            st.live(ctx.tenant, req.parent_id)?;
            let taken = st.taken(ctx.tenant, req.parent_id, None);
            let root_name = rules::pick_name(
                &wanted.unwrap_or_else(|| sources[0].name.clone()),
                sources[0].kind,
                req.on_conflict,
                &taken,
            )?;
            // A copied member link makes its target depend on the copy, which is inside the
            // new parent: a loop when the new parent's view already follows the target. Such
            // links are copied as shortcuts (`rules::member_link_loop`).
            let loops: HashSet<NodeId> = targets
                .iter()
                .copied()
                .filter(|t| {
                    st.closes_view_loop(ctx.tenant, &[(*t, req.parent_id)], &Pending::default())
                })
                .collect();
            for (i, src) in sources.iter().enumerate() {
                let new_id = NodeId::new();
                map.insert(src.id, new_id);
                let parent = if i == 0 {
                    req.parent_id
                } else {
                    *src.parent_id
                        .and_then(|p| map.get(&p))
                        .ok_or_else(|| Error::Internal("nodes: copy without the parent".into()))?
                };
                let link_kind = match (src.link_kind, src.link_target) {
                    (Some(LinkKind::Member), Some(t))
                        if !shares.contains(&t) || loops.contains(&t) =>
                    {
                        Some(LinkKind::Shortcut)
                    }
                    (k, _) => k,
                };
                let node = Node {
                    id: new_id,
                    tenant_id: ctx.tenant,
                    parent_id: Some(parent),
                    name: if i == 0 {
                        root_name.clone()
                    } else {
                        src.name.clone()
                    },
                    kind: src.kind,
                    node_type: src.node_type.clone(),
                    link_kind,
                    link_target: src.link_target,
                    head_version: None,
                    owner_id: owner,
                    size_bytes: src.size_bytes,
                    revision: 1,
                    trashed_at: None,
                    created_at: now,
                    updated_at: now,
                    created_by: ctx.actor,
                    updated_by: ctx.actor,
                    my_role: None,
                    my_can_share: None,
                    editors_can_share: None,
                    editors_can_share_effective: None,
                };
                st.rows.insert(
                    new_id,
                    Row {
                        node: node.clone(),
                        trash_root: None,
                        purge_after: None,
                    },
                );
                made.push((node, src.id));
            }
        }
        let mut updates = Vec::new();
        let mut entries: HashMap<NodeId, (ChangeInfo, serde_json::Value)> = HashMap::new();
        for (node, src) in made.iter().skip(1) {
            let data = rules::created_data(node, Some(*src));
            let c = self.append(
                ctx,
                node.id,
                Some(node.revision),
                EventType::NodeCreated,
                data.clone(),
            )?;
            entries.insert(node.id, (c, data));
        }
        let root = made[0].0.clone();
        let root_data = rules::copied_data(id, req.parent_id, &root.name, made.len());
        let change = self.append(
            ctx,
            root.id,
            Some(root.revision),
            EventType::NodeCopied,
            root_data.clone(),
        )?;
        entries.insert(root.id, (change.clone(), root_data));
        for (node, _) in &made {
            updates.extend(rules::created_tuples(node));
        }
        // Typed copies: the manifest version, the `typed_nodes` row (provisioning), the
        // `version.created` entry and the `copied` delivery, one unit per copy.
        if let (Some(hooks), Some(store)) = (self.hooks.get().cloned(), self.typed.get()) {
            for (src, (node, _)) in sources.iter().zip(made.iter()) {
                let Some((provider, data, manifest)) = copies.get(&src.id) else {
                    continue;
                };
                let version = VersionId::new();
                let (bytes, hash) = typed_manifest_bytes(manifest);
                store.insert(
                    NewTypedNode {
                        tenant_id: ctx.tenant,
                        node_id: node.id,
                        provider: provider.clone(),
                        type_name: node.node_type.clone().unwrap_or_default(),
                        desired_version: version,
                    },
                    manifest.clone(),
                    ctx.actor.into(),
                )?;
                {
                    let mut st = self.st();
                    let r = st.row_mut(ctx.tenant, node.id)?;
                    r.node.head_version = Some(version);
                }
                self.append(
                    ctx,
                    node.id,
                    Some(node.revision),
                    EventType::VersionCreated,
                    typed_version_created_data(version, None, bytes.len(), &hash),
                )?;
                let (entry, entry_data) = entries
                    .get(&node.id)
                    .ok_or_else(|| Error::Internal("nodes: a copy without its entry".into()))?;
                if let Some(seq) = entry.seq
                    && let Some(d) = typed::delivery(
                        &*hooks,
                        ctx,
                        HookKind::Copied,
                        src.id,
                        node.node_type.as_deref().unwrap_or_default(),
                        seq,
                        entry.at,
                        entry_data,
                        Some((node.id, *data)),
                    )
                {
                    store.enqueue(d)?;
                }
            }
        }
        self.relate(updates).await?;
        // The typed copies count from here (card LIMITS-3): the lock may go.
        drop(limits);
        // The content after the node entries: each copied file gets one version with the head
        // of its source (shared chunks) and its own `version.created` entry.
        if let Some(content) = content {
            for (src, (node, _)) in sources.iter().zip(made.iter()) {
                if src.kind == NodeKind::File && src.head_version.is_some() {
                    let head = content.copy_head(ctx, src, node.id).await?;
                    let mut st = self.st();
                    let r = st.row_mut(ctx.tenant, node.id)?;
                    r.node.head_version = head;
                }
            }
        }
        let root = self.row(ctx.tenant, root.id)?.node;
        Ok(Written {
            value: self.out(ctx, root).await?,
            change,
        })
    }

    async fn trash(
        &self,
        ctx: &Context,
        id: NodeId,
        if_revision: Option<i64>,
    ) -> Result<Written<Node>> {
        #[cfg(test)]
        rules::busy_for_test()?;
        self.row(ctx.tenant, id)?;
        self.require(ctx, id, Role::Manage).await?;
        self.trash_unchecked(ctx, id, if_revision, false).await
    }

    async fn discard_created(&self, ctx: &Context, id: NodeId) -> Result<()> {
        #[cfg(test)]
        rules::busy_for_test()?;
        let row = self.row(ctx.tenant, id)?;
        // A discard of this actor that stopped between its trash and its purge goes on.
        if rules::discard_stopped_after_trash(&row.node, row.trash_root, ctx) {
            let _w = self.writes.lock().await;
            let now = self.row(ctx.tenant, id)?;
            if !rules::discard_stopped_after_trash(&now.node, now.trash_root, ctx) {
                return Err(rules::not_discardable());
            }
            self.purge_root(ctx, id, false).await?;
            return Ok(());
        }
        let has_children = self.st().children(ctx.tenant, id).next().is_some();
        rules::check_discard(&row.node, ctx, has_children)?;
        // The revision read here: a change in between refuses the trash (`412`), and a node
        // that someone else trashed in between is not purged here.
        let trashed = self
            .trash_unchecked(ctx, id, Some(row.node.revision), true)
            .await?;
        if trashed.change.seq.is_none() {
            return Err(rules::not_discardable());
        }
        // Under the write lock: still the trash root of this discard, not restored (and trashed
        // again) by someone in between.
        let _w = self.writes.lock().await;
        let now = self.row(ctx.tenant, id)?;
        if now.trash_root != Some(id) || now.node.updated_by != ctx.actor {
            return Err(rules::not_discardable());
        }
        self.purge_root(ctx, id, false).await?;
        Ok(())
    }

    async fn restore(
        &self,
        ctx: &Context,
        id: NodeId,
        req: RestoreRequest,
    ) -> Result<Written<Node>> {
        let row = self.trashed_root(ctx, id).await?;
        let windows = self.windows(ctx.tenant).await?;
        let admin = self.is_admin(ctx).await?;
        let at = row.node.trashed_at.unwrap_or_else(crate::now);
        windows.check_restore(at, admin, crate::now())?;
        rules::check_revision(&row.node, req.if_revision)?;
        let old_parent = row
            .node
            .parent_id
            .ok_or_else(|| Error::Internal("nodes: a trashed root".into()))?;
        let dest = match req.parent_id {
            Some(p) => {
                self.require(ctx, p, Role::Edit).await?;
                let d = self.live(ctx.tenant, p)?;
                typed::check_parent(&d.node, "the new parent is not a folder")?;
                if p != old_parent
                    && self
                        .row(ctx.tenant, old_parent)
                        .is_ok_and(|o| typed::is_typed(&o.node))
                {
                    return Err(typed::child_stays());
                }
                p
            }
            None => {
                if self.live(ctx.tenant, old_parent).is_err() {
                    return Err(rules::conflict(
                        "the old parent folder is gone or in the trash",
                        "restore it into another folder: send parent_id",
                    ));
                }
                old_parent
            }
        };
        let (checked_targets, _large) = if dest != old_parent {
            let targets =
                self.st()
                    .subtree_member_targets(ctx.tenant, id, self.max_move_links())?;
            let turn = self.large.take(ctx, targets.len())?;
            let list: Vec<NodeId> = targets.iter().copied().collect();
            rules::require_share_targets(&*self.authz, self, ctx, &list).await?;
            (targets, turn)
        } else {
            (HashSet::new(), None)
        };
        let _w = self.writes.lock().await;
        let mut updates = Vec::new();
        let (node, change) = {
            let mut st = self.st();
            let row = st.row(ctx.tenant, id)?.clone();
            if row.trash_root != Some(id) {
                return Err(rules::conflict(
                    "the node is not in the trash",
                    "read it again",
                ));
            }
            if row.node.parent_id != Some(old_parent) {
                return Err(rules::moved_meanwhile());
            }
            if dest != old_parent {
                let now_targets =
                    st.subtree_member_targets(ctx.tenant, id, self.max_move_links())?;
                if now_targets.iter().any(|tg| !checked_targets.contains(tg)) {
                    return Err(rules::moved_meanwhile());
                }
            }
            st.live(ctx.tenant, dest)?;
            let taken = st.taken(ctx.tenant, dest, Some(id));
            let name = rules::pick_name(&row.node.name, row.node.kind, req.on_conflict, &taken)?;
            let members: Vec<NodeId> = st
                .subtree(ctx.tenant, id, false)
                .into_iter()
                .filter(|n| st.rows.get(n).is_some_and(|r| r.trash_root == Some(id)))
                .collect();
            let pending = Pending {
                parents: HashMap::from([(id, dest)]),
                revived: members.iter().copied().collect(),
            };
            let mut edges = vec![(id, dest)];
            for n in &members {
                if let Some(r) = st.rows.get(n)
                    && let Some(t) = rules::member_target(&r.node)
                {
                    let folder = if *n == id {
                        Some(dest)
                    } else {
                        r.node.parent_id
                    };
                    edges.extend(folder.map(|f| (t, f)));
                }
            }
            if st.closes_view_loop(ctx.tenant, &edges, &pending) {
                return Err(rules::member_link_loop());
            }
            for n in &members {
                let r = st.row_mut(ctx.tenant, *n)?;
                r.node.trashed_at = None;
                r.trash_root = None;
                r.purge_after = None;
                touch(&mut r.node, ctx);
            }
            let r = st.row_mut(ctx.tenant, id)?;
            r.node.parent_id = Some(dest);
            r.node.name = name.clone();
            let node = r.node.clone();
            if dest != old_parent {
                updates.push(RelationshipUpdate::Delete(tuples::node_parent(
                    id, old_parent,
                )));
                updates.push(RelationshipUpdate::Touch(tuples::node_parent(id, dest)));
            }
            for n in &members {
                let Some(r) = st.rows.get(n) else { continue };
                if let (Some(t), Some(p)) = (rules::member_target(&r.node), r.node.parent_id)
                    && st.row(ctx.tenant, t).is_ok()
                {
                    updates.push(RelationshipUpdate::Touch(tuples::member_link(t, p)));
                }
            }
            if dest != old_parent
                && let Some(t) = rules::member_target(&node)
                && !st.has_member_link(ctx.tenant, old_parent, t)
            {
                updates.push(RelationshipUpdate::Delete(tuples::member_link(
                    t, old_parent,
                )));
            }
            let data = rules::restored_data(dest, old_parent, &name);
            let change = self.append(
                ctx,
                id,
                Some(node.revision),
                EventType::NodeRestored,
                data.clone(),
            )?;
            let ds = self.deliveries_of(&st, ctx, HookKind::Restored, &members, &change, &data);
            self.enqueue(ds)?;
            (node, change)
        };
        self.relate(updates).await?;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn list_trash(&self, ctx: &Context, all: bool, page: PageRequest) -> Result<Page<Node>> {
        let key = self.cursor_key();
        let op = if all { "listTrash:all" } else { "listTrash" };
        let after = page
            .cursor
            .as_ref()
            .map(|c| crate::paging::open_value::<(i64, uuid::Uuid)>(&key, op, ctx, c))
            .transpose()?;
        let admin = self.is_admin(ctx).await?;
        if all && !admin {
            return Err(Error::Api(
                crate::error::ApiError::new(
                    crate::error::ErrorCode::PermissionDenied,
                    "only tenant admins can list the whole trash (all=true)",
                )
                .with_hint("leave out all=true"),
            ));
        }
        let windows = self.windows(ctx.tenant).await?;
        let oldest = windows.oldest(all, crate::now());
        let limit = page.limit() as usize;
        let budget = self
            .trash_scan_page
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut rows: Vec<Node> = self
            .st()
            .rows
            .values()
            .filter(|r| r.node.tenant_id == ctx.tenant && r.trash_root == Some(r.node.id))
            .filter(|r| r.node.trashed_at.is_some_and(|t| t >= oldest))
            .map(|r| r.node.clone())
            .collect();
        let sort_key = |n: &Node| {
            (
                std::cmp::Reverse(rules::micros(n.trashed_at.unwrap_or(n.updated_at))),
                n.id.0,
            )
        };
        let pos = |n: &Node| (rules::micros(n.trashed_at.unwrap_or(n.updated_at)), n.id.0);
        rows.sort_by_key(sort_key);
        let rows_ref = &rows;
        let (items, next) = crate::paging::scan_page(
            limit,
            budget,
            after,
            |after: Option<(i64, uuid::Uuid)>, take| async move {
                let chunk: Vec<Node> = rows_ref
                    .iter()
                    .filter(|n| after.is_none_or(|(t, i)| sort_key(n) > (std::cmp::Reverse(t), i)))
                    .take(take)
                    .cloned()
                    .collect();
                Ok(chunk)
            },
            pos,
            |batch| async move { self.present(ctx, batch, Some(Role::Manage)).await },
            pos,
        )
        .await?;
        let next_cursor = next.map(|p| crate::paging::seal_value(&key, op, ctx, &p));
        Ok(Page { items, next_cursor })
    }

    async fn list_trash_of_type(
        &self,
        ctx: &Context,
        node_type: &str,
        all: bool,
        page: PageRequest,
    ) -> Result<Page<TrashedNode>> {
        let key = self.cursor_key();
        let op = format!("listTrashOfType:{all}:{}", node_type.to_lowercase());
        let after = page
            .cursor
            .as_ref()
            .map(|c| crate::paging::open_value::<(i64, uuid::Uuid)>(&key, &op, ctx, c))
            .transpose()?;
        let admin = self.is_admin(ctx).await?;
        if all && !admin {
            return Err(Error::Api(
                crate::error::ApiError::new(
                    crate::error::ErrorCode::PermissionDenied,
                    "only tenant admins can list the whole trash (all=true)",
                )
                .with_hint("leave out all=true"),
            ));
        }
        let windows = self.windows(ctx.tenant).await?;
        let oldest = windows.oldest(all, crate::now());
        let limit = page.limit() as usize;
        let wanted = node_type.to_lowercase();
        let mut rows: Vec<(Node, NodeId)> = self
            .st()
            .rows
            .values()
            .filter(|r| r.node.tenant_id == ctx.tenant)
            .filter(|r| r.node.kind == NodeKind::Typed)
            .filter(|r| r.node.trashed_at.is_some_and(|t| t >= oldest))
            .filter(|r| {
                r.node
                    .node_type
                    .as_ref()
                    .is_some_and(|t| t.to_lowercase() == wanted)
            })
            .filter_map(|r| r.trash_root.map(|root| (r.node.clone(), root)))
            .collect();
        let sort_key = |n: &Node| {
            (
                std::cmp::Reverse(rules::micros(n.trashed_at.unwrap_or(n.updated_at))),
                n.id.0,
            )
        };
        rows.sort_by_key(|(n, _)| sort_key(n));
        let budget = self
            .trash_scan_page
            .load(std::sync::atomic::Ordering::Relaxed);
        let rows_ref = &rows;
        let (items, next) = crate::paging::scan_page(
            limit,
            budget,
            after,
            |after: Option<(i64, uuid::Uuid)>, take| async move {
                let chunk: Vec<(Node, NodeId)> = rows_ref
                    .iter()
                    .filter(|(n, _)| {
                        after.is_none_or(|(t, i)| sort_key(n) > (std::cmp::Reverse(t), i))
                    })
                    .take(take)
                    .cloned()
                    .collect();
                Ok(chunk)
            },
            |(n, _): &(Node, NodeId)| (rules::micros(n.trashed_at.unwrap_or(n.updated_at)), n.id.0),
            |batch| async move { rules::managed_in_root(&*self.authz, self, ctx, batch).await },
            |t: &TrashedNode| {
                (
                    rules::micros(t.node.trashed_at.unwrap_or(t.node.updated_at)),
                    t.node.id.0,
                )
            },
        )
        .await?;
        let next_cursor = next.map(|p| crate::paging::seal_value(&key, &op, ctx, &p));
        Ok(Page { items, next_cursor })
    }

    async fn purge(&self, ctx: &Context, id: NodeId) -> Result<Written<()>> {
        self.trashed_root(ctx, id).await?;
        let windows = self.windows(ctx.tenant).await?;
        windows.check_purge(self.is_admin(ctx).await?)?;
        let _w = self.writes.lock().await;
        let change = self.purge_root(ctx, id, false).await?;
        Ok(Written { value: (), change })
    }

    async fn empty_trash(&self, ctx: &Context) -> Result<(u32, Option<ChangeInfo>)> {
        let windows = self.windows(ctx.tenant).await?;
        let admin = self.is_admin(ctx).await?;
        if windows.check_purge(admin).is_err() {
            return Ok((0, None));
        }
        let oldest = windows.oldest(admin, crate::now());
        let roots: Vec<NodeId> = self
            .st()
            .rows
            .values()
            .filter(|r| r.node.tenant_id == ctx.tenant && r.trash_root == Some(r.node.id))
            .filter(|r| r.node.trashed_at.is_some_and(|t| t >= oldest))
            .map(|r| r.node.id)
            .collect();
        let views = rules::caller_view(&*self.authz, self, ctx, &roots).await?;
        let _w = self.writes.lock().await;
        let mut count = 0;
        let mut last = None;
        for (id, v) in roots.iter().zip(views) {
            if v.role != Some(Role::Manage) {
                continue;
            }
            match self.purge_root(ctx, *id, false).await {
                Ok(c) => {
                    count += 1;
                    last = Some(c);
                }
                // Gone or restored meanwhile.
                Err(Error::Api(e))
                    if matches!(
                        e.code,
                        crate::error::ErrorCode::NotFound | crate::error::ErrorCode::Conflict
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok((count, last))
    }

    async fn purge_expired(
        &self,
        tenant: TenantId,
        limit: usize,
        dry_run: bool,
    ) -> Result<super::trash_sweep::ExpiredTrash> {
        let ctx = super::trash_sweep::context(tenant);
        let now = crate::now();
        let oldest = self.windows(tenant).await?.oldest(true, now);
        let (roots, mut report) = {
            let st = self.st();
            let mut due: Vec<(Option<OffsetDateTime>, NodeId)> = st
                .rows
                .values()
                .filter(|r| r.node.tenant_id == tenant && st.purge_is_due(r, now, oldest))
                .map(|r| (r.purge_after, r.node.id))
                .collect();
            due.sort();
            let roots: Vec<NodeId> = due.into_iter().map(|(_, id)| id).collect();
            let set: HashSet<NodeId> = roots.iter().copied().collect();
            let mut report = super::trash_sweep::ExpiredTrash {
                due: roots.len() as u64,
                ..Default::default()
            };
            for r in st.rows.values() {
                if r.trash_root.is_some_and(|t| set.contains(&t)) {
                    report.nodes += 1;
                    report.bytes += r.node.size_bytes;
                }
            }
            (roots, report)
        };
        if dry_run {
            return Ok(report);
        }
        for root in roots.into_iter().take(limit) {
            let _w = self.writes.lock().await;
            match self.purge_root(&ctx, root, true).await {
                Ok(_) => report.purged += 1,
                Err(Error::Api(e))
                    if matches!(e.code, ErrorCode::NotFound | ErrorCode::Conflict) => {}
                Err(_) => report.failed += 1,
            }
        }
        Ok(report)
    }

    async fn path_of(&self, ctx: &Context, id: NodeId) -> Result<String> {
        let (chain, names): (Vec<NodeId>, HashMap<NodeId, String>) = {
            let st = self.st();
            let mut chain = st.ancestors(ctx.tenant, id)?;
            chain.push(id);
            let names = chain
                .iter()
                .filter_map(|n| st.rows.get(n).map(|r| (*n, r.node.name.clone())))
                .collect();
            (chain, names)
        };
        path_from(&*self.authz, self, ctx, &chain, &names).await
    }

    async fn ancestors(&self, ctx: &Context, id: NodeId) -> Result<Vec<NodeId>> {
        self.st().ancestors(ctx.tenant, id)
    }

    async fn is_trashed(&self, ctx: &Context, id: NodeId) -> Result<bool> {
        Ok(self.st().row(ctx.tenant, id)?.node.trashed_at.is_some())
    }

    async fn hold_writes(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Some(self.writes.clone().lock_owned().await)
    }

    async fn ancestor_nodes(&self, ctx: &Context, id: NodeId) -> Result<Vec<Node>> {
        let st = self.st();
        st.ancestors(ctx.tenant, id)?
            .into_iter()
            .map(|a| st.row(ctx.tenant, a).map(|r| r.node.clone()))
            .collect()
    }
}

/// A `ChangeInfo` without a journal entry (a write that changed nothing).
pub(crate) fn no_change(ctx: &Context) -> ChangeInfo {
    ChangeInfo {
        seq: None,
        actor: ctx.actor,
        at: crate::now(),
    }
}

/// Checks the kind and the link of a new node; returns the link of a link node.
pub(crate) fn check_new_kind(req: &NewNode) -> Result<Option<LinkSpec>> {
    match (req.kind, &req.link) {
        (NodeKind::Typed, _) => Err(rules::invalid("typed nodes come in step 2")),
        (NodeKind::Link, Some(l)) => Ok(Some(l.clone())),
        (NodeKind::Link, None) => Err(rules::invalid("a link needs `link` (kind and target)")),
        (_, Some(_)) => Err(rules::invalid("only a link has `link`")),
        (_, None) => Ok(None),
    }
}

/// The display path of the last node of `chain` (root first), from the topmost ancestor that the
/// caller can see: names of ancestors the caller cannot see are left out, so a path never shows
/// them. The root has no name in a path. Needs `view` on the node.
pub(crate) async fn path_from(
    authz: &dyn Authz,
    nodes: &dyn NodeStore,
    ctx: &Context,
    chain: &[NodeId],
    names: &HashMap<NodeId, String>,
) -> Result<String> {
    let views = rules::caller_view(authz, nodes, ctx, chain).await?;
    if views.last().is_none_or(|v| v.role.is_none()) {
        return Err(rules::node_not_found());
    }
    let parts: Vec<&str> = chain
        .iter()
        .zip(&views)
        .skip(1)
        .filter(|(_, v)| v.role.is_some())
        .filter_map(|(n, _)| names.get(n).map(String::as_str))
        .collect();
    Ok(format!("/{}", parts.join("/")))
}
