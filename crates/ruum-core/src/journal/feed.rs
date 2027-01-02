//! The changes feed (`GET /v1/changes`, `GET /v1/changes/latest`).
//!
//! The feed reads the journal of the caller's tenant and keeps the entries that the caller may
//! see. Visibility is checked against the state before and after each change:
//!
//! - after: the caller can see the node now (for agents: inside the scope, too; a trashed node
//!   only with `manage`, as `NodeStore::get`);
//! - before: the caller could see the node's old place (`old_parent_id` of a move or a restore,
//!   `parent_id` of a rename or a trash, the last known parent of a purged node), or the caller
//!   was the grantee of a removed or changed grant.
//!
//! An entry is sent when either holds. A tenant-level entry (`node_id` `null`) is sent to members
//! only (not to guests).
//!
//! The trash (decision 0002-6): a `node.trashed` or `node.purged` entry, and any entry on a node
//! that is in the trash or purged now, is sent only when the caller sees the node now (in the
//! trash: only with `manage`), or could see it just before it went to the trash, or could restore
//! it while it was in the trash. "Could" uses dated access only: grants from the journal, and a
//! membership from `TenantStore::member_since` (any content role: members see the team tree) or,
//! for the restore, `TenantStore::manager_since` (owners, admins and members with the content
//! role `manage`; decision 0003-1). `manage` is capped by an agent's scope, and for an agent the
//! node must be inside its subtree. Seeing the old place now is not enough: access that began
//! after the trash never reveals the node.
//!
//! When a change alters what the caller sees of a whole subtree, the page also carries a
//! [`ResyncMarker`] for the caller: a grant to the caller (directly or through
//! `tenant_members`) that is added or removed, a member link added, restored, trashed or purged
//! (on the link target), a move across the edge of what the caller sees, a restore, and an item
//! that a project publication adds (`gained`) or takes away (`lost`; `project.publication_changed`,
//! card V-1a).
//!
//! An entry of a grant to an email address (`grant.*`, `app.role_granted`, `app.role_revoked`) goes
//! out without the address unless the caller may see the emails of the grantees on that node
//! (card PRIV-1, finding PV-1).
//!
//! "Now" is the state at the time of the read, not the state right after the change. This is the
//! step 1 rule; a client that follows the feed sees each change close to when it happens.
//!
//! A type that this release does not know (a newer release wrote it during a rolling deploy,
//! backlog P-57) never fails the feed. Its entry follows the rules of any entry on its node (sent
//! when the caller sees the node now; a tenant-level entry to members only) and goes out in the
//! generic shape: the envelope with the type as written and `data` empty
//! ([`JournalEntry::generic_if_unknown`]). It gives no resync marker. So a new type that can
//! change who sees a node must not be written while a release without its rule here still runs
//! (design 12.7): the cursor moves past the entry, and no later page can send the `lost` marker.

use super::{
    Access, EventType, GRANT_EVENTS, Journal, JournalEntry, ResyncMarker, decode_cursor,
    encode_cursor, parent_before,
};
use crate::actor::{Context, PrincipalKind};
use crate::authz::Role;
use crate::error::{Error, ErrorCode, Result};
use crate::ids::NodeId;
use crate::paging::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
use crate::services::Services;
use crate::tenants::MemberRole;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use time::OffsetDateTime;

/// How many ancestors the feed follows up from a trashed or purged node through the journal.
const MAX_GONE_DEPTH: usize = 64;

/// The longest long poll (`wait`) of the contract, in seconds.
pub const MAX_WAIT_SECONDS: u64 = 30;

/// One call of the changes feed.
#[derive(Clone, Debug, Default)]
pub struct ChangesQuery {
    /// The position to read after (from the client's cursor). `None` starts at the oldest kept
    /// entry.
    pub after: Option<i64>,
    /// The page size; clamped to `1..=MAX_PAGE_SIZE`.
    pub limit: Option<u32>,
    /// How long to wait for new entries when there is nothing to send (long poll). Clamped to
    /// [`MAX_WAIT_SECONDS`].
    pub wait: Duration,
    /// Only changes inside this folder, at any depth.
    pub node: Option<NodeId>,
}

impl ChangesQuery {
    /// The query from the wire parameters `cursor`, `limit`, `wait` and `node`.
    pub fn from_params(
        cursor: Option<&str>,
        limit: Option<u32>,
        wait_seconds: Option<u64>,
        node: Option<NodeId>,
    ) -> Result<Self> {
        Ok(Self {
            after: cursor
                .filter(|c| !c.is_empty())
                .map(decode_cursor)
                .transpose()?,
            limit,
            wait: Duration::from_secs(wait_seconds.unwrap_or(0).min(MAX_WAIT_SECONDS)),
            node,
        })
    }

    fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE)
    }
}

/// One page of the changes feed (`ChangesPage` in `openapi.yaml`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangesPage {
    pub items: Vec<JournalEntry>,
    pub resync: Vec<ResyncMarker>,
    /// Always set; the client passes it to the next call.
    pub next_cursor: String,
    pub has_more: bool,
}

/// The newest cursor (`GET /v1/changes/latest`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LatestCursor {
    pub cursor: String,
    pub seq: i64,
}

