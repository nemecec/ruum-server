//! Postgres publication store (`project_publications`, migrations 0011 and 0039).
//!
//! Every write runs in one transaction with `ruum.tenant_id` set (forced row-level security):
//! locks the project folder row, checks `If-Match`, re-verifies that every published item is
//! still live, inside the project folder and childless, updates `project_publications`, updates
//! affected `apps.settings` / `apps.access`, enqueues the relationship tuple diff in
//! `authz_outbox` and appends `project.publication_changed` to the journal.
//!
//! [`cleanup_after_move`] and [`cleanup_after_trash`] run inside `PgNodeStore`'s own move and
//! trash transactions so removing an escaped or trashed item and its tuple commits atomically
//! with the node change.

use super::{
    Audience, ItemKind, PublicationItem, PublicationRow, PublicationStore, PublishedDatabase,
    app_access_plan, item_not_publishable, next_app_settings, publication_changed_data, tuple_diff,
};
use crate::actor::Context;
use crate::apps::settings::{Access, AppSettings};
use crate::apps::store::settings_changed_data;
use crate::authz::{Authz, RelationshipUpdate, outbox};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId};
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{ChangeInfo, EventType, NewEntry};
use crate::nodes::{NodeKind, rules as node_rules};
use async_trait::async_trait;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// Postgres `project_publications` store.
pub struct PgPublicationStore {
    pool: PgPool,
    authz: Arc<dyn Authz>,
}

impl PgPublicationStore {
    pub fn new(pool: PgPool, authz: Arc<dyn Authz>) -> Self {
        Self { pool, authz }
    }
}

fn decode_row(r: &PgRow) -> Result<PublicationRow> {
    let items_json: Value = r.try_get("items")?;
    let items: Vec<PublicationItem> = serde_json::from_value(items_json)
        .map_err(|e| Error::Internal(format!("project_publications.items: {e}")))?;
    let prev_json: Value = r.try_get("app_previous_access")?;
    let app_previous_access: BTreeMap<NodeId, Access> = serde_json::from_value(prev_json)
        .map_err(|e| Error::Internal(format!("project_publications.app_previous_access: {e}")))?;
    Ok(PublicationRow {
        tenant_id: TenantId(r.try_get("tenant_id")?),
        project_node_id: NodeId(r.try_get("project_node_id")?),
        audience: r.try_get("audience")?,
        items,
        app_previous_access,
        updated_by: r.try_get::<Option<Uuid>, _>("updated_by")?.map(UserId),
        updated_at: r.try_get("updated_at")?,
    })
}

async fn load_all_locked(conn: &mut PgConnection, tenant: TenantId) -> Result<Vec<PublicationRow>> {
    let rows = sqlx::query(
        "select tenant_id, project_node_id, audience, items, app_previous_access, \
         updated_by, updated_at from project_publications where tenant_id = $1 \
         order by project_node_id for update",
    )
    .bind(tenant.0)
    .fetch_all(conn)
    .await?;
    rows.iter().map(decode_row).collect()
}

async fn load_app_settings_locked(
    conn: &mut PgConnection,
    tenant: TenantId,
    ids: &[NodeId],
) -> Result<HashMap<NodeId, AppSettings>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut sorted: Vec<Uuid> = ids.iter().map(|id| id.0).collect();
    sorted.sort();
    sorted.dedup();
    let rows = sqlx::query(
        "select node_id, settings from apps where tenant_id = $1 and node_id = any($2) \
         order by node_id for update",
    )
    .bind(tenant.0)
    .bind(sorted)
    .fetch_all(conn)
    .await?;
    let mut out = HashMap::with_capacity(rows.len());
    for r in rows {
        let id = NodeId(r.try_get("node_id")?);
        let settings: Value = r.try_get("settings")?;
        out.insert(id, AppSettings::from_stored(&settings));
    }
    Ok(out)
}

