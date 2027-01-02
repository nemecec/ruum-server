//! The deliveries of Ruum's own events on Postgres ([`crate::apps::events::nodes`]). The journal and its
//! counter are only read, without a lock, so no change of a file waits for this. The order of locks is that
//! of `apps::events`: the usage row, the subscription, its deliveries.

use super::super::nodes::{NODE_REFILL, NODE_SHARE, NODE_WAITING, NodeReader, NodeStep};
use super::super::resend::{Letters, MAX_LETTERS, MAX_REPLAY};
use super::*;

impl PgEventStore {
    pub(super) async fn tenants_to_read(
        &self,
        after: Option<TenantId>,
        limit: u32,
    ) -> Result<Vec<TenantId>> {
        let mut tx = self.system().await?;
        let tenants = sqlx::query_scalar(
            "select distinct s.tenant_id from app_event_subscriptions s \
             join journal_counters c on c.tenant_id = s.tenant_id \
             where s.source = 'node' and s.state = 'active' and s.waiting <= $1 \
               and s.last_seq <> c.last_seq and ($2::uuid is null or s.tenant_id > $2) \
             order by s.tenant_id limit $3",
        )
        .bind(NODE_REFILL as i32)
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(tenants)
    }

    pub(super) async fn readers_of(&self, tenant: TenantId) -> Result<Vec<NodeReader>> {
        let mut tx = self.tenant(tenant).await?;
        let rows = sqlx::query(
            "select s.id, s.app_node_id, s.topic, s.target_node_id, s.last_seq \
             from app_event_subscriptions s join journal_counters c on c.tenant_id = s.tenant_id \
             where s.tenant_id = $1 and s.source = 'node' and s.state = 'active' \
               and s.waiting <= $2 and s.last_seq <> c.last_seq order by s.id",
        )
        .bind(tenant)
        .bind(NODE_REFILL as i32)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let reader = |row: &PgRow| {
            Ok(NodeReader {
                subscription: row.try_get("id")?,
                app: row.try_get("app_node_id")?,
                topic: row.try_get("topic")?,
                target: row.try_get("target_node_id")?,
                last_seq: row.try_get("last_seq")?,
            })
        };
        rows.iter().map(reader).collect()
    }

    /// See [`EventStore::advance`].
    pub(super) async fn move_on(
        &self,
        tenant: TenantId,
        step: &NodeStep,
        limits: &EventLimits,
    ) -> Result<bool> {
        let cap = match step.places.is_empty() {
            true => 0,
            false => limits.bytes(self.total().await?) / NODE_SHARE,
        };
        let mut tx = self.tenant(tenant).await?;
        // A step without a delivery changes nothing that the usage row guards.
        let now = match step.places.is_empty() {
            true => OffsetDateTime::UNIX_EPOCH,
            false => lock_usage(&mut tx, tenant).await?.2,
        };
        let waiting: Option<i32> = sqlx::query_scalar(
            "select waiting from app_event_subscriptions where tenant_id = $1 and id = $2 \
               and source = 'node' and state = 'active' and last_seq = $3 for no key update",
        )
        .bind(tenant)
        .bind(step.subscription)
        .bind(step.from)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(waiting) = waiting else {
            return Ok(false);
        };
        let room = NODE_WAITING.saturating_sub(u32::try_from(waiting).unwrap_or(0)) as usize;
        let room = match step.places.is_empty() {
            true => room,
            false => {
                let n = step.places.len().min(room);
                room.min(make_node_room(&mut tx, tenant, n, cap / ROW_BYTES).await?)
            }
        };
        let (places, to) = step.fitted(room);
        insert(&mut tx, tenant, step.subscription, places, false, now).await?;
        sqlx::query(
            "update app_event_subscriptions set last_seq = $3, waiting = waiting + $4 \
             where tenant_id = $1 and id = $2",
        )
        .bind(tenant)
        .bind(step.subscription)
        .bind(to)
        .bind(places.len() as i32)
        .execute(&mut *tx)
        .await?;
        free_bytes(&mut tx, tenant, -ROW_BYTES * places.len() as i64).await?;
        tx.commit().await?;
        Ok(to != step.from)
    }