/// What the feed needs to know about the caller. [`ServicesAccess`] answers from the core
/// services; tests use a fake.
#[async_trait]
pub trait FeedAccess: Send + Sync {
    /// Whether the caller can see the node now (after the scope).
    async fn can_view(&self, node: NodeId) -> Result<bool>;
    /// Whether the caller may see the emails of the grantees on the node
    /// (`sharing::rules::may_see_grantee_emails`). Without it, an entry of a grant to an email
    /// goes out without the address, also long after the grant is gone (card PRIV-1).
    async fn may_see_emails(&self, _node: NodeId) -> Result<bool> {
        Ok(false)
    }
    /// The ancestors of the node, root first, or `None` when the node no longer exists.
    async fn ancestors(&self, node: NodeId) -> Result<Option<Vec<NodeId>>>;
    /// Whether the caller's user is a member of the tenant (not a guest).
    async fn is_member(&self) -> Result<bool>;
    /// Since when the caller's user is a member, admin or owner (not a guest), or `None`
    /// (`TenantStore::member_since`). Members see the whole team tree through the team root
    /// (any content role); the feed counts that access only from this time (decision 0002-6).
    async fn member_since(&self) -> Result<Option<OffsetDateTime>>;
    /// Since when the caller's user manages the team tree through the membership (an owner or
    /// admin, or a member with the content role `manage`), or `None`
    /// (`TenantStore::manager_since`, decision 0003-1). Only this counts for rule (b) of
    /// decision 0002-6: a member with a lower content role could never restore a node.
    async fn manager_since(&self) -> Result<Option<OffsetDateTime>>;
    /// Whether the caller holds `edit` on the node now (after the scope). Only the entries of
    /// publish requests ask it (`app.approval_decided`, card W-3b); the default answers no
    /// (fail closed).
    async fn can_edit(&self, _node: NodeId) -> Result<bool> {
        Ok(false)
    }
}

/// [`FeedAccess`] from the core services: `NodeStore::get` for visibility (with the scope and the
/// trash rule),
/// `NodeStore::ancestors`, `TenantStore::role_of` and `TenantStore::member_since`.
pub struct ServicesAccess<'a> {
    pub services: &'a Services,
    pub ctx: &'a Context,
}

fn is_hidden(e: &Error) -> bool {
    matches!(
        e,
        Error::Api(a) if matches!(
            a.code,
            ErrorCode::NotFound | ErrorCode::PermissionDenied | ErrorCode::ScopeExceeded
        )
    )
}

