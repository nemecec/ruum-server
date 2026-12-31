//! The Postgres node store: table `nodes`, relationships through the outbox (`authz_outbox`),
//! and the journal in the same transaction.
//!
//! Every write runs in one transaction that sets `ruum.tenant_id` (row-level security), checks
//! and locks the rows it changes, changes them, enqueues the relationship updates
//! ([`crate::authz::outbox::enqueue`]) and appends the journal entries
//! ([`crate::journal::postgres::append`]). After the commit the outbox rows are applied to the
//! engine ([`crate::authz::outbox::apply_after_commit`]); the worker retries what fails.
//! Permission checks run on the engine before the transaction.
//!
//! Typed nodes (card P-3): the hook deliveries of a change go into `provider_deliveries` in its
//! transaction ([`crate::providers::postgres::enqueue`]). A purge cannot delete the `nodes` and
//! `versions` rows of a typed node while its provider's rows refer to its `typed_nodes` row, so
//! it keeps them as a hidden tombstone (in the trash, under the tenant root, with no
//! relationship and no trash root of its own); the delivery worker deletes them after the
//! provider took the `purged` hook (`providers::postgres`, `finish_purge`).
//!
//! # The tree lock (card TREE-1)
//!
//! An operation that changes an edge of the tree takes the tenant's tree lock ([`lock_tree`],
//! an advisory lock until the commit) before it locks a node row: move, trash, restore, purge,
//! and a create or copy that makes member links. Edges are `parent_id` and live member links.
//! Under the lock it reads the edges that it changes again, so two such operations never work on
//! an old state: a move deletes the parent that the node really has, two crossed moves cannot
//! close a loop, the last of two links that go at once takes the `collection` tuple with it, and
//! a purge does not delete an item that a restore took out of its folder. The order of the locks
//! is: publication lock, tree lock, node rows, the rows of publications and apps, journal
//! counter. Permission checks and engine reads come before the lock, except the reads of nodes
//! that changed meanwhile.
//!
//! The operations of one tenant wait for each other without a database connection
//! ([`TreeTurns`]): in one server only one of them has a connection at a time, so a slow one never
//! takes the connections of other tenants. The wait has a limit ([`TREE_WAIT`]), then the answer
//! is `409`.
//!
//! Names are unique among the live children of a folder by the index `nodes_live_name_key`
//! (`lower(name)`); a race on a name ends in `name_taken`. The trigger
//! `nodes_link_target_check` refuses a link target of another tenant.

use super::large::{Admission, LargeTurns};
use super::rules::{self, ChildKey, TrashWindows};
use super::*;
use crate::actor::{Actor, PrincipalKind, PrincipalRef};
use crate::authz::{
    self, Authz, ObjectRef, Permission, Relationship, RelationshipUpdate, outbox, tuples,
};
use crate::error::{ApiError, Error, ErrorCode};
use crate::ids::PrincipalId;
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{EventType, NewEntry};
use crate::providers::store::NewDelivery;
use crate::providers::{DataCopy, HookKind};
use crate::tenants::{MemberRole, Plan};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

/// The columns that [`node_of`] reads (with the table alias `n`).
const COLS: &str = "n.id, n.tenant_id, n.parent_id, n.name, n.kind, n.type, n.link_kind, \
    n.link_target, n.head_version, n.editors_can_share, n.owner_id, n.size_bytes, n.revision, \
    n.trashed_at, n.trash_root, n.created_at, n.created_kind, n.created_by, n.created_obo, \
    n.updated_at, n.updated_kind, n.updated_by, n.updated_obo";

/// The node columns with the table alias `n`, for the queries of other stores (tags, search).
pub(crate) const COLUMNS: &str = COLS;

/// A node row: the node (without the caller fields) and its trash root.
#[derive(Clone, Debug)]
pub(crate) struct Row0 {
    pub node: Node,
    pub trash_root: Option<NodeId>,
}

fn actor_of(row: &PgRow, kind: &str, by: &str, obo: &str) -> Result<Actor> {
    Ok(Actor {
        actor: PrincipalRef {
            kind: row.try_get::<PrincipalKind, _>(kind)?,
            id: PrincipalId(row.try_get::<Uuid, _>(by)?),
        },
        on_behalf_of: row.try_get::<Option<Uuid>, _>(obo)?.map(UserId),
    })
}

pub(crate) fn node_of(row: &PgRow) -> Result<Row0> {
    Ok(Row0 {
        node: Node {
            id: NodeId(row.try_get("id")?),
            tenant_id: TenantId(row.try_get("tenant_id")?),
            parent_id: row.try_get::<Option<Uuid>, _>("parent_id")?.map(NodeId),
            name: row.try_get("name")?,
            kind: row.try_get("kind")?,
            node_type: row.try_get("type")?,
            link_kind: row.try_get("link_kind")?,
            link_target: row.try_get::<Option<Uuid>, _>("link_target")?.map(NodeId),
            head_version: row
                .try_get::<Option<Uuid>, _>("head_version")?
                .map(VersionId),
            owner_id: UserId(row.try_get("owner_id")?),
            size_bytes: row.try_get("size_bytes")?,
            revision: row.try_get("revision")?,
            trashed_at: row.try_get("trashed_at")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            created_by: actor_of(row, "created_kind", "created_by", "created_obo")?,
            updated_by: actor_of(row, "updated_kind", "updated_by", "updated_obo")?,
            my_role: None,
            my_can_share: None,
            editors_can_share: row.try_get("editors_can_share")?,
            editors_can_share_effective: None,
        },
        trash_root: row.try_get::<Option<Uuid>, _>("trash_root")?.map(NodeId),
    })
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

fn is_fk_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23503"))
}

/// Maps a unique violation (a name race) to `name_taken`.
fn name_error(name: &str) -> impl FnOnce(sqlx::Error) -> Error + '_ {
    move |e| {
        if is_unique_violation(&e) {
            rules::name_taken(name)
        } else {
            Error::Database(e)
        }
    }
}

/// Loads a node of the tenant (`for update` with `lock`). `not_found` for another tenant's node.
pub(crate) async fn load(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: NodeId,
    lock: bool,
) -> Result<Row0> {
    let sql = format!(
        "select {COLS} from nodes n where n.tenant_id = $1 and n.id = $2{}",
        if lock { " for update" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.0)
        .bind(id.0)
        .fetch_optional(conn)
        .await?
        .ok_or_else(rules::node_not_found)?;
    node_of(&row)
}

/// Whether a node is the hidden tombstone of a purged typed node (module docs): the root of the
/// tenant is its trash root.
pub(crate) async fn is_tombstone(
    conn: &mut PgConnection,
    tenant: TenantId,
    row: &Row0,
) -> Result<bool> {
    let Some(root) = row.trash_root.filter(|root| *root != row.node.id) else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "select exists (select 1 from nodes where tenant_id = $1 and id = $2 \
         and parent_id is null)",
    )
    .bind(tenant.0)
    .bind(root.0)
    .fetch_one(conn)
    .await?)
}

/// The longest wait for the turn of a tree operation in this server, and then for the tree lock.
/// Provisional: not measured.
const TREE_WAIT: Duration = Duration::from_secs(10);

/// The tenant's tree lock until the end of the transaction (module docs, "The tree lock"). Take
/// it after the publication lock and before any node row. `409` after [`TREE_WAIT`].
pub(crate) async fn lock_tree(conn: &mut PgConnection, tenant: TenantId) -> Result<()> {
    let before: String = sqlx::query_scalar("select current_setting('lock_timeout')")
        .fetch_one(&mut *conn)
        .await?;
    let limit = "select set_config('lock_timeout', $1, true)";
    sqlx::query(limit)
        .bind(format!("{}ms", TREE_WAIT.as_millis()))
        .execute(&mut *conn)
        .await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('ruum.tree:' || $1::text, 0))")
        .bind(tenant.0)
        .execute(&mut *conn)
        .await
        .map_err(|e| match &e {
            // lock_not_available: the limit of the wait.
            sqlx::Error::Database(d) if d.code().as_deref() == Some("55P03") => rules::tree_busy(),
            _ => Error::Database(e),
        })?;
    sqlx::query(limit).bind(before).execute(conn).await?;
    Ok(())
}

/// Whose turn it is to change the tree of a tenant in this server (module docs, "The tree lock").
/// An entry goes when nobody holds it or waits for it.
#[derive(Default)]
struct TreeTurns(Mutex<HashMap<TenantId, Weak<tokio::sync::Mutex<()>>>>);

impl TreeTurns {
    async fn take(&self, tenant: TenantId) -> Result<OwnedMutexGuard<()>> {
        let turn = {
            let mut turns = self.0.lock().expect("tree turns");
            turns.retain(|_, t| t.strong_count() > 0);
            let turn = turns.get(&tenant).and_then(Weak::upgrade);
            turn.unwrap_or_else(|| {
                let new = Arc::default();
                turns.insert(tenant, Arc::downgrade(&new));
                new
            })
        };
        tokio::time::timeout(TREE_WAIT, turn.lock_owned())
            .await
            .map_err(|_| rules::tree_busy())
    }
}

/// Loads a live node of the tenant and locks it against changes (`for share`).
async fn load_live(conn: &mut PgConnection, tenant: TenantId, id: NodeId) -> Result<Row0> {
    let sql = format!(
        "select {COLS} from nodes n where n.tenant_id = $1 and n.id = $2 \
         and n.trashed_at is null for share"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.0)
        .bind(id.0)
        .fetch_optional(conn)
        .await?
        .ok_or_else(rules::node_not_found)?;
    node_of(&row)
}

/// Escapes `%`, `_` and `\` for `like`.
pub(crate) fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The name for a node in `parent` (see [`rules::pick_name`]), reading only the names that can
/// clash.
async fn pick_name(
    conn: &mut PgConnection,
    tenant: TenantId,
    parent: NodeId,
    except: Option<NodeId>,
    wanted: &str,
    kind: NodeKind,
    on_conflict: OnConflict,
) -> Result<String> {
    let stem = match wanted.rfind('.') {
        Some(i) if i > 0 && kind != NodeKind::Folder => &wanted[..i],
        _ => wanted,
    };
    let taken: Vec<String> = sqlx::query_scalar(
        "select lower(name) from nodes where tenant_id = $1 and parent_id = $2 \
         and trashed_at is null and id <> coalesce($3, '00000000-0000-0000-0000-000000000000') \
         and (lower(name) = lower($4) or lower(name) like lower($5) || ' (%' escape '\\')",
    )
    .bind(tenant.0)
    .bind(parent.0)
    .bind(except.map(|n| n.0))
    .bind(wanted)
    .bind(like_escape(stem))
    .fetch_all(conn)
    .await?;
    let taken: HashSet<String> = taken.into_iter().collect();
    rules::pick_name(wanted, kind, on_conflict, &taken)
}

