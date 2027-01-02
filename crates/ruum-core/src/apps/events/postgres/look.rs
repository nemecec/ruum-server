//! What is read for the alarms and the meters on Postgres, and the mails to spaces that fill up (card R-6d2).

use super::*;
use crate::identity::holds_address;
use crate::mailing::EventStorageFields;
use crate::mailing::outbox::{Queued, queue, wake};

/// The spaces that one page of the search for full ones has.
const SPACES: i64 = 200;
/// How long a space where nobody has an address for the mail is left alone.
const ASK_AGAIN: Duration = Duration::from_secs(24 * 3600);
/// The people of one space who get the mail, at most: the owners first.
const MANAGERS: i64 = 20;

impl PgEventStore {
    pub(super) async fn read_gauges(&self) -> Result<watch::Gauges> {
        let mut tx = self.system().await?;
        let row = sqlx::query(
            "select (select coalesce(sum(stored_bytes), 0)::bigint from app_event_usage) as stored, \
                    (select count(*) from app_event_subscriptions \
                        where state = 'active' and pauses > 0) as paused, \
                    (select count(*) from app_event_usage u cross join lateral \
                        (select distinct d.subscription_id from app_event_deliveries d \
                         where d.tenant_id = u.tenant_id and d.state = 'dead' \
                           and d.finished_at > now() - make_interval(secs => $1)) x) as dead, \
                    (select extract(epoch from clock_timestamp() - min(greatest( \
                            w.next_try, s.paused_until, s.served_at, s.active_since)))::float8 \
                        from app_event_subscriptions s cross join lateral \
                        (select d.next_try from app_event_deliveries d \
                         where d.tenant_id = s.tenant_id and d.subscription_id = s.id \
                           and d.state = 'waiting' order by d.next_try, d.id limit 1) w \
                        where s.state = 'active' and s.waiting > 0 \
                          and not exists (select 1 from app_event_deliveries l \
                            where l.tenant_id = s.tenant_id and l.subscription_id = s.id \
                              and l.state = 'leased')) as oldest",
        )
        .bind(secs(watch::DEAD_SPAN))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let count = |column: &str| -> Result<u64> {
            Ok(u64::try_from(row.try_get::<i64, _>(column)?).unwrap_or_default())
        };
        // Negative: the next one is due later.
        let oldest: Option<f64> = row.try_get("oldest")?;
        Ok(watch::Gauges {
            oldest_due: Duration::try_from_secs_f64(oldest.unwrap_or_default()).unwrap_or_default(),
            stored_bytes: row.try_get("stored")?,
            paused: count("paused")?,
            dead: count("dead")?,
        })
    }

    pub(super) async fn read_stored_by_app(&self, tenant: TenantId) -> Result<Vec<(NodeId, i64)>> {
        let mut tx = self.tenant(tenant).await?;
        let apps = sqlx::query_as(
            "select app, sum(bytes)::bigint from ( \
                 select source_app_id as app, sum(bytes) + $2 * count(*) as bytes \
                 from app_events where tenant_id = $1 group by source_app_id \
                 union all \
                 select coalesce(e.source_app_id, s.app_node_id), $2 * count(*) \
                 from app_event_deliveries d \
                 join app_event_subscriptions s on s.tenant_id = $1 and s.id = d.subscription_id \
                 left join app_events e on e.tenant_id = $1 and e.id = d.event_id \
                 where d.tenant_id = $1 group by 1 \
             ) x group by app order by app",
        )
        .bind(tenant)
        .bind(ROW_BYTES)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(apps)
    }

    /// The bytes of the tenant that no publish can free: the events that an app still has to take or did not
    /// take, with all their deliveries, and such deliveries of Ruum's own events. It reads the rows of those
    /// only, not what was delivered.
    async fn held_bytes(&self, tenant: TenantId) -> Result<i64> {
        let mut tx = self.tenant(tenant).await?;
        let held = sqlx::query_scalar(
            "with d as (select event_id from app_event_deliveries \
                 where tenant_id = $1 and state in ('waiting', 'leased', 'dead')) \
             select (coalesce((select sum(e.bytes + $2 * (1 + (select count(*) \
                         from app_event_deliveries a where a.tenant_id = $1 and a.event_id = e.id))) \
                     from app_events e where e.tenant_id = $1 \
                       and e.id in (select event_id from d)), 0) \
                 + $2 * (select count(*) from d where event_id is null))::bigint",
        )
        .bind(tenant)
        .bind(ROW_BYTES)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(held)
    }