async fn apply_app_access_tx(
    conn: &mut PgConnection,
    ctx: &Context,
    current: &HashMap<NodeId, AppSettings>,
    changes: &[(NodeId, Access)],
) -> Result<()> {
    for &(app_id, target) in changes {
        let Some(cur) = current.get(&app_id) else {
            continue;
        };
        if cur.access == target {
            continue;
        }
        let next = next_app_settings(cur, target);
        let stored =
            serde_json::to_value(&next).map_err(|e| Error::Internal(format!("settings: {e}")))?;
        sqlx::query(
            "update apps set settings = $3, access = $4, updated_at = now() \
             where tenant_id = $1 and node_id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(app_id.0)
        .bind(stored)
        .bind(next.access.as_str())
        .execute(&mut *conn)
        .await?;
        let data = settings_changed_data(&["access"], &next);
        append(
            &mut *conn,
            ctx,
            NewEntry {
                node_id: Some(app_id),
                revision: None,
                event: EventType::AppSettingsChanged,
                data,
            },
        )
        .await?;
    }
    Ok(())
}

/// Takes the tenant's publication lock (a transaction-scoped advisory lock). Every writer of
/// `project_publications` takes it before it reads the rows: `load_all_locked` locks only rows
/// that exist, so without it two first publications of the same app (nested projects) would not
/// see each other and could record `public` as the app's previous access (Kimi review of V-1a, 2).
///
/// A save and a revocation take it in exclusive mode. A move or a trash takes it in shared mode
/// ([`lock_publications_shared`]) before its first node lock, so a save never runs at the same
/// time as a move or a trash of its tenant. Two moves or trashes do not wait for each other here;
/// they do at the tree lock, which comes next (`nodes::postgres::lock_tree`, card TREE-1).
pub(crate) async fn lock_publications(conn: &mut PgConnection, tenant: TenantId) -> Result<()> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('ruum.project_publications:' || $1::text, 0))")
        .bind(tenant.0)
        .execute(conn)
        .await?;
    Ok(())
}

/// The tenant's publication lock in shared mode. `PgNodeStore::move_node` and `trash` take it
/// first in their transactions, before they lock any node row (Kimi's independent review of V-1a
/// round 2, finding 3). A save takes the lock in exclusive mode before its node locks. So a save
/// and a move or trash never hold node rows while they wait for each other: before, a save that
/// held share locks on an item's path and waited for the project folder deadlocked with a trash
/// of that folder, which held the folder and waited for the item rows.
///
/// The move and trash cleanups ([`cleanup_after_move`], [`cleanup_after_trash`]) run under this
/// shared lock. They never insert a publication row (only a save does), so the row locks of
/// `load_all_locked` serialize two cleanups that run at the same time.
pub(crate) async fn lock_publications_shared(
    conn: &mut PgConnection,
    tenant: TenantId,
) -> Result<()> {
    sqlx::query(
        "select pg_advisory_xact_lock_shared(hashtextextended('ruum.project_publications:' || $1::text, 0))",
    )
    .bind(tenant.0)
    .execute(conn)
    .await?;
    Ok(())
}

/// The tenant's public-apps approval as committed now (read after the publication lock, so a
/// revocation that held the lock is seen).
async fn public_apps_approved(conn: &mut PgConnection, tenant: TenantId) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "select public_apps_approved_at is not null from tenant_app_settings where tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_optional(conn)
    .await?
    .unwrap_or(false))
}

/// True when some publication of the tenant publishes anything (the cheap check of the move and
/// trash hooks; they run under the shared publication lock, so no save commits a first
/// publication between this check and the end of their transaction).
async fn any_published(conn: &mut PgConnection, tenant: TenantId) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "select exists (select 1 from project_publications where tenant_id = $1 \
         and (audience <> 'private' or items <> '[]'::jsonb))",
    )
    .bind(tenant.0)
    .fetch_one(conn)
    .await?)
}