/// Whether `goal` can be reached from `from` along the edges that the graph follows for `view`
/// (`parent->view`, `collection->view`): from a node to its parent, and from the target of a
/// live member link to the folder that holds the link. Reads the state of the transaction.
async fn view_reaches(
    conn: &mut PgConnection,
    tenant: TenantId,
    from: NodeId,
    goal: NodeId,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "with recursive deps(id) as ( \
             select $2::uuid \
             union \
             select n.parent_id from deps d join nodes n on n.tenant_id = $1 \
             and n.parent_id is not null \
             and (n.id = d.id \
                  or (n.link_kind = 'member' and n.link_target = d.id and n.trashed_at is null))) \
         select exists (select 1 from deps where id = $3)",
    )
    .bind(tenant.0)
    .bind(from.0)
    .bind(goal.0)
    .fetch_one(conn)
    .await?)
}

/// Fails with [`rules::member_link_loop`] when one of the edges (`(a, b)`: the view of `a`
/// follows `b`), which the transaction has made, closes a loop. The state before had no loop,
/// so a new loop goes through a new edge.
async fn refuse_view_loop(
    conn: &mut PgConnection,
    tenant: TenantId,
    edges: &[(NodeId, NodeId)],
) -> Result<()> {
    for &(a, b) in edges {
        if a == b || view_reaches(conn, tenant, b, a).await? {
            return Err(rules::member_link_loop());
        }
    }
    Ok(())
}

/// Whether a live member link in `folder` points at `target`.
async fn has_member_link(
    conn: &mut PgConnection,
    tenant: TenantId,
    folder: NodeId,
    target: NodeId,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "select exists (select 1 from nodes where tenant_id = $1 and parent_id = $2 \
         and link_target = $3 and link_kind = 'member' and trashed_at is null)",
    )
    .bind(tenant.0)
    .bind(folder.0)
    .bind(target.0)
    .fetch_one(conn)
    .await?)
}

/// The live node at `names` below `from`, name by name.
async fn descend(
    conn: &mut PgConnection,
    ctx: &Context,
    from: Row0,
    names: &[String],
) -> Result<Row0> {
    let sql = format!(
        "select {COLS} from nodes n where n.tenant_id = $1 and n.parent_id = $2 \
         and n.trashed_at is null and lower(n.name) = lower($3)"
    );
    let mut node = from;
    for name in names {
        let row = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(ctx.tenant.0)
            .bind(node.node.id.0)
            .bind(name)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(rules::node_not_found)?;
        node = node_of(&row)?;
    }
    Ok(node)
}

/// Which of `ids` exist in the tenant.
async fn existing(
    conn: &mut PgConnection,
    tenant: TenantId,
    ids: &[NodeId],
) -> Result<HashSet<NodeId>> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<Uuid> =
        sqlx::query_scalar("select id from nodes where tenant_id = $1 and id = any($2)")
            .bind(tenant.0)
            .bind(ids.iter().map(|n| n.0).collect::<Vec<_>>())
            .fetch_all(conn)
            .await?;
    Ok(rows.into_iter().map(NodeId).collect())
}

/// Which of `ids` are `root` or below it. It reads each folder above them once, however many of the
/// nodes are in it, and nothing above `root`.
async fn inside(
    conn: &mut PgConnection,
    tenant: TenantId,
    root: NodeId,
    ids: &[NodeId],
) -> Result<HashSet<NodeId>> {
    // `union` drops the rows that are there already, so each node is followed once.
    let parents: HashMap<Uuid, Option<Uuid>> = sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
        "with recursive up(id, parent_id) as ( \
             select id, parent_id from nodes where tenant_id = $1 and id = any($2) \
             union \
             select n.id, n.parent_id from nodes n join up on n.id = up.parent_id \
             where n.tenant_id = $1 and up.id <> $3) \
         select id, parent_id from up",
    )
    .bind(tenant.0)
    .bind(ids.iter().map(|n| n.0).collect::<Vec<_>>())
    .bind(root.0)
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect();
    let mut below: HashMap<Uuid, bool> = HashMap::from([(root.0, parents.contains_key(&root.0))]);
    let mut path = Vec::new();
    for id in ids {
        let mut at = Some(id.0);
        let found = loop {
            let Some(node) = at else { break false };
            if let Some(known) = below.get(&node) {
                break *known;
            }
            // Until the walk ends; a loop in the tree is outside.
            below.insert(node, false);
            path.push(node);
            at = parents.get(&node).copied().flatten();
        };
        for node in path.drain(..) {
            below.insert(node, found);
        }
    }
    Ok(ids.iter().filter(|n| below[&n.0]).copied().collect())
}

/// The ancestors of a node with their names, root first, without the node.
async fn ancestors_with_names(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: NodeId,
) -> Result<Vec<(NodeId, String)>> {
    let rows: Vec<(Uuid, String, i32)> = sqlx::query_as(
        "with recursive up(id, parent_id, name, depth) as ( \
             select id, parent_id, name, 0 from nodes where tenant_id = $1 and id = $2 \
             union all \
             select n.id, n.parent_id, n.name, up.depth + 1 from nodes n \
             join up on n.id = up.parent_id where n.tenant_id = $1 and up.depth < 10000) \
         select id, name, depth from up order by depth desc",
    )
    .bind(tenant.0)
    .bind(id.0)
    .fetch_all(conn)
    .await?;
    if rows.is_empty() {
        return Err(rules::node_not_found());
    }
    Ok(rows
        .into_iter()
        .filter(|(_, _, d)| *d > 0)
        .map(|(i, n, _)| (NodeId(i), n))
        .collect())
}

/// Distinct targets of member links in the subtree of `root` (live and trashed) whose target
/// still exists in `tenant` and is not a hidden purged typed-node tombstone. Fails with
/// [`rules::too_many_member_links`] when the subtree holds more than `max` such links.
pub(super) async fn subtree_member_targets(
    conn: &mut PgConnection,
    tenant: TenantId,
    root: NodeId,
    max: usize,
) -> Result<HashSet<NodeId>> {
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "with recursive sub(id, depth) as ( \
             select id, 0 from nodes where tenant_id = $1 and id = $2 \
             union all \
             select c.id, sub.depth + 1 from nodes c join sub on c.parent_id = sub.id \
             where c.tenant_id = $1 and sub.depth < 10000) \
         select n.link_target from nodes n join sub on sub.id = n.id \
         where n.tenant_id = $1 and n.link_kind = 'member' and n.link_target is not null \
         and exists ( \
             select 1 from nodes t where t.tenant_id = $1 and t.id = n.link_target \
             and t.trash_root is distinct from ( \
                 select r.id from nodes r where r.tenant_id = $1 and r.parent_id is null \
             ) \
         ) \
         limit $3",
    )
    .bind(tenant.0)
    .bind(root.0)
    .bind((max + 1) as i64)
    .fetch_all(conn)
    .await?;
    if rows.len() > max {
        return Err(rules::too_many_member_links(max));
    }
    Ok(rows.into_iter().map(NodeId).collect())
}

/// The node and its descendants, parents before children. With `live_only`, trashed
/// descendants (and what is below them) are left out.
async fn subtree(
    conn: &mut PgConnection,
    tenant: TenantId,
    root: NodeId,
    live_only: bool,
) -> Result<Vec<Row0>> {
    let sql = format!(
        "with recursive sub(id, depth) as ( \
             select id, 0 from nodes where tenant_id = $1 and id = $2 \
             union all \
             select c.id, sub.depth + 1 from nodes c join sub on c.parent_id = sub.id \
             where c.tenant_id = $1 {} and sub.depth < 10000) \
         select {COLS} from nodes n join sub on sub.id = n.id where n.tenant_id = $1 \
         order by sub.depth, n.id",
        if live_only {
            "and c.trashed_at is null"
        } else {
            ""
        }
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.0)
        .bind(root.0)
        .fetch_all(conn)
        .await?
        .iter()
        .map(node_of)
        .collect()
}

fn objects_of(rows: &[Row0]) -> HashSet<ObjectRef> {
    rows.iter().map(|r| ObjectRef::node(r.node.id)).collect()
}

/// Whether the trash period of every root of the trash among `ids` is over: its `purge_after`, and the
/// period of the plan (`oldest`).
async fn trash_is_over(
    conn: &mut PgConnection,
    tenant: TenantId,
    ids: &[Uuid],
    oldest: OffsetDateTime,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "select not exists (select 1 from nodes where tenant_id = $1 and id = any($2) \
         and trash_root = id and not coalesce(purge_after <= $3 and trashed_at < $4, false))",
    )
    .bind(tenant.0)
    .bind(ids)
    .bind(crate::now())
    .bind(oldest)
    .fetch_one(conn)
    .await?)
}

fn from_micros(t: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(t) * 1000)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// The Postgres store.
pub struct PgNodeStore {
    pool: PgPool,
    authz: Arc<dyn Authz>,
    hooks: OnceLock<Arc<dyn TypedHooks>>,
    tree_turns: TreeTurns,
    /// The most trashed nodes one `list_trash_of_type` call checks (`rules::TRASH_SCAN_PAGE`).
    trash_scan_page: std::sync::atomic::AtomicUsize,
    /// The most member links checked when moving or restoring a subtree into another folder
    /// (`rules::MAX_MOVE_MEMBER_LINKS`).
    max_move_member_links: std::sync::atomic::AtomicUsize,
    /// The limit of large moves, restores and copies.
    large: LargeTurns,
    /// The key that seals paging cursors.
    cursor_key: std::sync::RwLock<[u8; 32]>,
}

impl std::fmt::Debug for PgNodeStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgNodeStore").finish_non_exhaustive()
    }
}

/// Pending changes of one write transaction.
struct Tx {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    updates: Vec<RelationshipUpdate>,
    /// The turn of a tree operation, until its commit.
    turn: Option<OwnedMutexGuard<()>>,
}

impl PgNodeStore {
    pub fn new(pool: PgPool, authz: Arc<dyn Authz>) -> Self {
        Self {
            pool,
            authz,
            hooks: OnceLock::new(),
            tree_turns: TreeTurns::default(),
            trash_scan_page: std::sync::atomic::AtomicUsize::new(rules::TRASH_SCAN_PAGE),
            max_move_member_links: std::sync::atomic::AtomicUsize::new(
                rules::MAX_MOVE_MEMBER_LINKS,
            ),
            large: LargeTurns::default(),
            cursor_key: std::sync::RwLock::new(rand::random()),
        }
    }

