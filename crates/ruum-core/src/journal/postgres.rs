//! The Postgres journal.
//!
//! [`append`] is the only way to write the journal. Every Postgres store calls it with the
//! connection of its own transaction, after the change and before the commit, so a change and its
//! entry are one unit (section 2.5). It takes `ruum_next_seq(tenant)`, which locks the tenant's
//! counter row until the commit, so `seq` has no gaps and no duplicates.
//!
//! [`PgJournal`] is the read side ([`Journal`]).
//!
//! Row-level security: the journal tables are FORCEd. The caller's transaction must have set
//! `ruum.tenant_id` to `ctx.tenant` (or `ruum.system`), as for every other table. The read side
//! sets it itself on its own transaction.

use super::anchors::{self, Anchor, Change, Facts};
use super::{EventType, Journal, JournalEntry, NewEntry, check_cursor, encode_cursor};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, PrincipalId, TenantId, UserId};
use crate::paging::Page;
use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use std::collections::{BTreeSet, HashMap};
use time::OffsetDateTime;
use uuid::Uuid;

/// Appends one entry in the caller's transaction and returns it with its `seq`.
///
/// The tenant and the actor come from `ctx`. When the tenant has no counter row yet (the tenant
/// store normally makes it with the tenant), this makes it.
pub async fn append(
    conn: &mut PgConnection,
    ctx: &Context,
    mut entry: NewEntry,
) -> Result<JournalEntry> {
    super::refuse_unknown(&entry)?;
    let address = super::take_address(&mut entry.data);
    let seq = match next_seq(conn, ctx.tenant).await? {
        Some(seq) => seq,
        None => {
            sqlx::query(
                "insert into journal_counters (tenant_id) values ($1) on conflict do nothing",
            )
            .bind(ctx.tenant.0)
            .execute(&mut *conn)
            .await?;
            next_seq(conn, ctx.tenant)
                .await?
                .ok_or_else(|| Error::Internal("journal counter row is missing".into()))?
        }
    };
    let at = crate::now();
    if let Some((grant, email)) = address {
        sqlx::query(
            "insert into journal_addresses (tenant_id, grant_id, email, last_named_at) \
             values ($1, $2, $3, $4) on conflict (tenant_id, grant_id) do update \
             set email = excluded.email, last_named_at = excluded.last_named_at",
        )
        .bind(ctx.tenant.0)
        .bind(grant)
        .bind(email)
        .bind(at)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(
        "insert into journal \
             (tenant_id, seq, node_id, revision, type, actor_kind, actor, on_behalf_of, at, data) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(ctx.tenant.0)
    .bind(seq)
    .bind(entry.node_id.map(|n| n.0))
    .bind(entry.revision)
    .bind(entry.event.as_str())
    .bind(ctx.actor.actor.kind)
    .bind(ctx.actor.actor.id.0)
    .bind(ctx.actor.on_behalf_of.map(|u| u.0))
    .bind(at)
    .bind(&entry.data)
    .execute(&mut *conn)
    .await?;
    if let Some(inv) = crate::gateway_invalidations::from_journal_entry(
        ctx.tenant,
        entry.node_id,
        entry.event,
        &entry.data,
    ) {
        let nodes = entry.node_id.map(|n| n.0);
        crate::gateway_invalidations::postgres::record_about(&mut *conn, &inv, nodes.as_slice())
            .await?;
        if entry.event == EventType::NodeRestored {
            crate::gateway_invalidations::postgres::record_domains(
                &mut *conn,
                ctx.tenant,
                entry.node_id,
            )
            .await?;
        }
    }
    Ok(JournalEntry {
        tenant_id: ctx.tenant,
        seq,
        node_id: entry.node_id,
        revision: entry.revision,
        event: entry.event,
        actor: ctx.actor,
        at,
        data: entry.data,
    })
}

async fn next_seq(conn: &mut PgConnection, tenant: TenantId) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar::<_, Option<i64>>("select ruum_next_seq($1)")
            .bind(tenant.0)
            .fetch_one(&mut *conn)
            .await?,
    )
}

