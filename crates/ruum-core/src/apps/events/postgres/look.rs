//! What is read for the alarms and the meters on Postgres, and the mails to spaces that fill up (card R-6d2).

use super::*;
use crate::identity::holds_address;
use crate::mailing::EventStorageFields;
use crate::mailing::outbox::{Queued, queue, wake};

/// The spaces that one page of the search for full ones has.
const SPACES: i64 = 200;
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

    /// [`EventStore::warn_filling`]. A space that fails is tried again in the next look.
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
        // The addresses of people are not the tenant's to read (row-level security): a system transaction.
        let mut tx = self.system().await?;
        let space: Option<(String, i64)> = sqlx::query_as(
            "update app_event_usage u set warned_at = clock_timestamp() from tenants t \
             where u.tenant_id = $1 and t.id = $1 and u.stored_bytes >= $2 \
               and (u.warned_at is null or u.warned_at <= now() - make_interval(secs => $3)) \
             returning t.name, u.stored_bytes",
        )
        .bind(tenant)
        .bind(nearly(cap))
        .bind(secs(WARN_EVERY))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((space, stored)) = space else {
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
            stored_bytes: stored,
            cap_bytes: cap,
        };
        for (user, email) in &people {
            let what = Queued::EventStorage {
                fields: fields.clone(),
            };
            queue(&mut tx, tenant, email, Some(*user), &what).await?;
        }
        tx.commit().await?;
        if people.is_empty() {
            tracing::warn!(%tenant, "nobody of a space has an address for the mail about its app events");
        }
        Ok(!people.is_empty())
    }
}