    fn cursor_key(&self) -> [u8; 32] {
        *self.cursor_key.read().unwrap_or_else(|e| e.into_inner())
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

    fn hooks(&self) -> Option<&dyn TypedHooks> {
        self.hooks.get().map(|h| &**h)
    }

    /// Writes hook deliveries in the transaction of their journal entry (card P-3).
    async fn enqueue(t: &mut Tx, deliveries: Vec<NewDelivery>) -> Result<()> {
        for d in deliveries {
            crate::providers::postgres::enqueue(&mut t.tx, &d).await?;
        }
        Ok(())
    }

    async fn begin(&self, ctx: &Context) -> Result<Tx> {
        Ok(Tx {
            tx: begin_tenant(&self.pool, ctx.tenant).await?,
            updates: Vec::new(),
            turn: None,
        })
    }

    /// [`Self::begin`] for an operation that takes the tree lock: it waits for its turn before
    /// it takes a connection.
    async fn begin_tree(&self, ctx: &Context) -> Result<Tx> {
        let turn = self.tree_turns.take(ctx.tenant).await?;
        let mut t = self.begin(ctx).await?;
        t.turn = Some(turn);
        Ok(t)
    }

    /// Enqueues the relationship updates, commits, and applies the outbox after the commit.
    async fn commit(&self, ctx: &Context, mut t: Tx) -> Result<()> {
        let ob = if t.updates.is_empty() {
            None
        } else {
            Some(outbox::enqueue(&mut t.tx, ctx.tenant, &t.updates).await?)
        };
        t.tx.commit().await?;
        // The callers read the row and the rights after this, and both can fail (card IDEMP-1).
        crate::identity::idempotency::store_committed();
        drop(t.turn);
        if let Some(id) = ob {
            outbox::apply_after_commit(&self.pool, &*self.authz, ctx.tenant, &[id]).await;
        }
        Ok(())
    }

    /// A read transaction with the row-level security setting of the tenant.
    async fn conn(&self, ctx: &Context) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        begin_tenant(&self.pool, ctx.tenant).await
    }

    /// The node for a request. The hidden tombstone of a purged typed node (module docs) is
    /// `not_found` for everybody, whatever the graph says.
    async fn row(&self, ctx: &Context, id: NodeId) -> Result<Row0> {
        let mut c = self.conn(ctx).await?;
        let r = load(&mut c, ctx.tenant, id, false).await?;
        if is_tombstone(&mut c, ctx.tenant, &r).await? {
            return Err(rules::node_not_found());
        }
        c.commit().await?;
        Ok(r)
    }

    async fn live(&self, ctx: &Context, id: NodeId) -> Result<Row0> {
        let r = self.row(ctx, id).await?;
        if r.node.trashed_at.is_some() {
            return Err(rules::node_not_found());
        }
        Ok(r)
    }

    /// [`NodeStore::trash`] after its role check (also [`NodeStore::discard_created`], with
    /// `discard`: then, in the trash's transaction with the node locked, the node must still be
    /// untouched by anyone but `ctx.actor`: [`rules::check_discard`], nothing inside it, and no
    /// journal entry of the node by another actor, such as a grant, a share link or a tag).
    async fn trash_unchecked(
        &self,
        ctx: &Context,
        id: NodeId,
        if_revision: Option<i64>,
        discard: bool,
    ) -> Result<Written<Node>> {
        let row = self.row(ctx, id).await?;
        if row.node.parent_id.is_none() {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "the root folder cannot be trashed",
                )
                .with_hint("trash the nodes inside it"),
            ));
        }
        if row.node.trashed_at.is_some() {
            return Ok(Written {
                value: self.out(ctx, row.node).await?,
                change: super::memory::no_change(ctx),
            });
        }
        let windows = self.windows(ctx).await?;
        let mut t = self.begin_tree(ctx).await?;
        // The shared publication lock before any node lock (see `move_node`).
        crate::publication::postgres::lock_publications_shared(&mut t.tx, ctx.tenant).await?;
        lock_tree(&mut t.tx, ctx.tenant).await?;
        let row = load(&mut t.tx, ctx.tenant, id, true).await?;
        if discard {
            let (has_children, touched): (bool, bool) = sqlx::query_as(
                "select exists (select 1 from nodes where tenant_id = $1 and parent_id = $2), \
                 exists (select 1 from journal where tenant_id = $1 and node_id = $2 \
                 and (actor_kind <> $3 or actor <> $4 or on_behalf_of is distinct from $5))",
            )
            .bind(ctx.tenant.0)
            .bind(id.0)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .fetch_one(&mut *t.tx)
            .await?;
            rules::check_discard(&row.node, ctx, has_children)?;
            if touched {
                return Err(rules::not_discardable());
            }
        }
        if row.node.trashed_at.is_some() {
            drop(t);
            return Ok(Written {
                value: self.out(ctx, row.node).await?,
                change: super::memory::no_change(ctx),
            });
        }
        rules::check_revision(&row.node, if_revision)?;
        let now = crate::now();
        let purge_after = windows.purge_after(now);
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            Uuid,
            Option<Uuid>,
            NodeKind,
            Option<LinkKind>,
            Option<Uuid>,
            Option<String>,
        )> = sqlx::query_as(
            "with recursive sub(id, depth) as ( \
                     select id, 0 from nodes where tenant_id = $1 and id = $2 \
                     union all \
                     select c.id, sub.depth + 1 from nodes c join sub on c.parent_id = sub.id \
                     where c.tenant_id = $1 and c.trashed_at is null and sub.depth < 10000) \
                 update nodes set trashed_at = $3, trash_root = $2, purge_after = $4, \
                     trashed_kind = $5, trashed_by = $6, trashed_obo = $7, \
                     revision = revision + 1, updated_at = $3, updated_kind = $5, \
                     updated_by = $6, updated_obo = $7 \
                 where tenant_id = $1 and id in (select id from sub) and trashed_at is null \
                 returning id, parent_id, kind, link_kind, link_target, type",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .bind(now)
        .bind(purge_after)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_all(&mut *t.tx)
        .await?;
        for (_, parent, kind, lk, target, _) in &rows {
            if let (NodeKind::Link, Some(LinkKind::Member), Some(tg), Some(p)) =
                (kind, lk, target, parent)
                && !has_member_link(&mut t.tx, ctx.tenant, NodeId(*p), NodeId(*tg)).await?
            {
                t.updates
                    .push(RelationshipUpdate::Delete(tuples::member_link(
                        NodeId(*tg),
                        NodeId(*p),
                    )));
            }
        }
        // Before the trash's journal entry: the publication lock comes before the tenant's
        // journal counter in every transaction (`crate::publication` module docs, "Lock order").
        let trashed_ids: Vec<NodeId> = rows.iter().map(|r| NodeId(r.0)).collect();
        crate::publication::postgres::cleanup_after_trash(
            &mut t.tx,
            ctx,
            &trashed_ids,
            &mut t.updates,
        )
        .await?;
        let node = load(&mut t.tx, ctx.tenant, id, false).await?.node;
        let data = rules::trashed_data(node.parent_id, &node.name, rows.len(), purge_after);
        let change = Self::journal(
            &mut t,
            ctx,
            id,
            Some(node.revision),
            EventType::NodeTrashed,
            data.clone(),
        )
        .await?;
        // Each typed node of the subtree gets its own `trashed` (decision 0004-18).
        let refs: Vec<(NodeId, String)> = rows
            .iter()
            .filter(|r| r.2 == NodeKind::Typed)
            .filter_map(|r| r.5.clone().map(|t| (NodeId(r.0), t)))
            .collect();
        let ds = typed::deliveries(
            self.hooks(),
            ctx,
            HookKind::Trashed,
            &refs,
            change.seq,
            change.at,
            &data,
        );
        Self::enqueue(&mut t, ds).await?;
        self.commit(ctx, t).await?;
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
        rules::decorate_one(&*self.authz, self, ctx, node).await
    }

    async fn windows(&self, ctx: &Context) -> Result<TrashWindows> {
        let mut c = self.conn(ctx).await?;
        let plan: Plan = sqlx::query_scalar::<_, Plan>("select plan from tenants where id = $1")
            .bind(ctx.tenant.0)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| Error::not_found("tenant"))?;
        c.commit().await?;
        Ok(TrashWindows::of_plan(plan))
    }

    async fn is_admin(&self, ctx: &Context) -> Result<bool> {
        let Some(user) = ctx.actor.effective_user() else {
            return Ok(false);
        };
        let mut c = self.conn(ctx).await?;
        let role: Option<MemberRole> = sqlx::query_scalar::<_, MemberRole>(
            "select role from memberships where tenant_id = $1 and user_id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(user.0)
        .fetch_optional(&mut *c)
        .await?;
        c.commit().await?;
        Ok(rules::is_admin(role))
    }

    async fn journal(
        t: &mut Tx,
        ctx: &Context,
        node: NodeId,
        revision: Option<i64>,
        event: EventType,
        data: serde_json::Value,
    ) -> Result<ChangeInfo> {
        let e = append(
            &mut t.tx,
            ctx,
            NewEntry {
                node_id: Some(node),
                revision,
                event,
                data,
            },
        )
        .await?;
        Ok(ChangeInfo {
            seq: Some(e.seq),
            actor: ctx.actor,
            at: e.at,
        })
    }

    async fn insert(t: &mut Tx, n: &Node) -> Result<()> {
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, type, link_kind, \
                 link_target, head_version, owner_id, size_bytes, revision, created_at, \
                 created_kind, created_by, created_obo, updated_at, updated_kind, updated_by, \
                 updated_obo) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
                 $13, $14, $15, $16)",
        )
        .bind(n.id.0)
        .bind(n.tenant_id.0)
        .bind(n.parent_id.map(|p| p.0))
        .bind(&n.name)
        .bind(n.kind)
        .bind(&n.node_type)
        .bind(n.link_kind)
        .bind(n.link_target.map(|t| t.0))
        .bind(n.head_version.map(|v| v.0))
        .bind(n.owner_id.0)
        .bind(n.size_bytes)
        .bind(n.revision)
        .bind(n.created_at)
        .bind(n.created_by.actor.kind)
        .bind(n.created_by.actor.id.0)
        .bind(n.created_by.on_behalf_of.map(|u| u.0))
        .execute(&mut *t.tx)
        .await
        .map_err(|e| {
            if is_fk_violation(&e) {
                rules::node_not_found()
            } else {
                name_error(&n.name)(e)
            }
        })?;
        Ok(())
    }

    /// The trashed root, with its permission checked (`manage`), for restore and purge.
    async fn trashed_root(&self, ctx: &Context, id: NodeId) -> Result<Row0> {
        let row = self.row(ctx, id).await?;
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

    /// Purges a trashed root and everything below it, in one transaction. With `expired`, only a
    /// root whose trash period is over ([`super::trash_sweep`]).
    pub(super) async fn purge_root(
        &self,
        ctx: &Context,
        id: NodeId,
        expired: bool,
    ) -> Result<ChangeInfo> {
        self.purge_root_as(ctx, id, expired, None).await
    }

    /// [`Self::purge_root`]; with `trashed_by`, only a root that this actor trashed and nobody
    /// changed since (not restored and trashed again; [`NodeStore::discard_created`]).
    async fn purge_root_as(
        &self,
        ctx: &Context,
        id: NodeId,
        expired: bool,
        trashed_by: Option<Actor>,
    ) -> Result<ChangeInfo> {
        let not_a_root =
            || rules::conflict("the node is not a trashed root", "read the trash again");
        // The tuples first, without a lock: one engine call per node can take minutes for a
        // large folder, and nobody must wait for the tree lock that long.
        let mut waiting;
        let before = {
            let mut c = self.conn(ctx).await?;
            if load(&mut c, ctx.tenant, id, false).await?.trash_root != Some(id) {
                return Err(not_a_root());
            }
            let rows = subtree(&mut c, ctx.tenant, id, false).await?;
            // What waits in the outbox, before the engine is read: a row that is applied between
            // the two is in both.
            waiting = outbox::pending_touches(&mut c, ctx.tenant, &objects_of(&rows)).await?;
            c.commit().await?;
            rows
        };
        let mut known: HashMap<NodeId, (i64, Vec<Relationship>)> =
            HashMap::with_capacity(before.len());
        for r in before {
            let tuples = self.authz.read(&ObjectRef::node(r.node.id)).await?;
            known.insert(r.node.id, (r.node.revision, tuples));
        }
        let mut t = self.begin_tree(ctx).await?;
        lock_tree(&mut t.tx, ctx.tenant).await?;
        // Nodes that changed meanwhile are read from the engine again, one by one.
        crate::db_pool::hold_while_idle(&mut t.tx).await?;
        // The root and all below it in one step, in `id` order (`crate::blobs::postgres`, "Lock
        // order"). The tree lock keeps the list as it is.
        let below: Vec<Uuid> = subtree(&mut t.tx, ctx.tenant, id, false)
            .await?
            .iter()
            .map(|r| r.node.id.0)
            .collect();
        sqlx::query(
            "select 1 from nodes where tenant_id = $1 and id = any($2) order by id for update",
        )
        .bind(ctx.tenant.0)
        .bind(&below)
        .execute(&mut *t.tx)
        .await?;
        let root = load(&mut t.tx, ctx.tenant, id, true).await?;
        if root.trash_root != Some(id) {
            return Err(not_a_root());
        }
        if trashed_by.is_some_and(|a| root.node.updated_by != a) {
            return Err(rules::not_discardable());
        }
        // Checked again with the root locked: since the sweep read it, the root may have been
        // restored and trashed again, and the plan may have a longer trash period
        // (`super::trash_sweep`). A plan that changes after this point comes after the purge.
        let limit = if expired {
            let plan: Plan = sqlx::query_scalar("select plan from tenants where id = $1")
                .bind(ctx.tenant.0)
                .fetch_one(&mut *t.tx)
                .await?;
            Some(TrashWindows::of_plan(plan).oldest(true, crate::now()))
        } else {
            None
        };
        // The list that counts is read under the lock: an item that was restored into another
        // folder meanwhile is not below the root any more and stays (FILES-7).
        let rows = subtree(&mut t.tx, ctx.tenant, id, false).await?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.node.id.0).collect();
        // Also what went to the trash before this root, on its own, inside it: it keeps its own trash
        // period, and the root waits for it (`super::trash_sweep`).
        if let Some(oldest) = limit
            && !trash_is_over(&mut t.tx, ctx.tenant, &ids, oldest).await?
        {
            return Err(rules::trash_period_not_over());
        }
        // An agent whose scope is inside the subtree does not stop the purge (card FILES-SAFE,
        // AUTHZ-6): it would block a deletion for ever when its owner is gone. The agent keeps the
        // ID of the purged folder as its scope: nothing is inside that folder any more, so the
        // agent reaches nothing, on servers of every release, until its owner gives it another
        // scope. Never set the scope to null here: null is the whole tenant.
        let scoped: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
            "select id, name, scope_subtree from agents \
             where tenant_id = $1 and scope_subtree = any($2) order by id",
        )
        .bind(ctx.tenant.0)
        .bind(&ids)
        .fetch_all(&mut *t.tx)
        .await?;
        for (agent, name, folder) in scoped {
            crate::identity::postgres::audit(
                &mut t.tx,
                ctx.tenant,
                &ctx.actor,
                "agent.updated",
                "agent",
                agent,
                serde_json::json!({ "name": name, "scope_root_purged": folder }),
            )
            .await?;
        }
        // A grant that waits in the outbox is not in the engine yet, and must not come after the
        // purge. No new one can come: a grant needs a live node.
        let objects = objects_of(&rows);
        waiting.extend(outbox::pending_touches(&mut t.tx, ctx.tenant, &objects).await?);
        waiting.retain(|r| objects.contains(&r.object));
        t.updates
            .extend(waiting.into_iter().map(RelationshipUpdate::Delete));
        for r in &rows {
            let tuples = match known.remove(&r.node.id) {
                Some((revision, tuples)) if revision == r.node.revision => tuples,
                // New here, or changed since (restored and trashed again): its tuples too.
                _ => self.authz.read(&ObjectRef::node(r.node.id)).await?,
            };
            t.updates
                .extend(tuples.into_iter().map(RelationshipUpdate::Delete));
        }
        // Typed nodes stay as hidden tombstones until their provider took `purged` (module
        // docs): under the tenant root (their parents go now), in the trash with the root as
        // their trash root (so no trash list shows them and no restore finds them).
        let typed_refs: Vec<(NodeId, String)> = rows
            .iter()
            .filter_map(|r| typed::typed_ref(&r.node))
            .collect();
        let typed_ids: Vec<Uuid> = typed_refs.iter().map(|(n, _)| n.0).collect();
        if !typed_ids.is_empty() {
            sqlx::query(
                "update nodes set parent_id = r.id, trash_root = r.id, purge_after = null \
                 from nodes r where nodes.tenant_id = $1 and nodes.id = any($2) \
                 and r.tenant_id = $1 and r.parent_id is null",
            )
            .bind(ctx.tenant.0)
            .bind(&typed_ids)
            .execute(&mut *t.tx)
            .await?;
        }
        for stmt in [
            "delete from project_publications where tenant_id = $1 and project_node_id = any($2)",
            "delete from node_tags where tenant_id = $1 and node_id = any($2)",
            // The grants in the order that `removeMember` locks them, and before their
            // `share_index` rows, which go with them (`tenants::hold`, "The lock order of
            // people and rights").
            "select 1 from grants where tenant_id = $1 and node_id = any($2) order by id for update",
            "delete from grants where tenant_id = $1 and node_id = any($2)",
            "delete from share_index where tenant_id = $1 and node_id = any($2)",
            "delete from share_links where tenant_id = $1 and node_id = any($2)",
            // Then uploads, then versions (`crate::blobs::postgres`, "Lock order"); the nodes are
            // locked above.
            "select 1 from uploads where tenant_id = $1 and (node_id = any($2) or parent_id = any($2)) \
             order by id for update",
            "delete from uploads where tenant_id = $1 and (node_id = any($2) or parent_id = any($2))",
            "update nodes set head_version = null where tenant_id = $1 and id = any($2) \
             and not (id = any($3))",
            "select 1 from versions where tenant_id = $1 and node_id = any($2) \
             and not (node_id = any($3)) order by id for update",
            "delete from versions where tenant_id = $1 and node_id = any($2) \
             and not (node_id = any($3))",
            "delete from nodes where tenant_id = $1 and id = any($2) and not (id = any($3))",
        ] {
            sqlx::query(stmt)
                .bind(ctx.tenant.0)
                .bind(&ids)
                .bind(&typed_ids)
                .execute(&mut *t.tx)
                .await?;
        }
        for r in &rows {
            if let (Some(target), Some(folder)) = (rules::member_target(&r.node), r.node.parent_id)
                && !has_member_link(&mut t.tx, ctx.tenant, folder, target).await?
            {
                t.updates
                    .push(RelationshipUpdate::Delete(tuples::member_link(
                        target, folder,
                    )));
            }
        }
        let data = rules::purged_data(&root.node.name, rows.len(), expired);
        let change =
            Self::journal(&mut t, ctx, id, None, EventType::NodePurged, data.clone()).await?;
        // Each typed node of the subtree gets its own `purged` (decision 0004-18).
        let ds = typed::deliveries(
            self.hooks(),
            ctx,
            HookKind::Purged,
            &typed_refs,
            change.seq,
            change.at,
            &data,
        );
        Self::enqueue(&mut t, ds).await?;
        self.commit(ctx, t).await?;
        Ok(change)
    }
}