/// Locks (`for share`) each item and every folder between it and `project_id`, so a concurrent
/// move or trash of the item or of a folder on that path waits for this transaction, or this
/// transaction waits for it and then sees the new tree (Kimi review of V-1a, 1). A move or trash
/// updates the row of the node it moves or trashes, which these share locks block. Rows are
/// locked in id order. Called after the exclusive publication lock and before the project folder
/// is locked. A move or a trash takes the shared publication lock before its first node lock, so
/// it never holds a node row that this transaction waits for (Kimi's independent review of V-1a
/// round 2, finding 3).
async fn lock_item_paths(
    conn: &mut PgConnection,
    tenant: TenantId,
    project_id: NodeId,
    items: &[PublicationItem],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let item_ids: Vec<Uuid> = items.iter().map(|i| i.node_id.0).collect();
    let mut path: Vec<Uuid> = sqlx::query_scalar(
        "with recursive anc(id, parent_id, depth) as ( \
             select id, parent_id, 0 from nodes where tenant_id = $1 and id = any($2) \
             union all \
             select n.id, n.parent_id, anc.depth + 1 from nodes n \
             join anc on n.id = anc.parent_id \
             where n.tenant_id = $1 and n.id <> $3 and anc.depth < 1000 \
         ) select distinct id from anc",
    )
    .bind(tenant.0)
    .bind(&item_ids)
    .bind(project_id.0)
    .fetch_all(&mut *conn)
    .await?;
    path.sort();
    sqlx::query("select id from nodes where tenant_id = $1 and id = any($2) order by id for share")
        .bind(tenant.0)
        .bind(&path)
        .fetch_all(&mut *conn)
        .await?;
    Ok(())
}

/// Checks inside the transaction that `item` is a live publishable node inside `project_id`
/// (closes TOCTOU races between service validation and commit):
/// - `ItemKind::App`: typed `webapp` node with no live children (V-1a);
/// - `ItemKind::Database`: live non-branch typed `database` node (V-1b; branches are refused;
///   child branches are allowed because `public_schema_reader` is non-inheriting).
async fn verify_item_in_tx(
    conn: &mut PgConnection,
    tenant: TenantId,
    project_id: NodeId,
    item: &PublicationItem,
    index: usize,
) -> Result<()> {
    let row: Option<(NodeKind, Option<String>)> = sqlx::query_as(
        "select kind, type from nodes \
         where tenant_id = $1 and id = $2 and trashed_at is null for share",
    )
    .bind(tenant.0)
    .bind(item.node_id.0)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((kind, node_type)) = row else {
        return Err(node_rules::node_not_found());
    };
    match item.kind {
        ItemKind::App => {
            if kind != NodeKind::Typed || node_type.as_deref() != Some(crate::apps::NODE_TYPE) {
                return Err(item_not_publishable(
                    index,
                    "only web app nodes can be published as kind app",
                ));
            }
            let has_child: bool = sqlx::query_scalar(
                "select exists (select 1 from nodes \
                 where tenant_id = $1 and parent_id = $2 and trashed_at is null)",
            )
            .bind(tenant.0)
            .bind(item.node_id.0)
            .fetch_one(&mut *conn)
            .await?;
            if has_child {
                return Err(item_not_publishable(
                    index,
                    "a node with child nodes cannot be published",
                ));
            }
        }
        ItemKind::Database => {
            if kind != NodeKind::Typed || node_type.as_deref() != Some(crate::databases::NODE_TYPE)
            {
                return Err(item_not_publishable(
                    index,
                    "only database nodes can be published as kind database",
                ));
            }
            let is_branch: Option<bool> = sqlx::query_scalar(
                "select branch_of is not null from databases \
                 where tenant_id = $1 and node_id = $2",
            )
            .bind(tenant.0)
            .bind(item.node_id.0)
            .fetch_optional(&mut *conn)
            .await?;
            match is_branch {
                None => {
                    return Err(Error::Api(
                        ApiError::new(ErrorCode::Conflict, "the database is still being set up")
                            .with_hint("database_not_ready"),
                    ));
                }
                Some(true) => {
                    return Err(item_not_publishable(
                        index,
                        "a database branch cannot be published; publish the live database instead",
                    ));
                }
                Some(false) => {}
            }
        }
        ItemKind::Repo | ItemKind::Issues => {
            return Err(item_not_publishable(
                index,
                "this item kind cannot be published",
            ));
        }
    }
    let inside: bool = sqlx::query_scalar(
        "with recursive anc(id, parent_id, depth) as ( \
             select id, parent_id, 0 from nodes where tenant_id = $1 and id = $2 \
             union all \
             select n.id, n.parent_id, anc.depth + 1 from nodes n \
             join anc on n.id = anc.parent_id \
             where n.tenant_id = $1 and anc.depth < 1000 \
         ) \
         select exists (select 1 from anc where parent_id = $3)",
    )
    .bind(tenant.0)
    .bind(item.node_id.0)
    .bind(project_id.0)
    .fetch_one(&mut *conn)
    .await?;
    if !inside {
        return Err(item_not_publishable(
            index,
            "the item is not inside this project folder",
        ));
    }
    Ok(())
}

