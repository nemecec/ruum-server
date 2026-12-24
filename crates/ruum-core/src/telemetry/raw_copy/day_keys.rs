use super::*;
use crate::journal::postgres::begin_tenant;
use sqlx::PgPool;
use std::sync::Mutex;

pub(in crate::telemetry) const SWEEP_LIMIT: usize = 256;

#[async_trait]
pub(in crate::telemetry) trait DayKeys: Send + Sync {
    async fn acquire(
        &self,
        slot: &Slot,
        days: u32,
        candidate: Vec<u8>,
        now: OffsetDateTime,
    ) -> Result<Option<Vec<u8>>>;
    async fn lookup(&self, slot: &Slot, now: OffsetDateTime) -> Result<Option<Vec<u8>>>;
    /// `generation` orders the calls of one report (card X-2): a call with a lower generation
    /// than the report's last one changes nothing, so a stale release never ends a newer hold.
    /// A release keeps the report's row as an ended hold with its generation.
    /// A hold takes only the keys of the reporter `subject` (one visit can carry the keys of
    /// several people: one browser, two accounts); a release (`until` None) also ends the
    /// report's holds of other subjects that an earlier release of the code made.
    #[allow(clippy::too_many_arguments)]
    async fn hold(
        &self,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
        visit: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<()>;
    /// Whether every live day key of `(tenant, app, subject, visit)` already holds `visit.report`
    /// at `generation` matching `until` (backlog T-185).
    #[allow(clippy::too_many_arguments)]
    async fn hold_matches(
        &self,
        tenant: TenantId,
        app: NodeId,
        subject: &str,
        visit: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<bool>;
    async fn shred(&self, tenant: TenantId, app: NodeId, subject: &str) -> Result<u64>;
    async fn apps(&self, tenant: TenantId, after: Option<NodeId>) -> Result<Vec<NodeId>>;
    async fn sweep(&self, tenant: TenantId, now: OffsetDateTime) -> Result<u64>;
}

struct Row {
    wrapped: Vec<u8>,
    expires: OffsetDateTime,
    /// Per report: (started, until, generation).
    holds: BTreeMap<Uuid, (OffsetDateTime, OffsetDateTime, i64)>,
}

impl Row {
    fn live(&self, now: OffsetDateTime) -> bool {
        self.expires > now || self.holds.values().any(|(_, until, _)| *until > now)
    }
}

#[derive(Default)]
struct TenantDays {
    rows: BTreeMap<Slot, Row>,
    settings: BTreeMap<NodeId, u32>,
    sweep_after: Option<Slot>,
    /// Erased end users per app: no new key for them (Kimi review finding 1).
    shredded: BTreeSet<(NodeId, String)>,
}

#[derive(Default)]
pub(in crate::telemetry) struct MemoryDayKeys {
    tenants: Mutex<BTreeMap<TenantId, TenantDays>>,
}

impl MemoryDayKeys {
    pub(crate) fn set_days(&self, t: TenantId, app: NodeId, days: Option<u32>) {
        let mut tenants = self.tenants.lock().expect("day keys");
        let tenant = tenants.entry(t).or_default();
        let Some(days) = days else {
            tenant.settings.insert(app, 0);
            tenant.rows.retain(|s, _| s.app != app);
            tenant.shredded.retain(|(a, _)| *a != app);
            return;
        };
        tenant.settings.insert(app, days);
        for (s, r) in tenant.rows.iter_mut().filter(|(s, _)| s.app == app) {
            r.expires = r.expires.min(deadline(s.day, days));
        }
    }
}

pub(super) fn deadline(day: Date, days: u32) -> OffsetDateTime {
    day.midnight().assume_utc() + Duration::days(i64::from(days.min(30)))
}

#[async_trait]
impl DayKeys for MemoryDayKeys {
    async fn acquire(
        &self,
        s: &Slot,
        days: u32,
        candidate: Vec<u8>,
        now: OffsetDateTime,
    ) -> Result<Option<Vec<u8>>> {
        let mut tenants = self.tenants.lock().expect("day keys");
        let tenant = tenants.entry(s.tenant).or_default();
        let days = days.min(tenant.settings.get(&s.app).copied().unwrap_or(days));
        let expires = deadline(s.day, days);
        if expires <= now || tenant.shredded.contains(&(s.app, s.subject.clone())) {
            return Ok(None);
        }
        if let Some(row) = tenant.rows.get(s).filter(|r| r.live(now)) {
            return Ok(Some(row.wrapped.clone()));
        }
        tenant.rows.insert(
            s.clone(),
            Row {
                wrapped: candidate.clone(),
                expires,
                holds: BTreeMap::new(),
            },
        );
        Ok(Some(candidate))
    }
    async fn lookup(&self, s: &Slot, now: OffsetDateTime) -> Result<Option<Vec<u8>>> {
        Ok(self
            .tenants
            .lock()
            .expect("day keys")
            .get(&s.tenant)
            .and_then(|t| t.rows.get(s))
            .filter(|r| r.live(now))
            .map(|r| r.wrapped.clone()))
    }
    async fn hold(
        &self,
        t: TenantId,
        a: NodeId,
        subject: &str,
        v: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<()> {
        let mut tenants = self.tenants.lock().expect("day keys");
        let Some(tenant) = tenants.get_mut(&t) else {
            return Ok(());
        };
        for (_, row) in tenant.rows.iter_mut().filter(|(s, r)| {
            s.app == a
                && s.visit == v.visit
                && r.live(now)
                && (s.subject == subject || (until.is_none() && r.holds.contains_key(&v.report)))
        }) {
            let (start, last) = row
                .holds
                .get(&v.report)
                .map_or((v.filed_at, i64::MIN), |(start, _, g)| (*start, *g));
            if generation < last {
                continue;
            }
            let cap = start + Duration::days(30);
            let end = until.unwrap_or(now).min(cap);
            row.holds.insert(v.report, (start, end, generation));
        }
        Ok(())
    }
    async fn hold_matches(
        &self,
        t: TenantId,
        a: NodeId,
        subject: &str,
        v: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let tenants = self.tenants.lock().expect("day keys");
        let Some(tenant) = tenants.get(&t) else {
            return Ok(until.is_none());
        };
        match until {
            Some(end) => {
                let mut total = 0usize;
                for (_, row) in tenant.rows.iter().filter(|(s, r)| {
                    s.app == a && s.visit == v.visit && s.subject == subject && r.live(now)
                }) {
                    total += 1;
                    let ok = row.holds.get(&v.report).is_some_and(|(start, h_end, g)| {
                        *g == generation && *h_end == end.min(*start + Duration::days(30))
                    });
                    if !ok {
                        return Ok(false);
                    }
                }
                Ok(total > 0)
            }
            None => {
                for (_, row) in tenant.rows.iter().filter(|(s, r)| {
                    s.app == a
                        && s.visit == v.visit
                        && r.live(now)
                        && (s.subject == subject || r.holds.contains_key(&v.report))
                }) {
                    let ok = row
                        .holds
                        .get(&v.report)
                        .is_some_and(|(_, h_end, g)| *g >= generation && *h_end <= now);
                    if !ok {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }
    async fn shred(&self, t: TenantId, a: NodeId, subject: &str) -> Result<u64> {
        let mut tenants = self.tenants.lock().expect("day keys");
        let tenant = tenants.entry(t).or_default();
        tenant.shredded.insert((a, subject.to_owned()));
        let before = tenant.rows.len();
        tenant
            .rows
            .retain(|s, _| !(s.app == a && s.subject == subject));
        Ok((before - tenant.rows.len()) as u64)
    }
    async fn apps(&self, t: TenantId, after: Option<NodeId>) -> Result<Vec<NodeId>> {
        let tenants = self.tenants.lock().expect("day keys");
        let Some(tenant) = tenants.get(&t) else {
            return Ok(vec![]);
        };
        let mut apps = BTreeSet::new();
        for s in tenant
            .rows
            .keys()
            .filter(|s| after.is_none_or(|a| s.app > a))
        {
            apps.insert(s.app);
            if apps.len() == 64 {
                break;
            }
        }
        Ok(apps.into_iter().collect())
    }
    async fn sweep(&self, t: TenantId, now: OffsetDateTime) -> Result<u64> {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut tenants = self.tenants.lock().expect("day keys");
        let Some(tenant) = tenants.get_mut(&t) else {
            return Ok(0);
        };
        let start = tenant.sweep_after.take().map_or(Unbounded, Excluded);
        let mut expired = Vec::new();
        for (i, (s, r)) in tenant
            .rows
            .range((start, Unbounded))
            .take(SWEEP_LIMIT)
            .enumerate()
        {
            if !r.live(now) {
                expired.push(s.clone());
            }
            if i + 1 == SWEEP_LIMIT {
                tenant.sweep_after = Some(s.clone());
            }
        }
        for slot in &expired {
            tenant.rows.remove(slot);
        }
        Ok(expired.len() as u64)
    }
}

pub(in crate::telemetry) struct PgDayKeys(pub(in crate::telemetry) PgPool);

#[async_trait]
impl DayKeys for PgDayKeys {
    async fn acquire(
        &self,
        s: &Slot,
        days: u32,
        candidate: Vec<u8>,
        now: OffsetDateTime,
    ) -> Result<Option<Vec<u8>>> {
        let mut tx = begin_tenant(&self.0, s.tenant).await?;
        // Serialize with setting changes. A delayed batch cannot reopen a disabled copy.
        let configured: Option<i32> = sqlx::query_scalar(
            "select coalesce((settings->>'raw_copy_days')::integer, 0) from apps
             where tenant_id=$1 and node_id=$2 for share",
        )
        .bind(s.tenant)
        .bind(s.app)
        .fetch_optional(&mut *tx)
        .await?;
        let expires = deadline(s.day, days.min(configured.unwrap_or(0).clamp(0, 30) as u32));
        if expires <= now {
            return Ok(None);
        }
        // An erased end user gets no new key. The shred locks the app row for update, so it
        // cannot interleave with this transaction (Kimi review finding 1).
        let shredded: bool = sqlx::query_scalar(
            "select exists(select 1 from telemetry_shredded_subjects
             where tenant_id=$1 and app_node_id=$2 and end_user=$3)",
        )
        .bind(s.tenant)
        .bind(s.app)
        .bind(&s.subject)
        .fetch_one(&mut *tx)
        .await?;
        if shredded {
            return Ok(None);
        }
        // Cascade away the expired key's report holds before starting a new generation.
        sqlx::query(
            "delete from telemetry_end_user_day_keys where tenant_id=$1 and app_node_id=$2
             and end_user=$3 and visit_id=$4 and key_day=$5 and greatest(expires_at,hold_until)<=$6",
        )
        .bind(s.tenant)
        .bind(s.app)
        .bind(&s.subject)
        .bind(s.visit)
        .bind(s.day)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "insert into telemetry_end_user_day_keys
            (tenant_id,app_node_id,end_user,visit_id,key_day,wrapped_key,expires_at)
            values ($1,$2,$3,$4,$5,$6,$7)
            on conflict (tenant_id,app_node_id,end_user,visit_id,key_day) do nothing",
        )
        .bind(s.tenant)
        .bind(s.app)
        .bind(&s.subject)
        .bind(s.visit)
        .bind(s.day)
        .bind(candidate)
        .bind(expires)
        .execute(&mut *tx)
        .await?;
        let key = get(&mut tx, s, now).await?;
        tx.commit().await?;
        Ok(key)
    }
    async fn lookup(&self, s: &Slot, now: OffsetDateTime) -> Result<Option<Vec<u8>>> {
        let mut tx = begin_tenant(&self.0, s.tenant).await?;
        let key = get(&mut tx, s, now).await?;
        tx.commit().await?;
        Ok(key)
    }
    async fn hold(
        &self,
        t: TenantId,
        a: NodeId,
        subject: &str,
        v: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.0, t).await?;
        // Closing one report cannot release another report's hold. Lock the key
        // before calculating its effective deadline, in the same order on every call.
        let slots: Vec<(String, Date)> = sqlx::query_as(
            "select end_user, key_day from telemetry_end_user_day_keys k where tenant_id=$1
             and app_node_id=$2 and visit_id=$3 and greatest(expires_at,hold_until)>$4
             and (end_user=$5 or ($6 and exists (select 1 from telemetry_raw_holds h
                where h.tenant_id=$1 and h.app_node_id=$2 and h.end_user=k.end_user
                and h.visit_id=$3 and h.key_day=k.key_day and h.report_id=$7)))
             order by end_user,key_day for update",
        )
        .bind(t)
        .bind(a)
        .bind(v.visit)
        .bind(now)
        .bind(subject)
        .bind(until.is_none())
        .bind(v.report)
        .fetch_all(&mut *tx)
        .await?;
        for (subject, day) in slots {
            // A release is an ended hold (until = now) that keeps its generation, so a stale
            // call with a lower generation changes nothing (card X-2). The 30-day ceiling holds
            // for both.
            let end = until.unwrap_or(now);
            sqlx::query("insert into telemetry_raw_holds as h
                (tenant_id,app_node_id,end_user,visit_id,key_day,report_id,started_at,hold_until,issue_gen)
                values ($1,$2,$3,$4,$5,$6,$7,least($8,$7 + interval '720 hours'),$9)
                on conflict (tenant_id,app_node_id,end_user,visit_id,key_day,report_id)
                do update set hold_until=least(excluded.hold_until,h.started_at + interval '720 hours'),
                issue_gen=excluded.issue_gen where h.issue_gen <= excluded.issue_gen")
                .bind(t).bind(a).bind(&subject).bind(v.visit).bind(day).bind(v.report)
                .bind(v.filed_at).bind(end).bind(generation).execute(&mut *tx).await?;
            sqlx::query("update telemetry_end_user_day_keys set hold_until=(
                select max(hold_until) from telemetry_raw_holds where tenant_id=$1 and app_node_id=$2
                and end_user=$3 and visit_id=$4 and key_day=$5)
                where tenant_id=$1 and app_node_id=$2 and end_user=$3 and visit_id=$4 and key_day=$5")
                .bind(t).bind(a).bind(&subject).bind(v.visit).bind(day).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn hold_matches(
        &self,
        t: TenantId,
        a: NodeId,
        subject: &str,
        v: ReportVisit,
        until: Option<OffsetDateTime>,
        generation: i64,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.0, t).await?;
        let ok = match until {
            Some(end) => {
                let (total, matched): (i64, i64) = sqlx::query_as(
                    "select count(*)::bigint, \
                     count(*) filter (where exists ( \
                         select 1 from telemetry_raw_holds h \
                         where h.tenant_id = k.tenant_id and h.app_node_id = k.app_node_id \
                           and h.end_user = k.end_user and h.visit_id = k.visit_id \
                           and h.key_day = k.key_day and h.report_id = $6 \
                           and h.issue_gen = $7 \
                           and h.hold_until = least($8, h.started_at + interval '720 hours') \
                     ))::bigint \
                     from telemetry_end_user_day_keys k \
                     where k.tenant_id = $1 and k.app_node_id = $2 and k.end_user = $3 \
                       and k.visit_id = $4 and greatest(k.expires_at, k.hold_until) > $5",
                )
                .bind(t)
                .bind(a)
                .bind(subject)
                .bind(v.visit)
                .bind(now)
                .bind(v.report)
                .bind(generation)
                .bind(end)
                .fetch_one(&mut *tx)
                .await?;
                total > 0 && total == matched
            }
            None => {
                let (total, matched): (i64, i64) = sqlx::query_as(
                    "select count(*)::bigint, \
                     count(*) filter (where exists ( \
                         select 1 from telemetry_raw_holds h \
                         where h.tenant_id = k.tenant_id and h.app_node_id = k.app_node_id \
                           and h.end_user = k.end_user and h.visit_id = k.visit_id \
                           and h.key_day = k.key_day and h.report_id = $6 \
                           and h.issue_gen >= $7 and h.hold_until <= $5 \
                     ))::bigint \
                     from telemetry_end_user_day_keys k \
                     where k.tenant_id = $1 and k.app_node_id = $2 and k.visit_id = $4 \
                       and greatest(k.expires_at, k.hold_until) > $5 \
                       and (k.end_user = $3 or exists ( \
                           select 1 from telemetry_raw_holds h \
                           where h.tenant_id = k.tenant_id and h.app_node_id = k.app_node_id \
                             and h.end_user = k.end_user and h.visit_id = k.visit_id \
                             and h.key_day = k.key_day and h.report_id = $6 \
                       ))",
                )
                .bind(t)
                .bind(a)
                .bind(subject)
                .bind(v.visit)
                .bind(now)
                .bind(v.report)
                .bind(generation)
                .fetch_one(&mut *tx)
                .await?;
                total == matched
            }
        };
        tx.commit().await?;
        Ok(ok)
    }
    async fn shred(&self, t: TenantId, a: NodeId, subject: &str) -> Result<u64> {
        let mut tx = begin_tenant(&self.0, t).await?;
        // Wait for key creations of this app that are in flight (they hold the row for share);
        // the statements below then see their keys, and later creations see the marker.
        let app: Option<Uuid> = sqlx::query_scalar(
            "select node_id from apps where tenant_id=$1 and node_id=$2 for update",
        )
        .bind(t)
        .bind(a)
        .fetch_optional(&mut *tx)
        .await?;
        if app.is_some() {
            sqlx::query(
                "insert into telemetry_shredded_subjects (tenant_id,app_node_id,end_user,shredded_at)
                 values ($1,$2,$3,now()) on conflict do nothing",
            )
            .bind(t)
            .bind(a)
            .bind(subject)
            .execute(&mut *tx)
            .await?;
        }
        let n = sqlx::query("delete from telemetry_end_user_day_keys where tenant_id=$1 and app_node_id=$2 and end_user=$3")
            .bind(t).bind(a).bind(subject).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(n)
    }
    async fn apps(&self, t: TenantId, after: Option<NodeId>) -> Result<Vec<NodeId>> {
        let mut tx = begin_tenant(&self.0, t).await?;
        let apps = sqlx::query_scalar("select distinct app_node_id from telemetry_end_user_day_keys
            where tenant_id=$1 and ($2::uuid is null or app_node_id>$2) order by app_node_id limit 64")
            .bind(t).bind(after).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(apps)
    }
    async fn sweep(&self, t: TenantId, now: OffsetDateTime) -> Result<u64> {
        let mut tx = begin_tenant(&self.0, t).await?;
        let n = sqlx::query("delete from telemetry_end_user_day_keys where tenant_id=$1 and ctid in
            (select ctid from telemetry_end_user_day_keys where tenant_id=$1 and greatest(expires_at,hold_until)<=$2
             order by greatest(expires_at,hold_until) limit $3 for update skip locked)")
            .bind(t).bind(now).bind(SWEEP_LIMIT as i64).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(n)
    }
}

async fn get(
    tx: &mut sqlx::PgConnection,
    s: &Slot,
    now: OffsetDateTime,
) -> Result<Option<Vec<u8>>> {
    Ok(sqlx::query_scalar("select wrapped_key from telemetry_end_user_day_keys where tenant_id=$1
        and app_node_id=$2 and end_user=$3 and visit_id=$4 and key_day=$5 and greatest(expires_at,hold_until)>$6")
        .bind(s.tenant).bind(s.app).bind(&s.subject).bind(s.visit).bind(s.day).bind(now).fetch_optional(tx).await?)
}