/// Opens a transaction with the row-level security setting of the tenant
/// (`set_config('ruum.tenant_id', <tenant>, true)`). Any store may use it. Inside
/// [`crate::db_pool::with_public_core_timeouts`] (the public query path) the transaction also
/// gets the public `statement_timeout` and `lock_timeout` (card PUBQ-2, T-247).
pub async fn begin_tenant(
    pool: &PgPool,
    tenant: TenantId,
) -> Result<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    if let Some((statement, lock)) = crate::db_pool::scoped_public_core_timeouts() {
        crate::db_pool::set_tenant_with_timeout(&mut tx, tenant, statement, lock).await?;
        return Ok(tx);
    }
    sqlx::query("select set_config('ruum.tenant_id', $1, true)")
        .bind(tenant.0.to_string())
        .execute(&mut *tx)
        .await?;
    crate::db_pool::apply_maintenance_timeout(&mut tx).await?;
    Ok(tx)
}

/// The columns that [`entry_from_row`] reads.
macro_rules! columns {
    () => {
        "tenant_id, seq, node_id, revision, type, actor_kind, actor, on_behalf_of, at, data"
    };
}

/// One journal row. A type that this release does not know (a newer release wrote it during a
/// rolling deploy) never fails the read: the entry comes in the generic shape
/// ([`JournalEntry::generic_if_unknown`], backlog P-57).
pub(crate) fn entry_from_row(row: &PgRow) -> Result<JournalEntry> {
    let event: String = row.try_get("type")?;
    let event = EventType::from_wire(&event);
    let kind: PrincipalKind = row.try_get("actor_kind")?;
    Ok(JournalEntry {
        tenant_id: TenantId(row.try_get::<Uuid, _>("tenant_id")?),
        seq: row.try_get("seq")?,
        node_id: row.try_get::<Option<Uuid>, _>("node_id")?.map(NodeId),
        revision: row.try_get("revision")?,
        event,
        actor: Actor {
            actor: PrincipalRef {
                kind,
                id: PrincipalId(row.try_get::<Uuid, _>("actor")?),
            },
            on_behalf_of: row.try_get::<Option<Uuid>, _>("on_behalf_of")?.map(UserId),
        },
        at: row.try_get::<OffsetDateTime, _>("at")?,
        data: row.try_get("data")?,
    }
    .generic_if_unknown())
}