async fn upsert_publication_tx(conn: &mut PgConnection, row: &PublicationRow) -> Result<()> {
    let items_json = serde_json::to_value(&row.items)
        .map_err(|e| Error::Internal(format!("project_publications.items: {e}")))?;
    let prev_json = serde_json::to_value(&row.app_previous_access)
        .map_err(|e| Error::Internal(format!("project_publications.app_previous_access: {e}")))?;
    sqlx::query(
        "insert into project_publications \
             (tenant_id, project_node_id, audience, items, app_previous_access, \
              updated_by, updated_at) \
         values ($1, $2, $3, $4, $5, $6, $7) \
         on conflict (tenant_id, project_node_id) do update set \
             audience = excluded.audience, \
             items = excluded.items, \
             app_previous_access = excluded.app_previous_access, \
             updated_by = excluded.updated_by, \
             updated_at = excluded.updated_at",
    )
    .bind(row.tenant_id.0)
    .bind(row.project_node_id.0)
    .bind(row.audience)
    .bind(items_json)
    .bind(prev_json)
    .bind(row.updated_by.map(|u| u.0))
    .bind(row.updated_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[async_trait]
impl PublicationStore for PgPublicationStore {
    async fn get(&self, tenant: TenantId, project: NodeId) -> Result<Option<PublicationRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(
            "select tenant_id, project_node_id, audience, items, app_previous_access, \
             updated_by, updated_at from project_publications \
             where tenant_id = $1 and project_node_id = $2",
        )
        .bind(tenant.0)
        .bind(project.0)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(decode_row).transpose()
    }

    async fn signed_in_lists(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let listed: bool = sqlx::query_scalar(
            "select exists (select 1 from project_publications \
             where tenant_id = $1 and audience = 'signed_in' \
             and items @> jsonb_build_array(jsonb_build_object('node_id', $2::text, 'kind', 'app')))",
        )
        .bind(tenant.0)
        .bind(node.0)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(listed)
    }

    async fn published_database(
        &self,
        tenant: TenantId,
        database: NodeId,
        signed_in: bool,
    ) -> Result<Option<PublishedDatabase>> {
        let mut tx = crate::db_pool::begin_tenant_with_timeout(
            &self.pool,
            tenant,
            crate::db_pool::PUBLIC_CORE_STATEMENT_TIMEOUT,
            crate::db_pool::PUBLIC_CORE_LOCK_TIMEOUT,
        )
        .await?;
        let rows = sqlx::query(
            "select audience, items from project_publications \
             where tenant_id = $1 and (audience = 'public' or ($2 and audience = 'signed_in')) \
             and items @> jsonb_build_array(jsonb_build_object('node_id', $3::text, 'kind', 'database'))",
        )
        .bind(tenant.0)
        .bind(signed_in)
        .bind(database.0)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut public_tables = BTreeSet::new();
        let mut signed_in_tables = BTreeSet::new();
        for r in &rows {
            let audience: Audience = r.try_get("audience")?;
            let target = match audience {
                Audience::Public => &mut public_tables,
                Audience::SignedIn if signed_in => &mut signed_in_tables,
                _ => continue,
            };
            let items_json: Value = r.try_get("items")?;
            let items: Vec<PublicationItem> = serde_json::from_value(items_json)
                .map_err(|e| Error::Internal(format!("project_publications.items: {e}")))?;
            for item in items {
                if item.node_id == database
                    && item.kind == ItemKind::Database
                    && let Some(schema) = item.public_schema
                {
                    for entry in schema {
                        target.insert(entry);
                    }
                }
            }
        }
        if public_tables.is_empty() && signed_in_tables.is_empty() {
            return Ok(None);
        }
        Ok(Some(PublishedDatabase {
            public_tables: public_tables.into_iter().collect(),
            signed_in_tables: signed_in_tables.into_iter().collect(),
        }))
    }

    async fn save(
        &self,
        ctx: &Context,
        project: NodeId,
        if_revision: Option<i64>,
        audience: Audience,
        items: Vec<PublicationItem>,
        updated_by: UserId,
    ) -> Result<(PublicationRow, i64, ChangeInfo)> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;

        // The publication lock first, before any node lock: a move or a trash takes it in shared
        // mode before its own node locks, so the two never wait for each other's node rows
        // (`lock_publications_shared`). It also comes before the journal counter (module docs of
        // [`super`], "Lock order").
        lock_publications(&mut tx, ctx.tenant).await?;

        // Lock the paths from the items up to the project folder (see `lock_item_paths`).
        lock_item_paths(&mut tx, ctx.tenant, project, &items).await?;

        // Lock the project folder and check `If-Match` atomically.
        let folder: Option<(i64, NodeKind)> = sqlx::query_as(
            "select revision, kind from nodes \
             where tenant_id = $1 and id = $2 and trashed_at is null for update",
        )
        .bind(ctx.tenant.0)
        .bind(project.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((current_rev, kind)) = folder else {
            return Err(node_rules::node_not_found());
        };
        if kind != NodeKind::Folder {
            return Err(super::validation_at(
                "/",
                "only a folder can be published as a project",
                "project_not_a_folder",
            ));
        }
        if if_revision.is_some_and(|r| r != current_rev) {
            return Err(node_rules::precondition_failed());
        }

        for (idx, item) in items.iter().enumerate() {
            verify_item_in_tx(&mut tx, ctx.tenant, project, item, idx).await?;
        }

        // The approval again, under the publication lock: a revocation changes it and closes the
        // publications under this lock in one transaction, so this save either committed before
        // (and the revocation closes it) or reads the revocation here (T-199).
        if audience != Audience::Private && !public_apps_approved(&mut tx, ctx.tenant).await? {
            return Err(super::public_apps_not_allowed());
        }
        let all = load_all_locked(&mut tx, ctx.tenant).await?;
        let old = all.iter().find(|r| r.project_node_id == project).cloned();
        let others: Vec<PublicationRow> = all
            .into_iter()
            .filter(|r| r.project_node_id != project)
            .collect();

        let old_audience = old.as_ref().map_or(Audience::Private, |r| r.audience);
        let old_items = old.as_ref().map_or_else(Vec::new, |r| r.items.clone());
        let old_prev = old
            .as_ref()
            .map_or_else(BTreeMap::new, |r| r.app_previous_access.clone());

        let app_ids: Vec<NodeId> = old_items
            .iter()
            .chain(items.iter())
            .filter(|i| i.kind == ItemKind::App)
            .map(|i| i.node_id)
            .collect();
        let app_settings = load_app_settings_locked(&mut tx, ctx.tenant, &app_ids).await?;
        let current_access: HashMap<NodeId, Access> =
            app_settings.iter().map(|(&id, s)| (id, s.access)).collect();

        let updates = tuple_diff(old_audience, &old_items, audience, &items, &others);
        let (new_prev, access_changes) = app_access_plan(
            old_audience,
            &old_items,
            &old_prev,
            audience,
            &items,
            &others,
            &current_access,
        );

        let now = crate::now();
        let row = PublicationRow {
            tenant_id: ctx.tenant,
            project_node_id: project,
            audience,
            items,
            app_previous_access: new_prev,
            updated_by: Some(updated_by),
            updated_at: now,
        };
        upsert_publication_tx(&mut tx, &row).await?;

        let new_revision: i64 = sqlx::query_scalar(
            "update nodes set revision = revision + 1, updated_at = $3, \
             updated_kind = $4, updated_by = $5, updated_obo = $6 \
             where tenant_id = $1 and id = $2 returning revision",
        )
        .bind(ctx.tenant.0)
        .bind(project.0)
        .bind(now)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_one(&mut *tx)
        .await?;

        apply_app_access_tx(&mut tx, ctx, &app_settings, &access_changes).await?;

        let outbox_id = if !updates.is_empty() {
            Some(outbox::enqueue(&mut tx, ctx.tenant, &updates).await?)
        } else {
            None
        };

        let data = publication_changed_data(row.audience, &row.items);
        let entry = append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(project),
                revision: Some(new_revision),
                event: EventType::ProjectPublicationChanged,
                data,
            },
        )
        .await?;

        tx.commit().await?;
        if let Some(oid) = outbox_id {
            outbox::apply_after_commit(&self.pool, self.authz.as_ref(), ctx.tenant, &[oid]).await;
        }

        let change = ChangeInfo {
            seq: Some(entry.seq),
            actor: ctx.actor,
            at: entry.at,
        };
        Ok((row, new_revision, change))
    }
}