/// The SQL that bumps the revision and the `updated_*` columns (`$a`, `$b`, `$c` are the
/// actor kind, ID and on-behalf-of user).
fn touch_sql(a: usize, b: usize, c: usize) -> String {
    format!(
        "revision = revision + 1, updated_at = now(), updated_kind = ${a}, updated_by = ${b}, \
         updated_obo = ${c}"
    )
}

impl PgNodeStore {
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
        if checked_owner.is_none() {
            self.require(ctx, req.parent_id, Role::Edit).await?;
        }
        let parent = self.live(ctx, req.parent_id).await?;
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
        let mut t = self.begin(ctx).await?;
        load_live(&mut t.tx, ctx.tenant, req.parent_id).await?;
        let name = pick_name(
            &mut t.tx,
            ctx.tenant,
            req.parent_id,
            None,
            &name,
            NodeKind::Typed,
            req.on_conflict,
        )
        .await?;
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
        // The node (its head version is checked at the commit), its first manifest version and
        // its `typed_nodes` row: one transaction, as the deferred trigger
        // `nodes_typed_row_check` needs.
        Self::insert(&mut t, &node).await?;
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, content_type, actor_kind, actor, on_behalf_of, created_at, updated_at) \
             values ($1, $2, $3, $4, $5, $6, $7, 'application/json', $8, $9, $10, $11, $11)",
        )
        .bind(version.0)
        .bind(ctx.tenant.0)
        .bind(node.id.0)
        .bind(&bytes)
        .bind(TYPED_MANIFEST_ENCODING)
        .bind(bytes.len() as i64)
        .bind(hash.to_vec())
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(now)
        .execute(&mut *t.tx)
        .await?;
        crate::providers::postgres::insert_typed_node(
            &mut t.tx,
            &crate::providers::store::NewTypedNode {
                tenant_id: ctx.tenant,
                node_id: node.id,
                provider: req.provider.clone(),
                type_name: req.node_type.clone(),
                desired_version: version,
            },
        )
        .await?;
        Self::journal(
            &mut t,
            ctx,
            node.id,
            Some(node.revision),
            EventType::NodeCreated,
            rules::created_data(&node, None),
        )
        .await?;
        let change = Self::journal(
            &mut t,
            ctx,
            node.id,
            Some(node.revision),
            EventType::VersionCreated,
            typed_version_created_data(version, None, bytes.len(), &hash),
        )
        .await?;
        t.updates.extend(rules::created_tuples(&node));
        self.commit(ctx, t).await?;
        let node = self.row(ctx, node.id).await?.node;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }
}