#[async_trait]
impl FeedAccess for ServicesAccess<'_> {
    async fn can_edit(&self, node: NodeId) -> Result<bool> {
        match crate::authz::role_on(&*self.services.authz, &*self.services.nodes, self.ctx, node)
            .await
        {
            Ok(role) => Ok(role.is_some_and(|r| r >= crate::authz::Role::Edit)),
            Err(e) if is_hidden(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn may_see_emails(&self, node: NodeId) -> Result<bool> {
        let s = self.services;
        match crate::sharing::rules::may_see_grantee_emails(
            &*s.authz,
            &*s.nodes,
            &*s.tenants,
            self.ctx,
            node,
        )
        .await
        {
            Err(e) if is_hidden(&e) => Ok(false),
            other => other,
        }
    }

    async fn can_view(&self, node: NodeId) -> Result<bool> {
        // `NodeStore::get` checks `view` with the scope, and the trash rule of the nodes area: a
        // trashed node has left the tree, and only those who may restore it (`manage`) still
        // see it. Who else learns of a trash follows decision 0002-6 (`Memo::may_learn`).
        match self.services.nodes.get(self.ctx, node).await {
            Ok(_) => Ok(true),
            Err(e) if is_hidden(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn ancestors(&self, node: NodeId) -> Result<Option<Vec<NodeId>>> {
        match self.services.nodes.ancestors(self.ctx, node).await {
            Ok(a) => Ok(Some(a)),
            Err(Error::Api(a)) if a.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn is_member(&self) -> Result<bool> {
        let Some(user) = self.ctx.actor.effective_user() else {
            return Ok(false);
        };
        let role = self.services.tenants.role_of(self.ctx.tenant, user).await?;
        Ok(role.is_some_and(|r| r >= MemberRole::Member))
    }

    async fn member_since(&self) -> Result<Option<OffsetDateTime>> {
        let Some(user) = self.ctx.actor.effective_user() else {
            return Ok(None);
        };
        self.services
            .tenants
            .member_since(self.ctx.tenant, user)
            .await
    }

    async fn manager_since(&self) -> Result<Option<OffsetDateTime>> {
        let Some(user) = self.ctx.actor.effective_user() else {
            return Ok(None);
        };
        self.services
            .tenants
            .manager_since(self.ctx.tenant, user)
            .await
    }
}

/// Share-link bearers cannot follow the feed (`user_required`, `contracts/openapi.yaml`, section
/// "Users only"); users and agents can.
pub fn require_feed_caller(ctx: &Context) -> Result<()> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink {
        return Err(Error::user_required());
    }
    Ok(())
}

/// The newest cursor of the tenant.
pub async fn latest_cursor(journal: &dyn Journal, ctx: &Context) -> Result<LatestCursor> {
    require_feed_caller(ctx)?;
    let seq = journal.latest_seq(ctx).await?;
    Ok(LatestCursor {
        cursor: encode_cursor(seq).0,
        seq,
    })
}

/// `entry` without the address of an email grantee, unless the caller may see the emails on its
/// node. `known` keeps the answers per node. An entry that names only the grant gets its address
/// from [`add_addresses`].
async fn shown_entry(
    access: &dyn FeedAccess,
    known: &mut HashMap<NodeId, bool>,
    mut entry: JournalEntry,
) -> Result<JournalEntry> {
    if entry.data["grantee"]["type"].as_str() != Some("email") {
        return Ok(entry);
    }
    let allowed = match entry.node_id {
        None => false,
        Some(node) => match known.get(&node) {
            Some(v) => *v,
            None => {
                let v = access.may_see_emails(node).await?;
                known.insert(node, v);
                v
            }
        },
    };
    if !allowed {
        crate::sharing::rules::hide_pending_email(&mut entry.data);
    }
    Ok(entry)
}

/// Adds the kept addresses to entries that name only the grant (card ERASE-1), on the nodes where
/// the caller may see them: `known` holds the answers of [`shown_entry`] for the same entries.
async fn add_addresses(
    journal: &dyn Journal,
    ctx: &Context,
    known: &HashMap<NodeId, bool>,
    entries: &mut [JournalEntry],
) -> Result<()> {
    let allowed = entries
        .iter_mut()
        .filter(|e| e.node_id.is_some_and(|n| known.get(&n) == Some(&true)))
        .map(|e| &mut e.data);
    super::fill_addresses(journal, ctx, allowed).await
}

/// The journal entries of another answer than the feed (`listAgentActivity`) as the caller gets
/// them: the rule of the feed for the address of an email grantee (review of PRIV-1).
pub async fn entries_for_caller(
    services: &Services,
    ctx: &Context,
    entries: Vec<JournalEntry>,
) -> Result<Vec<JournalEntry>> {
    let access = ServicesAccess { services, ctx };
    let mut known = HashMap::new();
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        out.push(shown_entry(&access, &mut known, entry).await?);
    }
    add_addresses(&*services.journal, ctx, &known, &mut out).await?;
    Ok(out)
}

/// Memoized answers of [`FeedAccess`] for one call.
struct Memo<'a> {
    access: &'a dyn FeedAccess,
    journal: &'a dyn Journal,
    ctx: &'a Context,
    view: HashMap<NodeId, bool>,
    emails: HashMap<NodeId, bool>,
    ancestors: HashMap<NodeId, Option<Vec<NodeId>>>,
    member: Option<bool>,
    member_since: Option<Option<OffsetDateTime>>,
    manager_since: Option<Option<OffsetDateTime>>,
    gone: HashMap<NodeId, Option<Gone>>,
    /// The newest entries that name a parent of a node ([`super::PARENT_EVENTS`], newest first,
    /// at most [`PARENT_MEMO`]), for the scope check of publication markers: one journal read
    /// per node and page, not one per question.
    parents: HashMap<NodeId, Vec<JournalEntry>>,
    /// Answers of [`Memo::parent_before`] that are older than the kept entries, by node and
    /// position, so a shared ancestor is read once per page and position.
    older_parents: HashMap<(NodeId, i64), Option<NodeId>>,
}

/// How many parent entries of one node [`Memo::parent_before`] keeps; an older question reads
/// the journal.
const PARENT_MEMO: u32 = 64;

/// The time a node spent in the trash, from the journal: the `node.trashed` entry that took it
/// out of the tree (its own, or the one of an ancestor), and the entry that ended it (a restore
/// or a purge), `None` while it is still in the trash.
#[derive(Clone)]
struct Gone {
    trashed: JournalEntry,
    ended: Option<JournalEntry>,
}

impl<'a> Memo<'a> {
    fn new(access: &'a dyn FeedAccess, journal: &'a dyn Journal, ctx: &'a Context) -> Self {
        Memo {
            access,
            journal,
            ctx,
            view: HashMap::new(),
            emails: HashMap::new(),
            ancestors: HashMap::new(),
            member: None,
            member_since: None,
            manager_since: None,
            gone: HashMap::new(),
            parents: HashMap::new(),
            older_parents: HashMap::new(),
        }
    }
}

/// The old parent of a move or a trash, when the caller sees it now, and it is `folder` or below it, now
/// and also just before the change as the journal knows it. So a folder that came in later tells nothing of
/// what left it before. For Ruum's own events (`apps::events`, card R-6e), which share the rules of the
/// feed.
pub(crate) async fn left_folder(
    access: &dyn FeedAccess,
    journal: &dyn Journal,
    ctx: &Context,
    entry: &JournalEntry,
    folder: NodeId,
) -> Result<bool> {
    let mut memo = Memo::new(access, journal, ctx);
    let Some(parent) = memo.old_parent(entry).await? else {
        return Ok(false);
    };
    if !memo.can_view(parent).await? || !memo.inside(parent, folder).await? {
        return Ok(false);
    }
    let chain = memo.chain_before(parent, folder, entry.seq).await?;
    Ok(chain.last() == Some(&folder))
}

impl Memo<'_> {
    async fn can_view(&mut self, node: NodeId) -> Result<bool> {
        if let Some(v) = self.view.get(&node) {
            return Ok(*v);
        }
        let v = self.access.can_view(node).await?;
        self.view.insert(node, v);
        Ok(v)
    }

    /// The entry as the caller gets it: the address of an email grantee only for those who may
    /// see it ([`FeedAccess::may_see_emails`]).
    async fn shown(&mut self, entry: JournalEntry) -> Result<JournalEntry> {
        shown_entry(self.access, &mut self.emails, entry).await
    }

    async fn can_view_opt(&mut self, node: Option<NodeId>) -> Result<bool> {
        match node {
            Some(n) => self.can_view(n).await,
            None => Ok(false),
        }
    }

    async fn member_since(&mut self) -> Result<Option<OffsetDateTime>> {
        if let Some(m) = self.member_since {
            return Ok(m);
        }
        let m = self.access.member_since().await?;
        self.member_since = Some(m);
        Ok(m)
    }

    async fn manager_since(&mut self) -> Result<Option<OffsetDateTime>> {
        if let Some(m) = self.manager_since {
            return Ok(m);
        }
        let m = self.access.manager_since().await?;
        self.manager_since = Some(m);
        Ok(m)
    }

    async fn is_member(&mut self) -> Result<bool> {
        if let Some(m) = self.member {
            return Ok(m);
        }
        let m = self.access.is_member().await?;
        self.member = Some(m);
        Ok(m)
    }

    /// Whether `node` is `folder` or inside it.
    async fn inside(&mut self, node: NodeId, folder: NodeId) -> Result<bool> {
        if node == folder {
            return Ok(true);
        }
        if !self.ancestors.contains_key(&node) {
            let a = self.access.ancestors(node).await?;
            self.ancestors.insert(node, a);
        }
        Ok(self.ancestors[&node]
            .as_ref()
            .is_some_and(|a| a.contains(&folder)))
    }

    /// The parent of `node` just before `before`, as the journal knows it.
    async fn parent_before(&mut self, node: NodeId, before: i64) -> Result<Option<NodeId>> {
        if !self.parents.contains_key(&node) {
            let entries = self
                .journal
                .node_entries(self.ctx, node, i64::MAX, super::PARENT_EVENTS, PARENT_MEMO)
                .await?;
            self.parents.insert(node, entries);
        }
        let entries = &self.parents[&node];
        if let Some(e) = entries.iter().find(|e| e.seq < before) {
            return Ok(super::parent_after(e));
        }
        if entries.len() < PARENT_MEMO as usize {
            return Ok(None);
        }
        if let Some(p) = self.older_parents.get(&(node, before)) {
            return Ok(*p);
        }
        let p = self.journal.last_parent(self.ctx, node, before).await?;
        self.older_parents.insert((node, before), p);
        Ok(p)
    }

    /// The parents of `node` just before `before`, nearest first, as the journal knows them, up
    /// to `stop` or a parent the journal no longer knows.
    async fn chain_before(
        &mut self,
        node: NodeId,
        stop: NodeId,
        before: i64,
    ) -> Result<Vec<NodeId>> {
        let mut cur = node;
        let mut chain = vec![node];
        for _ in 0..MAX_GONE_DEPTH {
            if cur == stop {
                break;
            }
            match self.parent_before(cur, before).await? {
                Some(p) if !chain.contains(&p) => {
                    chain.push(p);
                    cur = p;
                }
                _ => break,
            }
        }
        Ok(chain)
    }

    /// Whether the published `item` of the project folder `project` was inside the subtree
    /// `root` when the publication entry before (at `published_seq`) published it. The item was
    /// inside the project folder then, so: `root` lies on the item's path below the project
    /// folder, or the project folder was inside `root`. The place at that entry, not just before
    /// the removal: the move that removes the item may already be in the journal (the in-memory
    /// store writes `node.moved` before the cleanup entry). A path that does not reach the
    /// project folder answers by the project folder alone; a chain the journal no longer knows
    /// answers no.
    async fn was_in_scope(
        &mut self,
        item: NodeId,
        project: NodeId,
        root: NodeId,
        published_seq: i64,
    ) -> Result<bool> {
        let before = published_seq + 1;
        let below = self.chain_before(item, project, before).await?;
        if below.last() == Some(&project) && below.contains(&root) {
            return Ok(true);
        }
        Ok(self
            .chain_before(project, root, before)
            .await?
            .last()
            .is_some_and(|n| *n == root))
    }

    /// Whether the grantee in the entry data is the caller: its user, or all members when the
    /// caller is a member. Email grantees are never matched here (the caller's verified emails
    /// bind through the sharing area).
    async fn grantee_is_caller(&mut self, entry: &JournalEntry) -> Result<bool> {
        let grantee = &entry.data["grantee"];
        match grantee["type"].as_str() {
            Some("user") => Ok(self
                .ctx
                .actor
                .effective_user()
                .is_some_and(|u| grantee["id"].as_str() == Some(u.0.to_string().as_str()))),
            Some("tenant_members") => self.is_member().await,
            _ => Ok(false),
        }
    }

    /// The parent before the change; for a purged node, the last known parent.
    async fn old_parent(&mut self, entry: &JournalEntry) -> Result<Option<NodeId>> {
        match (entry.event, entry.node_id) {
            (EventType::NodePurged, Some(n)) => {
                self.journal.last_parent(self.ctx, n, entry.seq).await
            }
            _ => Ok(parent_before(entry)),
        }
    }

    /// The caller's grants on `node` in the window `since..before`, from the grant entries of
    /// the journal: for each grant whose state is `grant.added` or `grant.updated` with the
    /// caller's user as grantee, the `seq` of the entry that set the state, whether that state
    /// held already at `since` (the grant's newest entry before `since`) or began inside the
    /// window, and its role. A grant that was removed
    /// has no state. `tenant_members` grants are left out: the membership itself gives more
    /// (`manage` from the team root), dated by [`FeedAccess::member_since`].
    async fn grant_states(
        &mut self,
        node: NodeId,
        since: i64,
        before: i64,
    ) -> Result<Vec<(i64, bool, Role)>> {
        let entries = self
            .journal
            .node_entries(self.ctx, node, before, GRANT_EVENTS, u32::MAX)
            .await?;
        let user = self.ctx.actor.effective_user().map(|u| u.0.to_string());
        // Newest first: the first entry of a grant before `since` is its state at `since`;
        // older ones do not count.
        let mut settled = HashSet::new();
        let mut out = Vec::new();
        for e in &entries {
            let id = e.data["grant_id"].as_str().unwrap_or_default().to_string();
            if settled.contains(&id) {
                continue;
            }
            let at_since = e.seq < since;
            if at_since {
                settled.insert(id);
            }
            let grantee = &e.data["grantee"];
            let mine = grantee["type"].as_str() == Some("user")
                && user.is_some()
                && grantee["id"].as_str() == user.as_deref();
            if e.event == EventType::GrantRemoved || !mine {
                continue;
            }
            // `grant.updated` names the role `new_role`. An unknown role counts as the lowest one.
            let role = e.data.get("new_role").unwrap_or(&e.data["role"]);
            let role = serde_json::from_value(role.clone()).unwrap_or(Role::View);
            out.push((e.seq, at_since, role));
        }
        Ok(out)
    }

    /// The ancestors of a node as the journal knows them before `seq` (`parent_id` of the
    /// entries), the node first, up to [`MAX_GONE_DEPTH`].
    async fn gone_chain(&mut self, node: NodeId, seq: i64) -> Result<Vec<NodeId>> {
        let mut chain = vec![node];
        let mut cur = node;
        while chain.len() < MAX_GONE_DEPTH {
            match self.journal.last_parent(self.ctx, cur, seq).await? {
                Some(p) if !chain.contains(&p) => {
                    chain.push(p);
                    cur = p;
                }
                _ => break,
            }
        }
        Ok(chain)
    }

    /// Whether a chain from [`Self::gone_chain`] is inside the scope subtree of an agent (or
    /// another scoped principal); always true without a subtree.
    fn chain_in_scope(&self, chain: &[NodeId]) -> bool {
        match self.ctx.scope.as_ref().and_then(|s| s.subtree) {
            Some(root) => chain.contains(&root),
            None => true,
        }
    }

    /// The trash time of a trash or purge entry: for a trash, until the next restore or purge
    /// of the node, or a purge of an ancestor; for a purge, from the trash before it (the purge itself when the journal has
    /// none) until the purge.
    async fn window_of(&mut self, entry: &JournalEntry, node: NodeId) -> Result<Gone> {
        const ENDS: &[EventType] = &[EventType::NodeRestored, EventType::NodePurged];
        Ok(match entry.event {
            EventType::NodePurged => {
                let trashed = self
                    .journal
                    .node_entries(self.ctx, node, entry.seq, &[EventType::NodeTrashed], 1)
                    .await?
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| entry.clone());
                Gone {
                    trashed,
                    ended: Some(entry.clone()),
                }
            }
            _ => {
                let later = self
                    .journal
                    .node_entries(self.ctx, node, i64::MAX, ENDS, u32::MAX)
                    .await?;
                // Newest first: the last one after the trash is the first after it.
                let mut ended = later.into_iter().rfind(|e| e.seq > entry.seq);
                // A purge of an ancestor ends the trash time too.
                let chain = self.gone_chain(node, i64::MAX).await?;
                for x in &chain[1..] {
                    let purges = self
                        .journal
                        .node_entries(self.ctx, *x, i64::MAX, &[EventType::NodePurged], 1)
                        .await?;
                    if let Some(p) = purges.into_iter().next()
                        && p.seq > entry.seq
                        && ended.as_ref().is_none_or(|e| p.seq < e.seq)
                    {
                        ended = Some(p);
                    }
                }
                Gone {
                    trashed: entry.clone(),
                    ended,
                }
            }
        })
    }

    /// Whether the node is out of the tree now (in the trash, itself or below a trashed folder,
    /// or purged), from the journal, and since which trash. The node itself and each ancestor as
    /// the journal knows them count; the earliest trash that has not ended took the node out.
    async fn gone_now(&mut self, node: NodeId) -> Result<Option<Gone>> {
        if let Some(g) = self.gone.get(&node) {
            return Ok(g.clone());
        }
        const STATES: &[EventType] = &[
            EventType::NodeTrashed,
            EventType::NodeRestored,
            EventType::NodePurged,
        ];
        let chain = self.gone_chain(node, i64::MAX).await?;
        let mut out: Option<Gone> = None;
        for x in chain {
            let newest = self
                .journal
                .node_entries(self.ctx, x, i64::MAX, STATES, 1)
                .await?;
            let g = match newest.first() {
                Some(e) if e.event == EventType::NodeTrashed => Gone {
                    trashed: e.clone(),
                    ended: None,
                },
                Some(e) if e.event == EventType::NodePurged => self.window_of(e, x).await?,
                _ => continue,
            };
            out = Some(match out {
                // The earliest trash, and the earliest end (a purge above ends it too).
                Some(o) => Gone {
                    trashed: if g.trashed.seq < o.trashed.seq {
                        g.trashed
                    } else {
                        o.trashed
                    },
                    ended: match (o.ended, g.ended) {
                        (Some(a), Some(b)) => Some(if a.seq < b.seq { a } else { b }),
                        (a, b) => a.or(b),
                    },
                },
                None => g,
            });
        }
        self.gone.insert(node, out.clone());
        Ok(out)
    }

    /// Decision 0002-6: whether the caller may learn about a node for the trash time `g`. Either
    /// it could see the node just before the trash, or it could restore the node while it was in
    /// the trash. Access that began after the trash never counts.
    ///
    /// - Just before the trash: a grant to the caller's user (any role) on the node or on an
    ///   ancestor at that moment, or a membership (any content role) that began before the
    ///   trash. For an agent the node must be inside its scope subtree then.
    /// - In the trash: `manage` from a grant on the node or an ancestor, or from a membership
    ///   that manages the team tree (owner, admin, or content role `manage`; dated by
    ///   `manager_since`), at some moment before the end of the trash time; for an agent only
    ///   when its scope allows `manage` and the node is inside its subtree.
    ///
    /// Member links do not count here: the journal does not date their access.
    async fn may_learn(&mut self, node: NodeId, g: &Gone) -> Result<bool> {
        let t = &g.trashed;
        let member_since = self.member_since().await?;

        let chain_then = self.gone_chain(node, t.seq).await?;
        if self.chain_in_scope(&chain_then) {
            if member_since.is_some_and(|m| m <= t.at) {
                return Ok(true);
            }
            for cur in &chain_then {
                if !self.grant_states(*cur, t.seq, t.seq).await?.is_empty() {
                    return Ok(true);
                }
            }
        }

        let cap = self.ctx.scope.as_ref().map_or(Role::Manage, |s| s.max_role);
        if cap < Role::Manage {
            return Ok(false);
        }
        let end = g.ended.as_ref().map_or(i64::MAX, |e| e.seq);
        let chain_end = self.gone_chain(node, end).await?;
        // A manager of the team tree until the end (or now) could restore the node; the scope
        // must hold the node at the end. (At the trash itself, (a) above already answered.) A
        // member with a lower content role counts only for (a): every change of the content
        // role moves the date, so a member who managed before a downgrade is held back.
        let manager_since = self.manager_since().await?;
        let member_in_time = match (manager_since, &g.ended) {
            (Some(m), Some(e)) => m <= e.at,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if member_in_time && self.chain_in_scope(&chain_end) {
            return Ok(true);
        }
        // A `manage` grant counts at the moment it held: the grant's node must be an ancestor
        // of the node then, and for an agent the node inside its subtree then.
        let mut candidates = chain_end.clone();
        candidates.extend(chain_then.iter().filter(|c| !chain_end.contains(c)));
        for cur in candidates {
            let states = self.grant_states(cur, t.seq, end).await?;
            for (seq, at_since, role) in states {
                if role < Role::Manage {
                    continue;
                }
                let chain_at = if at_since {
                    chain_then.clone()
                } else {
                    self.gone_chain(node, seq + 1).await?
                };
                if chain_at.contains(&cur) && self.chain_in_scope(&chain_at) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether the caller held the grant of a grant entry on `node`: it is the grantee, and for
    /// an agent (or another scoped principal) the node is inside the scope subtree. The user's
    /// grant outside the subtree is not the agent's business (design 3.3).
    async fn held_grant(&mut self, entry: &JournalEntry, node: NodeId) -> Result<bool> {
        if !self.grantee_is_caller(entry).await? {
            return Ok(false);
        }
        let Some(root) = self.ctx.scope.as_ref().and_then(|s| s.subtree) else {
            return Ok(true);
        };
        if self.inside(node, root).await? {
            return Ok(true);
        }
        // A node that is gone: its ancestors as the journal knows them.
        let mut cur = node;
        let mut chain = vec![node];
        for _ in 0..MAX_GONE_DEPTH {
            match self.journal.last_parent(self.ctx, cur, entry.seq).await? {
                Some(p) if p == root => return Ok(true),
                Some(p) if !chain.contains(&p) => {
                    chain.push(p);
                    cur = p;
                }
                _ => break,
            }
        }
        Ok(false)
    }

    /// The target of a member link, from the data of its `node.created` entry (the entry
    /// itself, or the newest one on the node before it).
    async fn member_link_target(&mut self, entry: &JournalEntry) -> Result<Option<NodeId>> {
        let from_data = |e: &JournalEntry| {
            (e.data["link_kind"].as_str() == Some("member"))
                .then(|| e.data["link_target"].as_str())
                .flatten()
                .and_then(|s| s.parse::<NodeId>().ok())
        };
        let Some(node) = entry.node_id else {
            return Ok(None);
        };
        if entry.event == EventType::NodeCreated {
            return Ok(from_data(entry));
        }
        let created = self
            .journal
            .node_entries(self.ctx, node, entry.seq, &[EventType::NodeCreated], 1)
            .await?;
        Ok(created.first().and_then(from_data))
    }

    /// The items that a `project.publication_changed` entry, and the newest entry of that type
    /// on the same project folder before it, open to every signed-in person in the graph,
    /// and the seq of the entry before: `(before, now, before_seq)`. Such an item is open to use,
    /// not to see (`authz::own_view`, card PRIV-1), so `gained` reaches only callers with a right
    /// of their own; `lost` stays, because the previous release showed the item to everyone and
    /// a client may still hold it. Both go when `user:*` leaves `node#viewer`. Only `signed_in` does (`viewer@user:*`); `public` writes
    /// `viewer@anonymous:*`, which no signed-in caller matches, and `private` publishes nothing.
    /// The entry names only the new items, so the old ones come from the entry before it (Kimi's
    /// independent review of V-1a round 2, finding 2, and its re-check).
    async fn published_items(
        &mut self,
        entry: &JournalEntry,
        node: NodeId,
    ) -> Result<(HashSet<NodeId>, HashSet<NodeId>, i64)> {
        fn open_items(data: &serde_json::Value) -> HashSet<NodeId> {
            if data["audience"].as_str() != Some("signed_in") {
                return HashSet::new();
            }
            // Only items whose publication writes `viewer@user:*` (apps) change node `view`
            // visibility. Database items write `public_schema_reader`, never `viewer` (card V-1b),
            // so they must not emit `gained` or `lost` markers on the changes feed.
            data["items"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|i| i["kind"].as_str() != Some("database"))
                        .filter_map(|i| i["node_id"].as_str()?.parse::<NodeId>().ok())
                        .collect()
                })
                .unwrap_or_default()
        }
        let previous = self
            .journal
            .node_entries(
                self.ctx,
                node,
                entry.seq,
                &[EventType::ProjectPublicationChanged],
                1,
            )
            .await?;
        let before = previous
            .first()
            .map(|e| open_items(&e.data))
            .unwrap_or_default();
        let published_seq = previous.first().map_or(entry.seq, |e| e.seq);
        Ok((before, open_items(&entry.data), published_seq))
    }

    /// Whether the entry concerns the folder `f` or a node inside it.
    async fn in_folder(&mut self, entry: &JournalEntry, f: NodeId) -> Result<bool> {
        let mut candidates: Vec<NodeId> = entry.node_id.into_iter().collect();
        candidates.extend(super::parent_after(entry));
        candidates.extend(self.old_parent(entry).await?);
        for c in candidates {
            if self.inside(c, f).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the caller sees the entry, and the caller's resync markers for it.
    async fn classify(
        &mut self,
        entry: &JournalEntry,
        markers: &mut Vec<ResyncMarker>,
    ) -> Result<bool> {
        let Some(node) = entry.node_id else {
            return self.is_member().await;
        };
        let marker = |node_id, access| ResyncMarker {
            seq: entry.seq,
            node_id,
            access,
        };
        let now = match entry.event {
            EventType::NodePurged => false,
            _ => self.can_view(node).await?,
        };
        // A decided publish request reaches only those who read publish requests: `edit` on
        // the app, and an agent only for its own request (review R14, card W-3b).
        if entry.event == EventType::AppApprovalDecided {
            let own = self.ctx.actor.is_user()
                || entry.data["agent_id"].as_str()
                    == Some(self.ctx.actor.actor.id.to_string().as_str());
            return Ok(now && own && self.access.can_edit(node).await?);
        }
        // Reveal requests and reporter decisions belong to report attachments, which need `edit`
        // on the issue (design 9.7, card X-2).
        if matches!(
            entry.event,
            EventType::IssueRevealRequested | EventType::IssueRevealDecided
        ) {
            return Ok(now && self.access.can_edit(node).await?);
        }
        // How many events of an app failed or came again is in the lists of its deliveries, which need
        // `edit` on the app (design 9.10, card R-6d1).
        if matches!(
            entry.event,
            EventType::AppEventsRedelivered
                | EventType::AppEventsReplayed
                | EventType::AppEventsDiscarded
        ) {
            return Ok(now && self.access.can_edit(node).await?);
        }
        let old_parent = self.old_parent(entry).await?;
        let before_place = self.can_view_opt(old_parent).await?;
        let mut before = before_place;
        match entry.event {
            EventType::GrantAdded | EventType::GrantUpdated => {
                if now && self.grantee_is_caller(entry).await? {
                    markers.push(marker(node, Access::Gained));
                }
                if entry.event == EventType::GrantUpdated {
                    before = before || self.held_grant(entry, node).await?;
                }
            }
            EventType::GrantRemoved => {
                let was_grantee = self.held_grant(entry, node).await?;
                before = before || was_grantee;
                if was_grantee && !now {
                    markers.push(marker(node, Access::Lost));
                }
            }
            EventType::NodeMoved => {
                if now && !before_place {
                    markers.push(marker(node, Access::Gained));
                } else if before_place && !now {
                    markers.push(marker(node, Access::Lost));
                }
            }
            EventType::NodeRestored => {
                if now {
                    markers.push(marker(node, Access::Gained));
                    if let Some(target) = self.member_link_target(entry).await?
                        && self.can_view(target).await?
                    {
                        markers.push(marker(target, Access::Gained));
                    }
                }
            }
            EventType::NodeCreated => {
                if now
                    && let Some(target) = self.member_link_target(entry).await?
                    && self.can_view(target).await?
                {
                    markers.push(marker(target, Access::Gained));
                }
            }
            EventType::ProjectPublicationChanged => {
                // A publication changes who sees each item, not the project folder that holds
                // the entry (card V-1a, design 9.9). An item that becomes open to every signed-in
                // person (`signed_in`, also by an audience switch) gives `gained` to a caller who
                // sees it now; an item that stops being open gives `lost` to a caller who no
                // longer sees it. Every signed-in person could see such an item, so a `lost`
                // marker tells no one more than they could see; an agent whose scope is a subtree
                // gets it only when the item was inside that subtree while it was published, by the
                // journal's parent chain (`was_in_scope`; the tree as it is now could reveal an
                // item that moved in later). The entry itself still follows the project folder.
                let (was, is, published_seq) = self.published_items(entry, node).await?;
                let mut changed: Vec<NodeId> = was.symmetric_difference(&is).copied().collect();
                changed.sort();
                let subtree = self.ctx.scope.as_ref().and_then(|s| s.subtree);
                for item in changed {
                    let sees = self.can_view(item).await?;
                    if is.contains(&item) && sees {
                        markers.push(marker(item, Access::Gained));
                    } else if was.contains(&item) && !sees {
                        let in_scope = match subtree {
                            None => true,
                            Some(root) => {
                                self.was_in_scope(item, node, root, published_seq).await?
                            }
                        };
                        if in_scope {
                            markers.push(marker(item, Access::Lost));
                        }
                    }
                }
            }
            EventType::NodeTrashed | EventType::NodePurged => {
                // Decision 0002-6: a trash or a purge reaches only those who could see the node
                // just before the trash or could restore it, whatever they see now of its old
                // place.
                if !now {
                    let g = self.window_of(entry, node).await?;
                    before = self.may_learn(node, &g).await?;
                }
                if (now || before)
                    && let Some(target) = self.member_link_target(entry).await?
                    && !self.can_view(target).await?
                {
                    markers.push(marker(target, Access::Lost));
                }
            }
            _ => {}
        }
        // Decision 0002-6: any other entry on a node that is out of the tree now (in the trash
        // or purged) follows the same rule. "Now" stays enough: a node in the trash shows now
        // only to those who may restore it.
        if !now
            && before
            && !matches!(entry.event, EventType::NodeTrashed | EventType::NodePurged)
            && let Some(g) = self.gone_now(node).await?
            && !self.may_learn(node, &g).await?
        {
            markers.clear();
            return Ok(false);
        }
        Ok(now || before)
    }
}

/// One call of the changes feed for the caller in `ctx`.
///
/// Reads one page of the journal after the cursor and keeps what the caller may see. When nothing
/// is left to send and `wait` is set, waits for new entries (long poll) and reads again, until
/// something is sent or the time is up. `next_cursor` is always set, also when `items` is empty,
/// and moves past entries the caller may not see.
pub async fn list_changes(
    journal: &dyn Journal,
    access: &dyn FeedAccess,
    ctx: &Context,
    query: ChangesQuery,
) -> Result<ChangesPage> {
    list_changes_filtered(journal, access, ctx, query, &ChangesFilter::default()).await
}

/// The optional filters of `listChanges` (`actor`, `since`; decision 0003-5). They apply after
/// the visibility rules, so they never show more. An entry they leave out gives no resync
/// marker either, as with the `node` filter.
#[derive(Clone, Debug, Default)]
pub struct ChangesFilter {
    /// Only entries whose `actor.id` is this principal.
    pub actor: Option<crate::ids::PrincipalId>,
    /// Only entries at or after this time.
    pub since: Option<OffsetDateTime>,
}

impl ChangesFilter {
    fn keeps(&self, entry: &JournalEntry) -> bool {
        self.actor.is_none_or(|a| entry.actor.actor.id == a)
            && self.since.is_none_or(|t| entry.at >= t)
    }
}

/// [`list_changes`] with the filters of [`ChangesFilter`].
pub async fn list_changes_filtered(
    journal: &dyn Journal,
    access: &dyn FeedAccess,
    ctx: &Context,
    query: ChangesQuery,
    filter: &ChangesFilter,
) -> Result<ChangesPage> {
    require_feed_caller(ctx)?;
    let mut memo = Memo::new(access, journal, ctx);
    if let Some(folder) = query.node
        && !memo.can_view(folder).await?
    {
        return Err(Error::not_found("node"));
    }
    let limit = query.limit();
    let deadline = tokio::time::Instant::now() + query.wait;
    let mut after = query.after;
    loop {
        // One more than the page, to know whether more entries are ready.
        let page = journal.read(ctx, after, limit + 1).await?;
        let read_after = match &page.next_cursor {
            Some(c) if page.items.is_empty() => decode_cursor(&c.0)?,
            _ => after.unwrap_or(0),
        };
        let has_more = page.items.len() > limit as usize;
        let mut entries = page.items;
        entries.truncate(limit as usize);
        let position = entries.last().map_or(read_after, |e| e.seq);

        let mut items = Vec::new();
        let mut resync = Vec::new();
        for entry in entries {
            if !filter.keeps(&entry) {
                continue;
            }
            if let Some(f) = query.node
                && !memo.in_folder(&entry, f).await?
            {
                continue;
            }
            let mut markers = Vec::new();
            if memo.classify(&entry, &mut markers).await? {
                items.push(memo.shown(entry.generic_if_unknown()).await?);
            }
            resync.extend(markers);
        }

        let now = tokio::time::Instant::now();
        if items.is_empty() && resync.is_empty() && !has_more && now < deadline {
            // Nothing for the caller yet: wait, then read on from `position`. Access may change
            // while waiting, so start with a fresh memo.
            if journal.wait_for(ctx, position, deadline - now).await? {
                after = Some(position);
                memo.view.clear();
                memo.emails.clear();
                memo.ancestors.clear();
                memo.member = None;
                memo.member_since = None;
                memo.gone.clear();
                memo.parents.clear();
                memo.older_parents.clear();
                continue;
            }
        }
        add_addresses(journal, ctx, &memo.emails, &mut items).await?;
        return Ok(ChangesPage {
            items,
            resync,
            next_cursor: encode_cursor(position).0,
            has_more,
        });
    }
}

#[cfg(test)]
mod tests;