/// Runs inside `PgNodeStore::move_node`'s transaction after `nodes.parent_id` is updated and
/// before the move's journal entry (module docs of [`super`], "Lock order"). The transaction
/// holds the shared publication lock ([`lock_publications_shared`]) from its start.
///
/// Any published item inside the moved subtree (`moved_root` and its live descendants) whose
/// project folder is no longer one of its ancestors is removed from that publication, its public
/// viewer tuple is queued in `outbox_updates`, its app `access` is restored if needed, and
/// `project.publication_changed` is written in the same transaction.
pub(crate) async fn cleanup_after_move(
    conn: &mut PgConnection,
    ctx: &Context,
    moved_root: NodeId,
    outbox_updates: &mut Vec<RelationshipUpdate>,
) -> Result<()> {
    // The caller holds the shared publication lock (`lock_publications_shared`), taken before
    // its node locks; the exclusive mode here would deadlock two moves that both hold it shared.
    if !any_published(conn, ctx.tenant).await? {
        return Ok(());
    }
    let mut all = load_all_locked(conn, ctx.tenant).await?;
    // Live subtree of the moved node.
    let moved_ids: Vec<Uuid> = sqlx::query_scalar(
        "with recursive sub(id, depth) as ( \
             select id, 0 from nodes where tenant_id = $1 and id = $2 and trashed_at is null \
             union all \
             select c.id, sub.depth + 1 from nodes c join sub on c.parent_id = sub.id \
             where c.tenant_id = $1 and c.trashed_at is null and sub.depth < 10000 \
         ) select id from sub",
    )
    .bind(ctx.tenant.0)
    .bind(moved_root.0)
    .fetch_all(&mut *conn)
    .await?;
    let moved_set: HashSet<NodeId> = moved_ids.into_iter().map(NodeId).collect();

    // Determine which published items in the moved subtree left their project folder.
    let mut to_remove: Vec<(NodeId, HashSet<NodeId>)> = Vec::new();
    for pub_row in &all {
        if pub_row.audience == Audience::Private || pub_row.items.is_empty() {
            continue;
        }
        let mut escaped = HashSet::new();
        for item in &pub_row.items {
            if !moved_set.contains(&item.node_id) {
                continue;
            }
            let still_inside: bool = sqlx::query_scalar(
                "with recursive anc(id, parent_id, depth) as ( \
                     select id, parent_id, 0 from nodes where tenant_id = $1 and id = $2 \
                     union all \
                     select n.id, n.parent_id, anc.depth + 1 from nodes n \
                     join anc on n.id = anc.parent_id \
                     where n.tenant_id = $1 and anc.depth < 1000 \
                 ) select exists (select 1 from anc where parent_id = $3)",
            )
            .bind(ctx.tenant.0)
            .bind(item.node_id.0)
            .bind(pub_row.project_node_id.0)
            .fetch_one(&mut *conn)
            .await?;
            if !still_inside {
                escaped.insert(item.node_id);
            }
        }
        if !escaped.is_empty() {
            to_remove.push((pub_row.project_node_id, escaped));
        }
    }

    if to_remove.is_empty() {
        return Ok(());
    }
    apply_removals_tx(
        conn,
        ctx,
        &mut all,
        &to_remove,
        &HashSet::new(),
        outbox_updates,
    )
    .await
}