/// Writes an entry of a type by its wire name, as a newer release would write a type that this
/// release does not know. Only for the tests of backlog P-57 (an old reader and a new type).
#[cfg(test)]
pub(crate) async fn append_as_newer_release(
    conn: &mut PgConnection,
    ctx: &Context,
    node_id: Option<NodeId>,
    type_name: &str,
    data: serde_json::Value,
) -> Result<i64> {
    let seq = match next_seq(conn, ctx.tenant).await? {
        Some(seq) => seq,
        None => {
            sqlx::query(
                "insert into journal_counters (tenant_id) values ($1) on conflict do nothing",
            )
            .bind(ctx.tenant.0)
            .execute(&mut *conn)
            .await?;
            next_seq(conn, ctx.tenant)
                .await?
                .ok_or_else(|| Error::Internal("journal counter row is missing".into()))?
        }
    };
    sqlx::query(
        "insert into journal \
             (tenant_id, seq, node_id, revision, type, actor_kind, actor, on_behalf_of, at, data) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(ctx.tenant.0)
    .bind(seq)
    .bind(node_id.map(|n| n.0))
    .bind(node_id.map(|_| 1_i64))
    .bind(type_name)
    .bind(ctx.actor.actor.kind)
    .bind(ctx.actor.actor.id.0)
    .bind(ctx.actor.on_behalf_of.map(|u| u.0))
    .bind(crate::now())
    .bind(&data)
    .execute(&mut *conn)
    .await?;
    Ok(seq)
}

/// The read side of the journal on Postgres.
#[derive(Clone, Debug)]
pub struct PgJournal {
    pool: PgPool,
}

impl PgJournal {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl Journal for PgJournal {
    async fn read(
        &self,
        ctx: &Context,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Page<JournalEntry>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // The entries first, then the bounds. The retention may delete between the two reads:
        // then the bounds say that the position is too old (`cursor_expired`). The other way
        // round the page would miss the deleted entries without a word.
        let rows = sqlx::query(concat!(
            "select ",
            columns!(),
            " from journal where tenant_id = $1 and seq > $2 order by seq limit $3"
        ))
        .bind(ctx.tenant.0)
        .bind(after.unwrap_or(0))
        .bind(i64::from(limit.max(1)))
        .fetch_all(&mut *tx)
        .await?;
        #[cfg(test)]
        tests::between_the_reads().await;
        let (oldest, latest): (Option<i64>, Option<i64>) = sqlx::query_as(
            "select (select min(seq) from journal where tenant_id = $1), \
                    (select last_seq from journal_counters where tenant_id = $1)",
        )
        .bind(ctx.tenant.0)
        .fetch_one(&mut *tx)
        .await?;
        let latest = latest.unwrap_or(0);
        // With no rows kept, the next entry gets `latest + 1`.
        let oldest = oldest.unwrap_or(latest + 1);
        let after = check_cursor(after, oldest, latest)?;
        tx.commit().await?;
        let items = rows
            .iter()
            .map(entry_from_row)
            .collect::<Result<Vec<_>>>()?;
        let next_cursor = Some(encode_cursor(items.last().map_or(after, |e| e.seq)));
        Ok(Page { items, next_cursor })
    }

    async fn latest_seq(&self, ctx: &Context) -> Result<i64> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let latest: Option<i64> =
            sqlx::query_scalar("select last_seq from journal_counters where tenant_id = $1")
                .bind(ctx.tenant.0)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(latest.unwrap_or(0))
    }

    async fn node_entries(
        &self,
        ctx: &Context,
        node: NodeId,
        before: i64,
        events: &[EventType],
        limit: u32,
    ) -> Result<Vec<JournalEntry>> {
        let types: Vec<&str> = events.iter().map(|e| e.as_str()).collect();
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // One statement, so one snapshot: an entry that the retention turns into an anchor right
        // now is in one of the two parts.
        let rows = sqlx::query(concat!(
            "select ",
            columns!(),
            " from ((select ",
            columns!(),
            ", 0 as place from journal where tenant_id = $1 and node_id = $2 and seq < $3 \
              and type = any($4) order by seq desc limit $5) \
             union all \
             (select tenant_id, seq, node_id, null::bigint, type, 'user'::principal_kind, \
              '00000000-0000-0000-0000-000000000000'::uuid, null::uuid, at, data, \
              case when slot like 'parent%' then 0 else 1 end \
              from journal_anchors where tenant_id = $1 and node_id = $2 and seq < $3 \
              and type = any($4) order by seq desc, slot like 'parent%' desc limit $5)) e \
             order by seq desc, place limit $5"
        ))
        .bind(ctx.tenant.0)
        .bind(node.0)
        .bind(before)
        .bind(&types)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(entry_from_row).collect()
    }

    async fn grant_addresses(
        &self,
        ctx: &Context,
        grants: &[Uuid],
    ) -> Result<HashMap<Uuid, String>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let known = addresses(&mut tx, ctx.tenant, grants).await?;
        tx.commit().await?;
        Ok(known)
    }
}

/// [`Journal::grant_addresses`] in the caller's transaction.
pub(crate) async fn addresses(
    conn: &mut PgConnection,
    tenant: TenantId,
    grants: &[Uuid],
) -> Result<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "select grant_id, email from journal_addresses where tenant_id = $1 and grant_id = any($2)",
    )
    .bind(tenant.0)
    .bind(grants)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Deletes the oldest entries of the tenant that are older than `cutoff`, at most `limit`, in the