impl PgNodeStore {
    /// The nodes that a copy of `id` makes, parents before children, or why it cannot be copied.
    async fn sources_of_copy(&self, ctx: &Context, id: NodeId) -> Result<Vec<Node>> {
        let mut sources = Vec::new();
        {
            let mut tx = self.conn(ctx).await?;
            let all = subtree(&mut tx, ctx.tenant, id, true).await?;
            let links: Vec<NodeId> = all.iter().filter_map(|r| r.node.link_target).collect();
            let there = existing(&mut tx, ctx.tenant, &links).await?;
            // Broken links (the target was purged) are not copied.
            sources.extend(
                all.into_iter()
                    .map(|r| r.node)
                    .filter(|n| n.link_target.is_none_or(|t| there.contains(&t))),
            );
            tx.commit().await?;
        }
        // A copy does not descend into a typed node (its branches stay, decision 0004-18).
        let sources = typed::copy_sources(sources);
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
impl NodeStore for PgNodeStore {
    fn set_typed_hooks(&self, hooks: Arc<dyn TypedHooks>) {
        let _ = self.hooks.set(hooks);
    }

    fn set_cursor_key(&self, key: [u8; 32]) {
        *self.cursor_key.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    async fn root(&self, ctx: &Context) -> Result<Node> {
        let mut c = self.conn(ctx).await?;
        let sql =
            format!("select {COLS} from nodes n where n.tenant_id = $1 and n.parent_id is null");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(rules::node_not_found)?;
        let root = node_of(&row)?;
        c.commit().await?;
        match self.require(ctx, root.node.id, Role::View).await {
            Err(e) if rules::is_not_found(&e) => return Err(Error::permission_denied()),
            other => other?,
        }
        self.out(ctx, root.node).await
    }

    async fn create(&self, ctx: &Context, req: NewNode) -> Result<Written<Node>> {
        let name = validate_name(&req.name)?;
        let link = super::memory::check_new_kind(&req)?;
        let owner = rules::owner_of(ctx)?;
        self.require(ctx, req.parent_id, Role::Edit).await?;
        let parent = self.live(ctx, req.parent_id).await?;
        typed::check_parent(&parent.node, "the parent is not a folder")?;
        if let Some(l) = &link {
            self.live(ctx, l.target).await?;
            let p = match l.kind {
                LinkKind::Shortcut => Permission::View,
                LinkKind::Member => Permission::Share,
            };
            self.require(ctx, l.target, p).await?;
        }
        let mut t = if link.as_ref().is_some_and(|l| l.kind == LinkKind::Member) {
            let mut t = self.begin_tree(ctx).await?;
            lock_tree(&mut t.tx, ctx.tenant).await?;
            t
        } else {
            self.begin(ctx).await?
        };
        load_live(&mut t.tx, ctx.tenant, req.parent_id).await?;
        if let Some(l) = &link {
            load_live(&mut t.tx, ctx.tenant, l.target).await?;
        }
        let name = pick_name(
            &mut t.tx,
            ctx.tenant,
            req.parent_id,
            None,
            &name,
            req.kind,
            req.on_conflict,
        )
        .await?;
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
        Self::insert(&mut t, &node).await?;
        if let Some(target) = rules::member_target(&node) {
            refuse_view_loop(&mut t.tx, ctx.tenant, &[(target, req.parent_id)]).await?;
        }
        let change = Self::journal(
            &mut t,
            ctx,
            node.id,
            Some(node.revision),
            EventType::NodeCreated,
            rules::created_data(&node, None),
        )
        .await?;
        t.updates.extend(rules::created_tuples(&node));
        self.commit(ctx, t).await?;
        let node = self.row(ctx, node.id).await?.node;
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
        let row = self.row(ctx, id).await?;
        if row.node.trashed_at.is_some() {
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
        let mut c = self.conn(ctx).await?;
        let sql =
            format!("select {COLS} from nodes n where n.tenant_id = $1 and n.parent_id is null");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(rules::node_not_found)?;
        let node = descend(&mut c, ctx, node_of(&row)?, &names).await?;
        c.commit().await?;
        self.require(ctx, node.node.id, Role::View).await?;
        self.out(ctx, node.node).await
    }

    async fn get_below(&self, ctx: &Context, folder: NodeId, path: &str) -> Result<Node> {
        let names = split_path(path).map_err(|_| rules::node_not_found())?;
        self.require(ctx, folder, Role::View).await?;
        let from = self.live(ctx, folder).await?;
        let mut c = self.conn(ctx).await?;
        let node = descend(&mut c, ctx, from, &names).await?;
        c.commit().await?;
        self.require(ctx, node.node.id, Role::View).await?;
        self.out(ctx, node.node).await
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
        let p = self.live(ctx, parent).await?;
        // A typed node lists the children its type makes (database branches, card P-3).
        if p.node.kind != NodeKind::Folder && !typed::is_typed(&p.node) {
            return Err(rules::invalid("the node is not a folder"));
        }
        let limit = page.limit() as usize;
        let (cond, ord) = match order {
            ChildOrder::Name => (
                "((n.kind <> 'folder')::int, lower(n.name) collate \"C\", n.id) \
                 > ($3::int, $4::text collate \"C\", $5::uuid)",
                "(n.kind <> 'folder'), lower(n.name) collate \"C\", n.id",
            ),
            ChildOrder::UpdatedAt => (
                "(n.updated_at < $6 or (n.updated_at = $6 and n.id > $5))",
                "n.updated_at desc, n.id",
            ),
            ChildOrder::Size => (
                "(n.size_bytes < $7 or (n.size_bytes = $7 and n.id > $5))",
                "n.size_bytes desc, n.id",
            ),
        };
        let sql = format!(
            "select {COLS}, lower(n.name) as name_key from nodes n \
             where n.tenant_id = $1 and n.parent_id = $2 and n.trashed_at is null \
             and ($5::uuid is null or {cond}) \
             and ($3::int is null or $4::text is null or $6::timestamptz is null \
                  or $7::bigint is null or true) \
             order by {ord} limit $8"
        );
        let sql_ref = &sql;
        let (pairs, next) = crate::paging::scan_page(
            limit,
            // Who sees the folder sees its children, so a full page never ends early.
            crate::paging::DEFAULT_SCAN_PAGE.max(limit + 1),
            after,
            |after: Option<ChildKey>, take| async move {
                let a = after.as_ref();
                let mut c = self.conn(ctx).await?;
                let raw = sqlx::query(sqlx::AssertSqlSafe(sql_ref.clone()))
                    .bind(ctx.tenant.0)
                    .bind(parent.0)
                    .bind(a.map(|k| k.k))
                    .bind(a.map(|k| k.n.clone()))
                    .bind(a.map(|k| k.i))
                    .bind(a.map(|k| from_micros(k.t)))
                    .bind(a.map(|k| k.s))
                    .bind(take as i64)
                    .fetch_all(&mut *c)
                    .await?;
                c.commit().await?;
                raw.iter()
                    .map(|r| {
                        let n = node_of(r)?.node;
                        let mut k = ChildKey::of(&n);
                        k.n = r.try_get("name_key")?;
                        Ok((k, n))
                    })
                    .collect::<Result<Vec<(ChildKey, Node)>>>()
            },
            |(k, _): &(ChildKey, Node)| k.clone(),
            |batch| async move {
                let keys: HashMap<NodeId, ChildKey> =
                    batch.iter().map(|(k, n)| (n.id, k.clone())).collect();
                let nodes: Vec<Node> = batch.into_iter().map(|(_, n)| n).collect();
                let seen = rules::visible(&*self.authz, self, ctx, nodes, Role::View).await?;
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
        let current = self.live(ctx, id).await?.node.name;
        self.require(ctx, id, Role::Edit).await?;
        let name = validate_name_of(&name, Some(&current))?;
        let mut t = self.begin(ctx).await?;
        let row = load(&mut t.tx, ctx.tenant, id, true).await?;
        if row.node.trashed_at.is_some() {
            return Err(rules::node_not_found());
        }
        let Some(parent) = row.node.parent_id else {
            return Err(rules::invalid("the root folder cannot be renamed"));
        };
        rules::check_revision(&row.node, if_revision)?;
        if row.node.name == name {
            drop(t);
            return Ok(Written {
                value: self.out(ctx, row.node).await?,
                change: super::memory::no_change(ctx),
            });
        }
        let name = pick_name(
            &mut t.tx,
            ctx.tenant,
            parent,
            Some(id),
            &name,
            row.node.kind,
            on_conflict,
        )
        .await?;
        let sql = format!(
            "update nodes set name = $3, {} where tenant_id = $1 and id = $2 returning revision",
            touch_sql(4, 5, 6)
        );
        let revision: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .bind(id.0)
            .bind(&name)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .fetch_one(&mut *t.tx)
            .await
            .map_err(name_error(&name))?;
        let data = rules::renamed_data(Some(parent), &row.node.name, &name);
        let change = Self::journal(
            &mut t,
            ctx,
            id,
            Some(revision),
            EventType::NodeRenamed,
            data.clone(),
        )
        .await?;
        let refs: Vec<(NodeId, String)> = typed::typed_ref(&row.node).into_iter().collect();
        let ds = typed::deliveries(
            self.hooks(),
            ctx,
            HookKind::Renamed,
            &refs,
            change.seq,
            change.at,
            &data,
        );
        Self::enqueue(&mut t, ds).await?;
        self.commit(ctx, t).await?;
        let node = self.row(ctx, id).await?.node;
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
        let row = self.live(ctx, id).await?;
        self.require(ctx, id, Role::Manage).await?;
        let wanted = wanted
            .map(|n| validate_name_of(&n, Some(&row.node.name)))
            .transpose()?;
        let Some(old_parent) = row.node.parent_id else {
            return Err(rules::invalid("the root folder cannot be moved"));
        };
        self.require(ctx, req.parent_id, Role::Edit).await?;
        let dest = self.live(ctx, req.parent_id).await?;
        typed::check_parent(&dest.node, "the new parent is not a folder")?;
        // A child of a typed node (a database branch) stays with it (decision 0004-18).
        if old_parent != req.parent_id
            && self
                .row(ctx, old_parent)
                .await
                .is_ok_and(|p| typed::is_typed(&p.node))
        {
            return Err(typed::child_stays());
        }
        if req.parent_id == id || self.ancestors(ctx, req.parent_id).await?.contains(&id) {
            return Err(rules::invalid(
                "a folder cannot move into itself or its own subtree",
            ));
        }
        // Once before the work below, and again under the lock.
        rules::check_revision(&row.node, req.if_revision)?;
        let (checked_targets, _large) = if old_parent != req.parent_id {
            let mut c = self.conn(ctx).await?;
            let targets =
                subtree_member_targets(&mut c, ctx.tenant, id, self.max_move_links()).await?;
            c.commit().await?;
            let turn = self.large.take_in(ctx, held, targets.len())?;
            let list: Vec<NodeId> = targets.iter().copied().collect();
            rules::require_share_targets(&*self.authz, self, ctx, &list).await?;
            (targets, turn)
        } else {
            (HashSet::new(), None)
        };
        let mut t = self.begin_tree(ctx).await?;
        // The shared publication lock before any node lock (`crate::publication::postgres::
        // lock_publications_shared`): a publication save takes it exclusive before its node locks.
        crate::publication::postgres::lock_publications_shared(&mut t.tx, ctx.tenant).await?;
        lock_tree(&mut t.tx, ctx.tenant).await?;
        let row = load(&mut t.tx, ctx.tenant, id, true).await?;
        if row.node.trashed_at.is_some() {
            return Err(rules::node_not_found());
        }
        load_live(&mut t.tx, ctx.tenant, req.parent_id).await?;
        rules::check_revision(&row.node, req.if_revision)?;
        // The checks above and the tuples below depend on the old parent, also when nothing
        // but the name changes (AUTHZ-2, FILES-3).
        if row.node.parent_id != Some(old_parent) {
            return Err(rules::moved_meanwhile());
        }
        let now_targets = if old_parent != req.parent_id {
            let now_targets =
                subtree_member_targets(&mut t.tx, ctx.tenant, id, self.max_move_links()).await?;
            if now_targets.iter().any(|tg| !checked_targets.contains(tg)) {
                return Err(rules::moved_meanwhile());
            }
            now_targets
        } else {
            HashSet::new()
        };
        let wanted = wanted.unwrap_or_else(|| row.node.name.clone());
        if old_parent == req.parent_id && row.node.name == wanted {
            drop(t);
            return Ok(Written {
                value: self.out(ctx, row.node).await?,
                change: super::memory::no_change(ctx),
            });
        }
        let name = pick_name(
            &mut t.tx,
            ctx.tenant,
            req.parent_id,
            Some(id),
            &wanted,
            row.node.kind,
            req.on_conflict,
        )
        .await?;
        let sql = format!(
            "update nodes set parent_id = $3, name = $4, {} where tenant_id = $1 and id = $2 \
             returning revision",
            touch_sql(5, 6, 7)
        );
        let revision: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .bind(id.0)
            .bind(req.parent_id.0)
            .bind(&name)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .fetch_one(&mut *t.tx)
            .await
            .map_err(name_error(&name))?;
        if old_parent != req.parent_id {
            let mut edges = vec![(id, req.parent_id)];
            edges.extend(rules::member_target(&row.node).map(|tg| (tg, req.parent_id)));
            refuse_view_loop(&mut t.tx, ctx.tenant, &edges).await?;
            t.updates
                .push(RelationshipUpdate::Delete(tuples::node_parent(
                    id, old_parent,
                )));
            t.updates
                .push(RelationshipUpdate::Touch(tuples::node_parent(
                    id,
                    req.parent_id,
                )));
            if let Some(tg) = rules::member_target(&row.node) {
                if !has_member_link(&mut t.tx, ctx.tenant, old_parent, tg).await? {
                    t.updates
                        .push(RelationshipUpdate::Delete(tuples::member_link(
                            tg, old_parent,
                        )));
                }
                if now_targets.contains(&tg) {
                    t.updates
                        .push(RelationshipUpdate::Touch(tuples::member_link(
                            tg,
                            req.parent_id,
                        )));
                }
            }
        }
        // Before the move's journal entry: the publication lock comes before the tenant's
        // journal counter in every transaction (`crate::publication` module docs, "Lock order").
        if old_parent != req.parent_id {
            crate::publication::postgres::cleanup_after_move(&mut t.tx, ctx, id, &mut t.updates)
                .await?;
        }
        let data = rules::moved_data(old_parent, req.parent_id, &row.node.name, &name);
        let change = Self::journal(
            &mut t,
            ctx,
            id,
            Some(revision),
            EventType::NodeMoved,
            data.clone(),
        )
        .await?;
        let refs: Vec<(NodeId, String)> = typed::typed_ref(&row.node).into_iter().collect();
        let ds = typed::deliveries(
            self.hooks(),
            ctx,
            HookKind::Moved,
            &refs,
            change.seq,
            change.at,
            &data,
        );
        Self::enqueue(&mut t, ds).await?;
        self.commit(ctx, t).await?;
        let node = self.row(ctx, id).await?.node;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn admit(&self, ctx: &Context, id: NodeId, work: LargeWork) -> Result<Admission> {
        let items = match work {
            LargeWork::Move => {
                self.row(ctx, id).await?;
                self.require(ctx, id, Role::Manage).await?;
                let mut c = self.conn(ctx).await?;
                let targets =
                    subtree_member_targets(&mut c, ctx.tenant, id, self.max_move_links()).await?;
                c.commit().await?;
                targets.len()
            }
            LargeWork::Copy => {
                self.live(ctx, id).await?;
                self.require(ctx, id, Role::View).await?;
                self.sources_of_copy(ctx, id).await?.len()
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
        let current = self.live(ctx, id).await?.node.name;
        self.require(ctx, id, Role::View).await?;
        let wanted = wanted
            .map(|n| validate_name_of(&n, Some(&current)))
            .transpose()?;
        self.require(ctx, req.parent_id, Role::Edit).await?;
        let dest = self.live(ctx, req.parent_id).await?;
        typed::check_parent(&dest.node, "the new parent is not a folder")?;
        if req.parent_id == id || self.ancestors(ctx, req.parent_id).await?.contains(&id) {
            return Err(rules::invalid(
                "a folder cannot be copied into itself or its own subtree",
            ));
        }
        let sources = self.sources_of_copy(ctx, id).await?;
        let _large = self.large.take_in(ctx, held, sources.len())?;
        // Typed nodes (card P-3): each copy is a new typed node of the same provider, with the
        // data that the caller may have (decision 0004-7), after the rules for a new typed node.
        let mut copies: HashMap<NodeId, (String, DataCopy)> = HashMap::new();
        if sources.iter().any(typed::is_typed) {
            let Some(hooks) = self.hooks.get().cloned() else {
                return Err(typed::copy_not_available());
            };
            for src in sources.iter().filter(|n| typed::is_typed(n)) {
                let type_name = src.node_type.clone().unwrap_or_default();
                let provider = hooks
                    .provider_for(&type_name, HookKind::Copied)
                    .ok_or_else(typed::copy_not_available)?;
                hooks.check_new_typed(ctx, &type_name).await?;
                let data = typed::copy_data(&*self.authz, self, ctx, src.id).await?;
                copies.insert(src.id, (provider, data));
            }
        }
        let targets: Vec<NodeId> = sources.iter().filter_map(rules::member_target).collect();
        let views = rules::caller_view(&*self.authz, self, ctx, &targets).await?;
        let shares: HashSet<NodeId> = targets
            .iter()
            .zip(&views)
            .filter(|(_, v)| v.can_share)
            .map(|(t, _)| *t)
            .collect();
        // The chunks of the copied files stay for the copy, also when a garbage collection runs
        // now (card FILES-SAFE, FILES-4). Before the transaction and the limit lock.
        let files: Vec<NodeId> = sources
            .iter()
            .filter(|n| n.kind == NodeKind::File && n.head_version.is_some())
            .map(|n| n.id)
            .collect();
        crate::blobs::postgres::hold_heads(&self.pool, ctx.tenant, &files).await?;
        // The plan counts of the typed copies (card LIMITS-3, T-319): the limit lock of the
        // tenant, taken after the reads above and kept until the copy has committed, so the
        // count and the new typed nodes do not interleave with a create or a plan change.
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

        let mut t = if targets.is_empty() {
            self.begin(ctx).await?
        } else {
            let mut t = self.begin_tree(ctx).await?;
            lock_tree(&mut t.tx, ctx.tenant).await?;
            t
        };
        // With `if_revision` the source is locked too, until the copy has committed: what was read
        // above is the content of that revision. Two nodes are locked in the order of their IDs.
        let mut locked = vec![req.parent_id];
        if if_revision.is_some() {
            locked.push(id);
            locked.sort_unstable();
        }
        for n in locked {
            let row = load_live(&mut t.tx, ctx.tenant, n).await?;
            if n == id {
                rules::check_revision(&row.node, if_revision)?;
            }
        }
        let root_name = pick_name(
            &mut t.tx,
            ctx.tenant,
            req.parent_id,
            None,
            &wanted.unwrap_or_else(|| sources[0].name.clone()),
            sources[0].kind,
            req.on_conflict,
        )
        .await?;
        // A copied member link makes its target depend on the copy, which is inside the new
        // parent: a loop when the new parent's view already follows the target. Such links are
        // copied as shortcuts (`rules::member_link_loop`).
        let mut loops: HashSet<NodeId> = HashSet::new();
        for tg in targets.iter().copied() {
            if tg == req.parent_id || view_reaches(&mut t.tx, ctx.tenant, req.parent_id, tg).await?
            {
                loops.insert(tg);
            }
        }
        let now = crate::now();
        let mut map: HashMap<NodeId, NodeId> = HashMap::new();
        let mut made: Vec<(Node, NodeId)> = Vec::with_capacity(sources.len());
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
                (Some(LinkKind::Member), Some(tg))
                    if !shares.contains(&tg) || loops.contains(&tg) =>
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
            // The node first without content; the version follows after the node entries.
            let mut ins = node.clone();
            ins.head_version = None;
            Self::insert(&mut t, &ins).await?;
            made.push((node, src.id));
        }
        let mut entries: HashMap<NodeId, (ChangeInfo, serde_json::Value)> = HashMap::new();
        for (node, src) in made.iter().skip(1) {
            let data = rules::created_data(node, Some(*src));
            let c = Self::journal(
                &mut t,
                ctx,
                node.id,
                Some(node.revision),
                EventType::NodeCreated,
                data.clone(),
            )
            .await?;
            entries.insert(node.id, (c, data));
        }
        let root_id = made[0].0.id;
        let root_data = rules::copied_data(id, req.parent_id, &root_name, made.len());
        let change = Self::journal(
            &mut t,
            ctx,
            root_id,
            Some(1),
            EventType::NodeCopied,
            root_data.clone(),
        )
        .await?;
        entries.insert(root_id, (change.clone(), root_data));
        // Each copied file gets one version with the head of its source (shared chunks), the
        // `version.created` entry and the new head, in this transaction (the versions area).
        for (src, (node, _)) in sources.iter().zip(made.iter()) {
            if src.kind == NodeKind::File && src.head_version.is_some() {
                crate::blobs::postgres::copy_head(&mut t.tx, ctx, src.id, node.id).await?;
            }
        }
        // Each typed copy: its manifest version (the source's manifest), its head, its
        // `typed_nodes` row (provisioning), the `version.created` entry and the `copied`
        // delivery, in this transaction (the deferred trigger `nodes_typed_row_check`).
        if let Some(hooks) = self.hooks.get().cloned() {
            for (src, (node, _)) in sources.iter().zip(made.iter()) {
                let Some((provider, data)) = copies.get(&src.id) else {
                    continue;
                };
                let head = src
                    .head_version
                    .ok_or_else(|| Error::Internal("nodes: a typed node without a head".into()))?;
                let (manifest, size, hash): (Vec<u8>, i64, Vec<u8>) = sqlx::query_as(
                    "select manifest, size_bytes, content_hash from versions \
                     where tenant_id = $1 and id = $2 and node_id = $3 \
                     and encoding = 'typed_manifest_v1'",
                )
                .bind(ctx.tenant.0)
                .bind(head.0)
                .bind(src.id.0)
                .fetch_optional(&mut *t.tx)
                .await?
                .ok_or_else(|| {
                    Error::Internal("nodes: a typed node without its manifest".into())
                })?;
                let version = VersionId::new();
                let now = crate::now();
                sqlx::query(
                    "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
                     content_hash, content_type, actor_kind, actor, on_behalf_of, created_at, \
                     updated_at) values ($1, $2, $3, $4, $5, $6, $7, 'application/json', $8, $9, \
                     $10, $11, $11)",
                )
                .bind(version.0)
                .bind(ctx.tenant.0)
                .bind(node.id.0)
                .bind(&manifest)
                .bind(TYPED_MANIFEST_ENCODING)
                .bind(size)
                .bind(&hash)
                .bind(ctx.actor.actor.kind)
                .bind(ctx.actor.actor.id.0)
                .bind(ctx.actor.on_behalf_of.map(|u| u.0))
                .bind(now)
                .execute(&mut *t.tx)
                .await?;
                sqlx::query("update nodes set head_version = $3 where tenant_id = $1 and id = $2")
                    .bind(ctx.tenant.0)
                    .bind(node.id.0)
                    .bind(version.0)
                    .execute(&mut *t.tx)
                    .await?;
                let type_name = node.node_type.clone().unwrap_or_default();
                crate::providers::postgres::insert_typed_node(
                    &mut t.tx,
                    &crate::providers::store::NewTypedNode {
                        tenant_id: ctx.tenant,
                        node_id: node.id,
                        provider: provider.clone(),
                        type_name: type_name.clone(),
                        desired_version: version,
                    },
                )
                .await?;
                let mut fixed = [0u8; 32];
                if hash.len() == 32 {
                    fixed.copy_from_slice(&hash);
                }
                Self::journal(
                    &mut t,
                    ctx,
                    node.id,
                    Some(node.revision),
                    EventType::VersionCreated,
                    typed_version_created_data(version, None, size.max(0) as usize, &fixed),
                )
                .await?;
                let (entry, entry_data) = entries
                    .get(&node.id)
                    .ok_or_else(|| Error::Internal("nodes: a copy without its entry".into()))?;
                if let Some(seq) = entry.seq
                    && let Some(d) = typed::delivery(
                        &*hooks,
                        ctx,
                        HookKind::Copied,
                        src.id,
                        &type_name,
                        seq,
                        entry.at,
                        entry_data,
                        Some((node.id, *data)),
                    )
                {
                    crate::providers::postgres::enqueue(&mut t.tx, &d).await?;
                }
            }
        }
        for (node, _) in &made {
            t.updates.extend(rules::created_tuples(node));
        }
        // The limit lock must still hold when the copy commits: Postgres ends a hold that sat
        // idle for 60 s, and a long copy could then commit after another change counted
        // without it (Kimi review of LIMITS-3, finding 1). The check restarts its idle time.
        let mut limits = limits;
        if let (Some(hold), Some(hooks)) = (limits.as_mut(), self.hooks.get()) {
            hooks.confirm_copies(hold).await?;
        }
        self.commit(ctx, t).await?;
        // The typed copies count from here (card LIMITS-3): the lock may go.
        drop(limits);
        let node = self.row(ctx, root_id).await?.node;
        Ok(Written {
            value: self.out(ctx, node).await?,
            change,
        })
    }

    async fn trash(
        &self,
        ctx: &Context,
        id: NodeId,
        if_revision: Option<i64>,
    ) -> Result<Written<Node>> {
        self.row(ctx, id).await?;
        self.require(ctx, id, Role::Manage).await?;
        self.trash_unchecked(ctx, id, if_revision, false).await
    }

    async fn discard_created(&self, ctx: &Context, id: NodeId) -> Result<()> {
        let row = self.row(ctx, id).await?;
        // A discard of this actor that stopped between its trash and its purge (a crash, a
        // failed purge) goes on with the purge.
        if rules::discard_stopped_after_trash(&row.node, row.trash_root, ctx) {
            self.purge_root_as(ctx, id, false, Some(ctx.actor)).await?;
            return Ok(());
        }
        let mut c = self.conn(ctx).await?;
        let has_children: bool = sqlx::query_scalar(
            "select exists (select 1 from nodes where tenant_id = $1 and parent_id = $2)",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .fetch_one(&mut *c)
        .await?;
        c.commit().await?;
        rules::check_discard(&row.node, ctx, has_children)?;
        // The revision read here: a change in between refuses the trash (`412`), and a node
        // that someone else trashed in between is not purged here.
        let trashed = self
            .trash_unchecked(ctx, id, Some(row.node.revision), true)
            .await?;
        if trashed.change.seq.is_none() {
            return Err(rules::not_discardable());
        }
        self.purge_root_as(ctx, id, false, Some(ctx.actor)).await?;
        Ok(())
    }

    async fn restore(
        &self,
        ctx: &Context,
        id: NodeId,
        req: RestoreRequest,
    ) -> Result<Written<Node>> {
        let row = self.trashed_root(ctx, id).await?;
        let windows = self.windows(ctx).await?;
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
                let d = self.live(ctx, p).await?;
                typed::check_parent(&d.node, "the new parent is not a folder")?;
                if p != old_parent
                    && self
                        .row(ctx, old_parent)
                        .await
                        .is_ok_and(|o| typed::is_typed(&o.node))
                {
                    return Err(typed::child_stays());
                }
                p
            }
            None => {
                if self.live(ctx, old_parent).await.is_err() {
                    return Err(rules::conflict(
                        "the old parent folder is gone or in the trash",
                        "restore it into another folder: send parent_id",
                    ));
                }
                old_parent
            }
        };
        let (checked_targets, _large) = if dest != old_parent {
            let mut c = self.conn(ctx).await?;
            let targets =
                subtree_member_targets(&mut c, ctx.tenant, id, self.max_move_links()).await?;
            c.commit().await?;
            let turn = self.large.take(ctx, targets.len())?;
            let list: Vec<NodeId> = targets.iter().copied().collect();
            rules::require_share_targets(&*self.authz, self, ctx, &list).await?;
            (targets, turn)
        } else {
            (HashSet::new(), None)
        };
        let mut t = self.begin_tree(ctx).await?;
        lock_tree(&mut t.tx, ctx.tenant).await?;
        let row = load(&mut t.tx, ctx.tenant, id, true).await?;
        if row.trash_root != Some(id) {
            return Err(rules::conflict(
                "the node is not in the trash",
                "read it again",
            ));
        }
        rules::check_revision(&row.node, req.if_revision)?;
        // Restored, moved and trashed again since the checks.
        if row.node.parent_id != Some(old_parent) {
            return Err(rules::moved_meanwhile());
        }
        if dest != old_parent {
            let now_targets =
                subtree_member_targets(&mut t.tx, ctx.tenant, id, self.max_move_links()).await?;
            if now_targets.iter().any(|tg| !checked_targets.contains(tg)) {
                return Err(rules::moved_meanwhile());
            }
        }
        load_live(&mut t.tx, ctx.tenant, dest).await?;
        let name = pick_name(
            &mut t.tx,
            ctx.tenant,
            dest,
            Some(id),
            &row.node.name,
            row.node.kind,
            req.on_conflict,
        )
        .await?;
        // The typed nodes that come back get `restored` (decision 0004-18).
        let restored: Vec<(Uuid, Option<String>)> = sqlx::query_as(
            "select id, type from nodes where tenant_id = $1 and trash_root = $2 \
             and kind = 'typed'",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .fetch_all(&mut *t.tx)
        .await?;
        let clear = "trashed_at = null, trash_root = null, purge_after = null, \
                     trashed_kind = null, trashed_by = null, trashed_obo = null";
        let sql = format!(
            "update nodes set parent_id = $3, name = $4, {clear}, {} \
             where tenant_id = $1 and id = $2",
            touch_sql(5, 6, 7)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .bind(id.0)
            .bind(dest.0)
            .bind(&name)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .execute(&mut *t.tx)
            .await
            .map_err(name_error(&name))?;
        let sql = format!(
            "update nodes set {clear}, {} where tenant_id = $1 and trash_root = $2",
            touch_sql(3, 4, 5)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .bind(id.0)
            .bind(ctx.actor.actor.kind)
            .bind(ctx.actor.actor.id.0)
            .bind(ctx.actor.on_behalf_of.map(|u| u.0))
            .execute(&mut *t.tx)
            .await?;
        if dest != old_parent {
            t.updates
                .push(RelationshipUpdate::Delete(tuples::node_parent(
                    id, old_parent,
                )));
            t.updates
                .push(RelationshipUpdate::Touch(tuples::node_parent(id, dest)));
            if let Some(tg) = rules::member_target(&row.node)
                && !has_member_link(&mut t.tx, ctx.tenant, old_parent, tg).await?
            {
                t.updates
                    .push(RelationshipUpdate::Delete(tuples::member_link(
                        tg, old_parent,
                    )));
            }
        }
        // The member links that come back give access again (their targets still exist and are
        // not hidden tombstones of purged typed nodes).
        let links: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "with recursive sub(id, depth) as ( \
                 select id, 0 from nodes where tenant_id = $1 and id = $2 \
                 union all \
                 select c.id, sub.depth + 1 from nodes c join sub on c.parent_id = sub.id \
                 where c.tenant_id = $1 and c.trashed_at is null and sub.depth < 10000) \
             select n.link_target, n.parent_id from nodes n join sub on sub.id = n.id \
             where n.tenant_id = $1 and n.link_kind = 'member' \
             and exists ( \
                 select 1 from nodes t where t.tenant_id = $1 and t.id = n.link_target \
                 and t.trash_root is distinct from ( \
                     select r.id from nodes r where r.tenant_id = $1 and r.parent_id is null \
                 ) \
             )",
        )
        .bind(ctx.tenant.0)
        .bind(id.0)
        .fetch_all(&mut *t.tx)
        .await?;
        let mut edges = vec![(id, dest)];
        edges.extend(links.iter().map(|(tg, p)| (NodeId(*tg), NodeId(*p))));
        refuse_view_loop(&mut t.tx, ctx.tenant, &edges).await?;
        for (tg, p) in links {
            t.updates
                .push(RelationshipUpdate::Touch(tuples::member_link(
                    NodeId(tg),
                    NodeId(p),
                )));
        }
        let node = load(&mut t.tx, ctx.tenant, id, false).await?.node;
        let data = rules::restored_data(dest, old_parent, &name);
        let change = Self::journal(
            &mut t,
            ctx,
            id,
            Some(node.revision),
            EventType::NodeRestored,
            data.clone(),
        )
        .await?;
        let refs: Vec<(NodeId, String)> = restored
            .into_iter()
            .filter_map(|(n, ty)| ty.map(|ty| (NodeId(n), ty)))
            .collect();
        let ds = typed::deliveries(
            self.hooks(),
            ctx,
            HookKind::Restored,
            &refs,
            change.seq,
            change.at,
            &data,
        );
        Self::enqueue(&mut t, ds).await?;
        self.commit(ctx, t).await?;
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
            .map(|c| crate::paging::open_value::<(i64, Uuid)>(&key, op, ctx, c))
            .transpose()?;
        let admin = self.is_admin(ctx).await?;
        if all && !admin {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "only tenant admins can list the whole trash (all=true)",
                )
                .with_hint("leave out all=true"),
            ));
        }
        let windows = self.windows(ctx).await?;
        let oldest = windows.oldest(all, crate::now());
        let limit = page.limit() as usize;
        let budget = self
            .trash_scan_page
            .load(std::sync::atomic::Ordering::Relaxed);
        let sql_first = format!(
            "select {COLS} from nodes n where n.tenant_id = $1 \
             and n.trash_root = n.id and n.trashed_at >= $2 \
             order by n.trashed_at desc, n.id limit $3"
        );
        let sql_after = format!(
            "select {COLS} from nodes n where n.tenant_id = $1 \
             and n.trash_root = n.id and n.trashed_at >= $2 \
             and (n.trashed_at < $4 or (n.trashed_at = $4 and n.id > $5)) \
             order by n.trashed_at desc, n.id limit $3"
        );
        let sql_first_ref = &sql_first;
        let sql_after_ref = &sql_after;
        let pos = |n: &Node| (rules::micros(n.trashed_at.unwrap_or(n.updated_at)), n.id.0);
        let (items, next) =
            crate::paging::scan_page(
                limit,
                budget,
                after,
                |after: Option<(i64, Uuid)>, take| async move {
                    let mut c = self.conn(ctx).await?;
                    let query = match after {
                        None => sqlx::query(sqlx::AssertSqlSafe(sql_first_ref.clone())),
                        Some(_) => sqlx::query(sqlx::AssertSqlSafe(sql_after_ref.clone())),
                    }
                    .bind(ctx.tenant.0)
                    .bind(oldest)
                    .bind(take as i64);
                    let query = match after {
                        Some((t, i)) => query.bind(from_micros(t)).bind(i),
                        None => query,
                    };
                    let raw = query.fetch_all(&mut *c).await?;
                    c.commit().await?;
                    raw.iter()
                        .map(|r| Ok(node_of(r)?.node))
                        .collect::<Result<Vec<Node>>>()
                },
                pos,
                |batch| async move {
                    rules::visible(&*self.authz, self, ctx, batch, Role::Manage).await
                },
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
            .map(|c| crate::paging::open_value::<(i64, Uuid)>(&key, &op, ctx, c))
            .transpose()?;
        let admin = self.is_admin(ctx).await?;
        if all && !admin {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "only tenant admins can list the whole trash (all=true)",
                )
                .with_hint("leave out all=true"),
            ));
        }
        let windows = self.windows(ctx).await?;
        let oldest = windows.oldest(all, crate::now());
        let limit = page.limit() as usize;
        // Every node of a trashed subtree carries the root's `trashed_at` and `trash_root`. Only
        // typed nodes (the route passes only `webapp`); the scan below stops at the store's scan
        // page (card LIM-1). The index `nodes_trashed_typed_idx` (migration 0025) serves the
        // filter and the order.
        // Two statements, so the cursor is always an index bound: a `$3 is null or ...` form
        // cannot bound a generic plan, and a late page would read every row before the cursor
        // (Kimi review of LIM-1, finding 6; as `app_deployment_ids_after`).
        let sql_first = format!(
            "select {COLS} from nodes n where n.tenant_id = $1 \
             and n.trash_root is not null and n.kind = 'typed' and n.trashed_at >= $2 \
             and n.trash_root <> (select r.id from nodes r where r.tenant_id = $1 \
                 and r.parent_id is null) \
             and lower(n.type) = lower($4) \
             order by n.trashed_at desc, n.id limit $3"
        );
        let sql_after = format!(
            "select {COLS} from nodes n where n.tenant_id = $1 \
             and n.trash_root is not null and n.kind = 'typed' and n.trashed_at >= $2 \
             and n.trash_root <> (select r.id from nodes r where r.tenant_id = $1 \
                 and r.parent_id is null) \
             and lower(n.type) = lower($4) \
             and (n.trashed_at < $5 or (n.trashed_at = $5 and n.id > $6)) \
             order by n.trashed_at desc, n.id limit $3"
        );
        let budget = self
            .trash_scan_page
            .load(std::sync::atomic::Ordering::Relaxed);
        let sql_first_ref = &sql_first;
        let sql_after_ref = &sql_after;
        let (items, next) = crate::paging::scan_page(
            limit,
            budget,
            after,
            |after: Option<(i64, Uuid)>, take| async move {
                let mut c = self.conn(ctx).await?;
                let query = match after {
                    None => sqlx::query(sqlx::AssertSqlSafe(sql_first_ref.clone())),
                    Some(_) => sqlx::query(sqlx::AssertSqlSafe(sql_after_ref.clone())),
                }
                .bind(ctx.tenant.0)
                .bind(oldest)
                .bind(take as i64)
                .bind(node_type);
                let query = match after {
                    Some((t, i)) => query.bind(from_micros(t)).bind(i),
                    None => query,
                };
                let raw = query.fetch_all(&mut *c).await?;
                c.commit().await?;
                raw.iter()
                    .map(|r| {
                        let row = node_of(r)?;
                        let root = row.trash_root.ok_or_else(|| {
                            Error::Internal("nodes: a trashed node without a root".into())
                        })?;
                        Ok((row.node, root))
                    })
                    .collect::<Result<Vec<(Node, NodeId)>>>()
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
        let windows = self.windows(ctx).await?;
        windows.check_purge(self.is_admin(ctx).await?)?;
        let change = self.purge_root(ctx, id, false).await?;
        Ok(Written { value: (), change })
    }

    async fn empty_trash(&self, ctx: &Context) -> Result<(u32, Option<ChangeInfo>)> {
        let windows = self.windows(ctx).await?;
        let admin = self.is_admin(ctx).await?;
        if windows.check_purge(admin).is_err() {
            return Ok((0, None));
        }
        let oldest = windows.oldest(admin, crate::now());
        let mut c = self.conn(ctx).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "select id from nodes where tenant_id = $1 and trash_root = id \
             and trashed_at >= $2 order by trashed_at, id",
        )
        .bind(ctx.tenant.0)
        .bind(oldest)
        .fetch_all(&mut *c)
        .await?;
        c.commit().await?;
        let roots: Vec<NodeId> = ids.into_iter().map(NodeId).collect();
        let views = rules::caller_view(&*self.authz, self, ctx, &roots).await?;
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
                    if matches!(e.code, ErrorCode::NotFound | ErrorCode::Conflict) => {}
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
        let oldest = self.windows(&ctx).await?.oldest(true, now);
        // A root is its own `trash_root`; the hidden tombstones of typed nodes (module docs) have
        // the tenant root there and no `purge_after`. `waits` has the folders above each root whose
        // own period is not over: a purge of them would take it along (`purge_root_as` refuses it),
        // and they must not fill the places of the round.
        const DUE: &str = "select r.id, r.purge_after from nodes r where r.tenant_id = $1 \
             and r.trashed_at is not null and r.id = r.trash_root and r.parent_id is not null \
             and r.trashed_at < $3 and r.purge_after <= $2 \
             and not exists (select 1 from waits where waits.id = r.id)";
        const WAITS: &str = "with recursive waits(id) as ( \
             select c.parent_id from nodes c where c.tenant_id = $1 and c.trashed_at is not null \
             and c.trash_root = c.id and not coalesce(c.purge_after <= $2 and c.trashed_at < $3, false) \
             union select f.parent_id from waits join nodes f on f.id = waits.id \
             where f.tenant_id = $1 and f.trashed_at is not null)";
        let mut c = self.conn(&ctx).await?;
        let (due, nodes, bytes): (i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{WAITS}, due as ({DUE}) select (select count(*) from due), count(n.id), \
             coalesce(sum(n.size_bytes), 0)::bigint from nodes n \
             where n.tenant_id = $1 and n.trash_root in (select id from due)"
        )))
        .bind(tenant.0)
        .bind(now)
        .bind(oldest)
        .fetch_one(&mut *c)
        .await?;
        let mut report = super::trash_sweep::ExpiredTrash {
            due: due.max(0) as u64,
            nodes: nodes.max(0) as u64,
            bytes,
            ..Default::default()
        };
        let roots: Vec<Uuid> = if dry_run || due == 0 {
            Vec::new()
        } else {
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "{WAITS}, due as ({DUE}) select id from due order by purge_after, id limit $4"
            )))
            .bind(tenant.0)
            .bind(now)
            .bind(oldest)
            .bind(limit as i64)
            .fetch_all(&mut *c)
            .await?
        };
        c.commit().await?;
        for root in roots {
            match self.purge_root(&ctx, NodeId(root), true).await {
                Ok(_) => report.purged += 1,
                // Restored, trashed again or purged since the list was read. Not a busy tree, which
                // has the same code (card TREE-1): that root stays for the next round.
                Err(Error::Api(e))
                    if e.retry_after.is_none()
                        && matches!(e.code, ErrorCode::NotFound | ErrorCode::Conflict) => {}
                Err(e) => {
                    report.failed += 1;
                    tracing::warn!(%tenant, node = %root, error = %e, "an expired root stays in the trash");
                }
            }
        }
        Ok(report)
    }

    async fn path_of(&self, ctx: &Context, id: NodeId) -> Result<String> {
        let mut c = self.conn(ctx).await?;
        let mut up = ancestors_with_names(&mut c, ctx.tenant, id).await?;
        let me = load(&mut c, ctx.tenant, id, false).await?;
        c.commit().await?;
        up.push((id, me.node.name));
        let chain: Vec<NodeId> = up.iter().map(|(n, _)| *n).collect();
        let names: HashMap<NodeId, String> = up.into_iter().collect();
        super::memory::path_from(&*self.authz, self, ctx, &chain, &names).await
    }

    async fn ancestors(&self, ctx: &Context, id: NodeId) -> Result<Vec<NodeId>> {
        let mut c = self.conn(ctx).await?;
        let up = ancestors_with_names(&mut c, ctx.tenant, id).await?;
        c.commit().await?;
        Ok(up.into_iter().map(|(n, _)| n).collect())
    }

    async fn inside(&self, ctx: &Context, root: NodeId, ids: &[NodeId]) -> Result<HashSet<NodeId>> {
        let mut c = self.conn(ctx).await?;
        let inside = inside(&mut c, ctx.tenant, root, ids).await?;
        c.commit().await?;
        Ok(inside)
    }

    async fn is_trashed(&self, ctx: &Context, id: NodeId) -> Result<bool> {
        // Also true for a tombstone: its provider asks while it ends the app.
        let mut c = self.conn(ctx).await?;
        let r = load(&mut c, ctx.tenant, id, false).await?;
        c.commit().await?;
        Ok(r.node.trashed_at.is_some())
    }

    async fn ancestor_nodes(&self, ctx: &Context, id: NodeId) -> Result<Vec<Node>> {
        let mut c = self.conn(ctx).await?;
        let up = ancestors_with_names(&mut c, ctx.tenant, id).await?;
        let mut out = Vec::with_capacity(up.len());
        for (a, _) in up {
            out.push(load(&mut c, ctx.tenant, a, false).await?.node);
        }
        c.commit().await?;
        Ok(out)
    }
}