/// Runs inside `PgNodeStore::trash`'s transaction after `nodes.trashed_at` is set and before
/// the trash's journal entry (module docs of [`super`], "Lock order"). The transaction holds the
/// shared publication lock ([`lock_publications_shared`]) from its start.
///
/// Any published item in `trashed_ids` is removed from its publication (and any publication whose
/// project folder is in `trashed_ids` is set to `private` with no items), its public viewer tuple
/// is queued in `outbox_updates`, its app `access` is restored if needed, and
/// `project.publication_changed` is written in the same transaction.
pub(crate) async fn cleanup_after_trash(
    conn: &mut PgConnection,
    ctx: &Context,
    trashed_ids: &[NodeId],
    outbox_updates: &mut Vec<RelationshipUpdate>,
) -> Result<()> {
    if trashed_ids.is_empty() {
        return Ok(());
    }
    // The caller holds the shared publication lock (see `cleanup_after_move`).
    if !any_published(conn, ctx.tenant).await? {
        return Ok(());
    }
    let mut all = load_all_locked(conn, ctx.tenant).await?;
    let trashed_set: HashSet<NodeId> = trashed_ids.iter().copied().collect();
    let mut clear_projects = HashSet::new();
    let mut to_remove: Vec<(NodeId, HashSet<NodeId>)> = Vec::new();
    for pub_row in &all {
        if pub_row.audience == Audience::Private && pub_row.items.is_empty() {
            continue;
        }
        if trashed_set.contains(&pub_row.project_node_id) {
            clear_projects.insert(pub_row.project_node_id);
            to_remove.push((pub_row.project_node_id, HashSet::new()));
        } else {
            let gone: HashSet<NodeId> = pub_row
                .items
                .iter()
                .filter(|item| trashed_set.contains(&item.node_id))
                .map(|item| item.node_id)
                .collect();
            if !gone.is_empty() {
                to_remove.push((pub_row.project_node_id, gone));
            }
        }
    }
    if to_remove.is_empty() {
        return Ok(());
    }
    apply_removals_tx(
        conn,
        ctx,
        &mut all,
        &to_remove,
        &clear_projects,
        outbox_updates,
    )
    .await
}