    /// [`EventStore::warn_filling`]. Only a space that stores so much at all is looked at more closely. A
    /// space that fails is tried again in the next look.
    pub(super) async fn mail_full_spaces(&self) -> Result<u32> {
        let total = self.total().await?;
        let cap = |plan| EventLimits::of(plan).bytes(total);
        let plans = [Plan::Free, Plan::Personal, Plan::Team];
        let least = plans
            .map(|p| nearly(cap(p)))
            .into_iter()
            .min()
            .unwrap_or_default();
        let (mut after, mut told): (Option<TenantId>, u32) = (None, 0);
        loop {
            let mut tx = self.system().await?;
            let page: Vec<(TenantId, Plan, i64)> = sqlx::query_as(
                "select u.tenant_id, t.plan, u.stored_bytes from app_event_usage u \
                 join tenants t on t.id = u.tenant_id \
                 where u.stored_bytes >= $1 and ($2::uuid is null or u.tenant_id > $2) \
                   and (u.warned_at is null or u.warned_at <= now() - make_interval(secs => $3)) \
                 order by u.tenant_id limit $4",
            )
            .bind(least)
            .bind(after)
            .bind(secs(WARN_EVERY))
            .bind(SPACES)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            after = page.last().map(|s| s.0);
            for (tenant, plan, stored) in &page {
                if *stored < nearly(cap(*plan)) {
                    continue;
                }
                match self.mail_full_space(*tenant, cap(*plan)).await {
                    Ok(yes) => told += u32::from(yes),
                    Err(e) => {
                        let error = crate::providers::store::error_text(&e);
                        tracing::warn!(%tenant, error = %error, "a space was not told that its app events take much room");
                    }
                }
            }
            if page.len() < SPACES as usize {
                break;
            }
        }
        if told > 0 {
            wake();
        }
        Ok(told)
    }

    /// Tells the owners and admins of one space, unless another server just did. The mark and the mails are
    /// one transaction.
    async fn mail_full_space(&self, tenant: TenantId, cap: i64) -> Result<bool> {
        let held = self.held_bytes(tenant).await?;
        if held < nearly(cap) {
            return Ok(false);
        }
        // The addresses of people are not the tenant's to read (row-level security): a system transaction.
        let mut tx = self.system().await?;
        let space: Option<String> = sqlx::query_scalar(
            "update app_event_usage u set warned_at = clock_timestamp() from tenants t \
             where u.tenant_id = $1 and t.id = $1 \
               and (u.warned_at is null or u.warned_at <= now() - make_interval(secs => $2)) \
             returning t.name",
        )
        .bind(tenant)
        .bind(secs(WARN_EVERY))
        .fetch_optional(&mut *tx)
        .await?;
        let Some(space) = space else {
            return Ok(false);
        };
        let people: Vec<(Uuid, String)> = sqlx::query_as(concat!(
            "select u.id, u.email from memberships m join users u on u.id = m.user_id \
             where m.tenant_id = $1 and m.role in ('owner', 'admin') and u.deleted_at is null and ",
            holds_address!("u"),
            " order by m.role = 'owner' desc, u.id limit $2"
        ))
        .bind(tenant)
        .bind(MANAGERS)
        .fetch_all(&mut *tx)
        .await?;
        let fields = EventStorageFields {
            space,
            held_bytes: held,
            cap_bytes: cap,
        };
        for (user, email) in &people {
            let what = Queued::EventStorage {
                fields: fields.clone(),
            };
            queue(&mut tx, tenant, email, Some(*user), &what).await?;
        }
        if people.is_empty() {
            sqlx::query(
                "update app_event_usage set warned_at = warned_at - make_interval(secs => $2) \
                 where tenant_id = $1",
            )
            .bind(tenant)
            .bind(secs(WARN_EVERY - ASK_AGAIN))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        if people.is_empty() {
            tracing::warn!(%tenant, "nobody of a space has an address for the mail about its app events");
        }
        Ok(!people.is_empty())
    }
}