/// caller's transaction, and keeps what the changes feed needs of them ([`super::anchors`]).
/// Returns how many went.
///
/// Only an unbroken run from the oldest entry goes. An entry with an older time behind a newer
/// one (two servers with different clocks) waits, so the kept entries have no gap and
/// `cursor_expired` stays exact.
pub(crate) async fn expire_batch(
    conn: &mut PgConnection,
    tenant: TenantId,
    cutoff: OffsetDateTime,
    limit: i64,
) -> Result<u64> {
    // Most spaces have nothing to delete: one row answers that.
    let oldest: Option<OffsetDateTime> =
        sqlx::query_scalar("select at from journal where tenant_id = $1 order by seq limit 1")
            .bind(tenant.0)
            .fetch_optional(&mut *conn)
            .await?;
    if oldest.is_none_or(|at| at >= cutoff) {
        return Ok(0);
    }
    let rows = sqlx::query(concat!(
        "select ",
        columns!(),
        " from journal where tenant_id = $1 order by seq limit $2"
    ))
    .bind(tenant.0)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    let mut last = 0;
    let mut changes = Vec::new();
    let mut purged = Vec::new();
    for row in &rows {
        let e = entry_from_row(row)?;
        if e.at >= cutoff {
            break;
        }
        last = e.seq;
        changes.extend(anchors::changes(&e));
    }
    let nodes: BTreeSet<Uuid> = changes
        .iter()
        .map(|c| match c {
            Change::Set(a) | Change::End(a) => a.node.0,
            Change::DropTree(node) => node.0,
        })
        .collect();
    let before = facts(conn, tenant, &nodes.into_iter().collect::<Vec<_>>()).await?;
    let mut after = before.clone();
    for change in changes {
        if let Change::DropTree(node) = &change {
            purged.push(node.0);
        }
        anchors::apply(&mut after, change);
    }
    store_anchors(conn, tenant, &before, after).await?;
    mark_purged(conn, tenant, &purged).await?;
    Ok(
        sqlx::query("delete from journal where tenant_id = $1 and seq <= $2")
            .bind(tenant.0)
            .bind(last)
            .execute(&mut *conn)
            .await?
            .rows_affected(),
    )
}

/// The kept facts of `nodes`, without the marks of purged nodes.
async fn facts(conn: &mut PgConnection, tenant: TenantId, nodes: &[Uuid]) -> Result<Facts> {
    if nodes.is_empty() {
        return Ok(Facts::new());
    }
    let rows = sqlx::query(
        "select node_id, slot, seq, type, at, parent_id, data from journal_anchors \
         where tenant_id = $1 and node_id = any($2) and slot <> 'purged'",
    )
    .bind(tenant.0)
    .bind(nodes)
    .fetch_all(conn)
    .await?;
    rows.iter()
        .map(|row| {
            let a = Anchor {
                node: NodeId(row.try_get("node_id")?),
                slot: row.try_get("slot")?,
                seq: row.try_get("seq")?,
                event: EventType::from_wire(&row.try_get::<String, _>("type")?),
                at: row.try_get("at")?,
                parent: row.try_get::<Option<Uuid>, _>("parent_id")?.map(NodeId),
                data: row.try_get("data")?,
            };
            Ok(((a.node, a.slot.clone()), a))
        })
        .collect()
}