/// Runs inside the app store's approval transaction when the public-apps approval of the tenant
/// is withdrawn (T-199, module docs of [`super`] "A revoked approval"): every publication that is
/// not `private` becomes `private` with no items, its tuples go to the outbox, the access it
/// raised is lowered and `project.publication_changed` is written, all by the platform
/// ([`super::platform_ctx`]). Returns the outbox row to apply after the commit, if any.
pub(crate) async fn close_after_approval_revoked(
    conn: &mut PgConnection,
    tenant: TenantId,
) -> Result<Option<i64>> {
    // The lock first, with no unlocked check before it: a save that holds the lock now and read
    // the approval before this transaction commits must be seen here once it commits (Kimi
    // re-check of T-199, finding 2). Taken before any journal entry of this transaction (module
    // docs of [`super`], "Lock order").
    lock_publications(conn, tenant).await?;
    let ctx = super::platform_ctx(tenant);
    let mut all = load_all_locked(conn, tenant).await?;
    let open: Vec<NodeId> = all
        .iter()
        .filter(|r| r.audience != Audience::Private || !r.items.is_empty())
        .map(|r| r.project_node_id)
        .collect();
    if open.is_empty() {
        return Ok(None);
    }
    let to_remove: Vec<(NodeId, HashSet<NodeId>)> =
        open.iter().map(|p| (*p, HashSet::new())).collect();
    let clear: HashSet<NodeId> = open.into_iter().collect();
    let mut updates = Vec::new();
    apply_removals_tx(conn, &ctx, &mut all, &to_remove, &clear, &mut updates).await?;
    if updates.is_empty() {
        return Ok(None);
    }
    Ok(Some(outbox::enqueue(conn, tenant, &updates).await?))
}