    pub(super) async fn active_node_subscriptions(
        &self,
        tenant: TenantId,
        except: NodeId,
    ) -> Result<usize> {
        let mut tx = self.tenant(tenant).await?;
        let n: i64 = sqlx::query_scalar(
            "select count(*) from app_event_subscriptions where tenant_id = $1 \
               and source = 'node' and state = 'active' and app_node_id <> $2",
        )
        .bind(tenant)
        .bind(except)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    pub(super) async fn target_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
    ) -> Result<Option<NodeId>> {
        let mut tx = self.tenant(tenant).await?;
        let target = sqlx::query_scalar(
            "select target_node_id from app_event_subscriptions \
             where tenant_id = $1 and id = $2 and app_node_id = $3 and source = 'node'",
        )
        .bind(tenant)
        .bind(subscription)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(target)
    }
}

/// How many of `n` new deliveries the tenant has room for when those of Ruum's own events may be `most`
/// rows. The oldest delivered ones, which are kept only for a replay, go first.
async fn make_node_room(tx: &mut Tx, tenant: TenantId, n: usize, most: i64) -> Result<usize> {
    let stored: i64 = sqlx::query_scalar(
        "select count(*) from app_event_deliveries where tenant_id = $1 and event_id is null",
    )
    .bind(tenant)
    .fetch_one(&mut **tx)
    .await?;
    let over = (stored + n as i64 - most).clamp(0, 2 * n as i64);
    let mut left = stored;
    if over > 0 {
        let gone = sqlx::query(
            "delete from app_event_deliveries where tenant_id = $1 and id in ( \
                 select id from app_event_deliveries where tenant_id = $1 and state = 'delivered' \
                   and event_id is null order by finished_at limit $2)",
        )
        .bind(tenant)
        .bind(over)
        .execute(&mut **tx)
        .await?
        .rows_affected() as i64;
        free_bytes(tx, tenant, ROW_BYTES * gone).await?;
        left -= gone;
    }
    Ok(usize::try_from((most - left).clamp(0, n as i64)).unwrap_or(0))
}

/// Inserts a delivery for each place. The caller holds the usage row and the subscription, and counts them.
pub(super) async fn insert(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    places: &[i64],
    replay: bool,
    now: OffsetDateTime,
) -> Result<()> {
    if places.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = places.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query(
        "insert into app_event_deliveries (tenant_id, id, subscription_id, seq, replay, next_try, \
                queued_at) \
         select $1, x.id, $2, x.seq, $5, $6, $6 from unnest($3::uuid[], $4::bigint[]) as x (id, seq)",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(&ids)
    .bind(places)
    .bind(replay)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The chosen dead letters, the oldest changes first, at most one more than [`MAX_LETTERS`]: only those for
/// which the app was called, so that Ruum looked at the right once and a count tells no more. `since`: only
/// of changes since then, which can be sent again.
pub(super) async fn letters(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    letters: &Letters,
    since: Option<OffsetDateTime>,
) -> Result<Vec<Uuid>> {
    let ids = sqlx::query_scalar(
        "select d.id from app_event_deliveries d \
         left join journal j on j.tenant_id = $1 and j.seq = d.seq \
         where d.tenant_id = $1 and d.subscription_id = $2 and d.state = 'dead' \
           and d.event_id is null and d.last_try is not null \
           and ($3::uuid[] is null or d.id = any($3)) \
           and ($4::timestamptz is null or j.at >= $4) \
         order by d.seq, d.id limit $5 for update of d",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(letters.ids())
    .bind(since)
    .bind(MAX_LETTERS as i64 + 1)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ids)
}

/// The places that a replay sends, in their order, at most one more than [`MAX_REPLAY`]: delivered ones of
/// changes in the range that no other delivery of the subscription has open.
pub(super) async fn replayable(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    (since, to): (OffsetDateTime, OffsetDateTime),
) -> Result<Vec<i64>> {
    let places = sqlx::query_scalar(
        "select d.seq from app_event_deliveries d \
         join journal j on j.tenant_id = $1 and j.seq = d.seq \
         where d.tenant_id = $1 and d.subscription_id = $2 and d.event_id is null \
           and j.at >= $3 and j.at <= $4 \
         group by d.seq having bool_or(d.state = 'delivered') \
           and not bool_or(d.state in ('waiting', 'leased', 'dead')) \
         order by d.seq limit $5",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(since)
    .bind(to)
    .bind(MAX_REPLAY as i64 + 1)
    .fetch_all(&mut **tx)
    .await?;
    Ok(places)
}