/// Writes the difference between the facts `before` and `after`.
async fn store_anchors(
    conn: &mut PgConnection,
    tenant: TenantId,
    before: &Facts,
    after: Facts,
) -> Result<()> {
    let (nodes, slots): (Vec<Uuid>, Vec<String>) = before
        .keys()
        .filter(|k| !after.contains_key(k))
        .map(|(node, slot)| (node.0, slot.clone()))
        .unzip();
    let set: Vec<Anchor> = after
        .into_iter()
        .filter(|(k, a)| before.get(k) != Some(a))
        .map(|(_, a)| a)
        .collect();
    if nodes.is_empty() && set.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "delete from journal_anchors a using unnest($2::uuid[], $3::text[]) as d(node_id, slot) \
         where a.tenant_id = $1 and a.node_id = d.node_id and a.slot = d.slot",
    )
    .bind(tenant.0)
    .bind(&nodes)
    .bind(&slots)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "insert into journal_anchors (tenant_id, node_id, slot, seq, type, at, parent_id, data) \
         select $1, * from unnest($2::uuid[], $3::text[], $4::bigint[], $5::text[], \
                                  $6::timestamptz[], $7::uuid[], $8::jsonb[]) \
         on conflict (tenant_id, node_id, slot) do update set seq = excluded.seq, \
             type = excluded.type, at = excluded.at, parent_id = excluded.parent_id, \
             data = excluded.data",
    )
    .bind(tenant.0)
    .bind(set.iter().map(|a| a.node.0).collect::<Vec<_>>())
    .bind(set.iter().map(|a| a.slot.clone()).collect::<Vec<_>>())
    .bind(set.iter().map(|a| a.seq).collect::<Vec<_>>())
    .bind(set.iter().map(|a| a.event.as_str()).collect::<Vec<_>>())
    .bind(set.iter().map(|a| a.at).collect::<Vec<_>>())
    .bind(
        set.iter()
            .map(|a| a.parent.map(|p| p.0))
            .collect::<Vec<_>>(),
    )
    .bind(set.iter().map(|a| a.data.clone()).collect::<Vec<_>>())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Replaces the anchors of purged nodes by one mark each, for [`drop_purged_batch`]. The type of a
/// mark is no event type, so no lookup finds it.
async fn mark_purged(conn: &mut PgConnection, tenant: TenantId, nodes: &[Uuid]) -> Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    sqlx::query("delete from journal_anchors where tenant_id = $1 and node_id = any($2)")
        .bind(tenant.0)
        .bind(nodes)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "insert into journal_anchors (tenant_id, node_id, slot, seq, type, at, data) \
         select $1, n, 'purged', 0, 'purged', now(), '{}' from unnest($2::uuid[]) n",
    )
    .bind(tenant.0)
    .bind(nodes)
    .execute(conn)
    .await?;
    Ok(())
}

/// One step of the cleanup below purged nodes, in the caller's transaction: at most `limit` marked
/// nodes and `limit` nodes directly below them, which become marked nodes for the next step. A
/// mark goes when nothing is left below it. Returns how many nodes went, and `false` when no mark
/// is left.
pub(crate) async fn drop_purged_batch(
    conn: &mut PgConnection,
    tenant: TenantId,
    limit: i64,
) -> Result<(u64, bool)> {
    let marked: Vec<Uuid> = sqlx::query_scalar(
        "select node_id from journal_anchors where tenant_id = $1 and slot = 'purged' \
         order by node_id limit $2",
    )
    .bind(tenant.0)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    if marked.is_empty() {
        return Ok((0, false));
    }
    // One row per node: only the slot `parent` has a `parent_id`.
    let below: Vec<Uuid> = sqlx::query_scalar(
        "select node_id from journal_anchors where tenant_id = $1 and parent_id = any($2) \
         limit $3",
    )
    .bind(tenant.0)
    .bind(&marked)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    mark_purged(conn, tenant, &below).await?;
    if (below.len() as i64) < limit {
        sqlx::query(
            "delete from journal_anchors where tenant_id = $1 and slot = 'purged' \
             and node_id = any($2)",
        )
        .bind(tenant.0)
        .bind(&marked)
        .execute(conn)
        .await?;
    }
    Ok((below.len() as u64, true))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use tokio::sync::Barrier;

    tokio::task_local! {
        /// Stops a [`super::PgJournal`] read of this task between its two reads: it waits at the
        /// barrier twice, so a test can delete in between.
        pub(crate) static PAUSE: Arc<Barrier>;
    }

    pub(super) async fn between_the_reads() {
        if let Ok(b) = PAUSE.try_with(Arc::clone) {
            b.wait().await;
            b.wait().await;
        }
    }
}