async fn apply_removals_tx(
    conn: &mut PgConnection,
    ctx: &Context,
    all: &mut [PublicationRow],
    to_remove: &[(NodeId, HashSet<NodeId>)],
    clear_projects: &HashSet<NodeId>,
    outbox_updates: &mut Vec<RelationshipUpdate>,
) -> Result<()> {
    let affected_apps: Vec<NodeId> = all
        .iter()
        .filter(|r| to_remove.iter().any(|(p, _)| *p == r.project_node_id))
        .flat_map(|r| {
            r.items
                .iter()
                .filter(|i| i.kind == ItemKind::App)
                .map(|i| i.node_id)
        })
        .collect();
    let mut app_settings = load_app_settings_locked(conn, ctx.tenant, &affected_apps).await?;
    let now = crate::now();

    for (project_id, remove_set) in to_remove {
        let Some(pos) = all.iter().position(|r| r.project_node_id == *project_id) else {
            continue;
        };
        let old = all[pos].clone();
        let clear_all = clear_projects.contains(project_id);
        let new_items: Vec<PublicationItem> = if clear_all {
            Vec::new()
        } else {
            old.items
                .iter()
                .filter(|i| !remove_set.contains(&i.node_id))
                .cloned()
                .collect()
        };
        let new_audience = if clear_all || new_items.is_empty() {
            Audience::Private
        } else {
            old.audience
        };
        if new_audience == old.audience && new_items == old.items {
            continue;
        }
        let others: Vec<PublicationRow> = all
            .iter()
            .filter(|r| r.project_node_id != *project_id)
            .cloned()
            .collect();
        let current_access: HashMap<NodeId, Access> =
            app_settings.iter().map(|(&id, s)| (id, s.access)).collect();
        let updates = tuple_diff(old.audience, &old.items, new_audience, &new_items, &others);
        let (new_prev, changes) = app_access_plan(
            old.audience,
            &old.items,
            &old.app_previous_access,
            new_audience,
            &new_items,
            &others,
            &current_access,
        );
        outbox_updates.extend(updates);
        apply_app_access_tx(conn, ctx, &app_settings, &changes).await?;
        for &(app_id, target) in &changes {
            if let Some(s) = app_settings.get_mut(&app_id) {
                *s = next_app_settings(s, target);
            }
        }
        let updated = PublicationRow {
            tenant_id: ctx.tenant,
            project_node_id: *project_id,
            audience: new_audience,
            items: new_items,
            app_previous_access: new_prev,
            updated_by: ctx.actor.effective_user(),
            updated_at: now,
        };
        upsert_publication_tx(conn, &updated).await?;
        let data = publication_changed_data(updated.audience, &updated.items);
        append(
            conn,
            ctx,
            NewEntry {
                node_id: Some(*project_id),
                revision: None,
                event: EventType::ProjectPublicationChanged,
                data,
            },
        )
        .await?;
        all[pos] = updated;
    }
    Ok(())
}
