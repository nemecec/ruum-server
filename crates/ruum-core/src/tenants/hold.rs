//! The limit lock of a tenant (card PLAN-2, backlog T-314 and T-315) and the grace period of
//! version history after a smaller plan (T-316).
//!
//! # The limit lock
//!
//! A plan limit is a count (apps, members, agents, databases, branches) or bytes (storage).
//! The check of a count and the write that adds to it must not interleave with another such
//! write or with a plan change, or a space ends above its limit. Every such pair holds the
//! limit lock of the tenant, which is the tenant row in Postgres:
//!
//! - **Counts**: an operation that adds to a counted item locks the tenant row with
//!   `for no key update` ([`lock_for_count`]), reads the plan under the lock, counts, and
//!   writes, before it lets the lock go. Two of them (of one tenant) wait for each other. An
//!   operation that runs in one transaction takes the lock in it (agent registration and
//!   re-enable, member accept, promote and removal; a removal frees a place, but it counts the
//!   owners and ends the agents of the person, card TREE-1). An operation whose write spans several stores
//!   (apps, databases, branches: a node and its typed row) takes a [`LimitHold`]
//!   ([`super::TenantStore::hold_limits`]): the same lock in a transaction of its own, held
//!   until the hold is dropped.
//! - **Storage**: a write of file content checks the quota again just before it commits, with
//!   the tenant row locked `for share` ([`lock_for_storage`]): writes of one tenant do not wait
//!   for each other, but they wait for a holder of the count lock (above) and a plan change.
//!   Static sites check their quota under the site lock of the tenant (`apps::static_gc`);
//!   the plan change takes that lock too, exclusively.
//! - **The plan change** (`admin::plan`) takes a [`LimitHold`], reads the plan, counts every
//!   limit and writes the new plan with its audit entry in the transaction of the hold. So no
//!   count grows between the check and the write, and every operation after the change reads
//!   the new plan.
//!
//! `for no key update` and `for share` do not conflict with the `for key share` lock that a
//! foreign key check of an insert takes, so the many writes of a tenant that only reference the
//! tenant row never wait for the limit lock.
//!
//! The lock is the first row lock of each transaction that takes it in its own work (storage
//! and the one-transaction counts), and the holder of a [`LimitHold`] takes no other lock that
//! such a transaction holds before it, so the lock cannot be part of a cycle. A wait for the
//! lock ends after [`LIMIT_LOCK_WAIT`] with the retryable `409` of [`limits_busy`]
//! (`Retry-After`), never longer and never as an internal error.
//!
//! A [`LimitHold`] of the Postgres store waits for its turn first: one waiter or holder per
//! tenant in a process (a fair queue), then a place among a few connections of its own (not of
//! the core pool), then the row lock in the lock queue of Postgres, so a stream of file commits
//! cannot keep it out and one busy tenant cannot take the places of the others. Its connection
//! has `idle_in_transaction_session_timeout` ([`super::postgres`] `LIMIT_HOLD_IDLE`, 60 s) and a
//! `statement_timeout` (30 s): a holder that stalls or loses its network path frees the tenant
//! row after that time, and the hold's next statement fails. A holder therefore does only
//! short work under the hold: counts and row writes, never a call to an object store or a
//! runtime (the plan change reads the bytes of static sites before it takes the hold).
//!
//! # The lock order of people and rights (Postgres)
//!
//! Who is in a space and what they may do are in several tables, and many operations lock some of
//! them: `removeMember`, `updateMember`, `createInvitation`, `acceptInvitation`, `addGrant`, `addAppRoleGrant`, the
//! consent for an agent, the bind at a sign-in, the trash and a purge. Each takes the locks that it
//! needs in this order (card PEOPLE):
//!
//! 1. the limit lock of the tenant ([`lock_for_count`]);
//! 2. the invitation;
//! 3. the publication lock and the tree lock (`crate::publication`, "Lock order");
//! 4. nodes;
//! 5. the membership;
//! 6. `grants` (with `share_index`), then `app_role_grants`;
//! 7. `share_links`;
//! 8. `agents`, then `agent_oauth_grants`;
//! 9. the journal counter of the tenant, which `journal::postgres::append` holds until the commit.
//!
//! Three rules follow. **No row lock after the first journal entry**: lock or change every row
//! first, then write the entries. Several rows of one table: lock them `order by id`. And a right
//! for a person is given with the membership row locked `for share`, or under the limit lock, so a
//! removal sees the right and ends it, or the right sees the removal.
//!
//! Two exceptions, neither of which can be part of a cycle. `acceptInvitation` writes the
//! membership before it locks nodes: it locks them `for share`, and nobody who holds a node
//! exclusively (the trash, a purge) waits for a membership. `removeMember` and `updateMember` end
//! matching open invitations after writing the membership: both hold the limit lock, and so does
//! each accept.
//! A new membership that a bind inserts after its entries is safe for the same reason.
//!
//! # The grace period of versions
//!
//! A plan change that lowers `version_days` or `version_count` keeps the old limits for
//! version history for [`VERSION_GRACE_DAYS`] days ([`VersionGrace`]). Older versions go only
//! after that date (at the next save of each file, as before), and the audit entry of the
//! change names the date. Why a grace period and not a notice that the change waits for: the
//! space's people see the entry at once, nothing is lost before the date, and named versions
//! are never removed, so they can name what they want to keep (design 21.7: "never deletion
//! without notice"). A server of the release before this one ignores the grace (migration
//! 0044 has the release rule: such a plan change waits for `RUUM_PLAN_DOWNGRADES=on`, set
//! after the rollout (`admin::plan`), and no rollback while a grace is active).

use super::Plan;
use crate::error::Result;
use crate::ids::TenantId;
use crate::tenants::limits::Limits;
use sqlx::PgConnection;
use time::OffsetDateTime;

/// How long a wait for the limit lock of a tenant may take, then the operation fails
/// (`lock_timeout`).
pub const LIMIT_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// The Postgres error code of a row lock that was not free in time (`lock_timeout`):
/// `lock_not_available`.
const LOCK_NOT_AVAILABLE: &str = "55P03";

/// How many days a smaller plan keeps the version history of the plan before it.
pub const VERSION_GRACE_DAYS: i64 = 30;

/// The limit lock of one tenant, held until dropped (see the module docs). `plan` is the plan
/// of the tenant read under the lock; it cannot change while the hold lives.
pub struct LimitHold {
    pub tenant: TenantId,
    pub plan: Plan,
    /// The store's part: for Postgres the open transaction that holds the row lock, for the
    /// in-memory store the guard of the tenant's async mutex.
    inner: Box<dyn std::any::Any + Send>,
}

impl LimitHold {
    pub fn new(tenant: TenantId, plan: Plan, inner: Box<dyn std::any::Any + Send>) -> Self {
        Self {
            tenant,
            plan,
            inner,
        }
    }

    /// The same hold with another plan (tests of the stores' check of `plan`).
    #[cfg(test)]
    pub(crate) fn with_plan(mut self, plan: Plan) -> Self {
        self.plan = plan;
        self
    }

    /// The store's part, when it has the type `T` (the store that made the hold).
    pub fn into_inner<T: 'static>(self) -> Option<Box<T>> {
        self.inner.downcast::<T>().ok()
    }

    /// The store's part in place, when it has the type `T`.
    pub fn inner_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.inner.downcast_mut::<T>()
    }
}

impl std::fmt::Debug for LimitHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LimitHold")
            .field("tenant", &self.tenant)
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}

/// Runs `sql` (a row lock of the tenant row, `$1` the tenant) with a `lock_timeout` of
/// [`LIMIT_LOCK_WAIT`] when the transaction has none or a longer one (the core pool's; a shorter
/// one, as on the public query path, stays), and puts the transaction's setting back after it,
/// so the rest of the caller's transaction waits as before. `404` when the tenant has no row. Returns the row.
async fn lock_row(
    conn: &mut PgConnection,
    tenant: TenantId,
    sql: &'static str,
) -> Result<sqlx::postgres::PgRow> {
    // In milliseconds, whatever unit the setting shows (`200ms`, `1min`); 0 is no limit.
    let before: i64 = sqlx::query_scalar(
        "select (extract(epoch from current_setting('lock_timeout')::interval) * 1000)::bigint",
    )
    .fetch_one(&mut *conn)
    .await?;
    let longer = before == 0 || u128::from(before.unsigned_abs()) > LIMIT_LOCK_WAIT.as_millis();
    if longer {
        sqlx::query("select set_config('lock_timeout', $1, true)")
            .bind(format!("{}ms", LIMIT_LOCK_WAIT.as_millis()))
            .execute(&mut *conn)
            .await?;
    }
    // A wait that ends (`55P03 lock_not_available`) is the retryable `409` of
    // [`limits_busy`], not an internal error (review of PLAN-2, required change 1). The
    // transaction is aborted then; the caller's error path rolls it back.
    let row = match sqlx::query(sql)
        .bind(tenant)
        .fetch_optional(&mut *conn)
        .await
    {
        Ok(row) => row.ok_or_else(|| crate::error::Error::not_found("tenant"))?,
        Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some(LOCK_NOT_AVAILABLE) => {
            return Err(limits_busy());
        }
        Err(e) => return Err(e.into()),
    };
    if longer {
        sqlx::query("select set_config('lock_timeout', $1, true)")
            .bind(format!("{before}ms"))
            .execute(&mut *conn)
            .await?;
    }
    Ok(row)
}

/// Locks the tenant row for an operation that adds to a counted item, and returns the plan
/// read under the lock (`404` for an unknown tenant). Waits at most [`LIMIT_LOCK_WAIT`]. The
/// caller counts and writes in the same transaction.
pub async fn lock_for_count(conn: &mut PgConnection, tenant: TenantId) -> Result<Plan> {
    use sqlx::Row;
    let row = lock_row(
        conn,
        tenant,
        "select plan from tenants where id = $1 for no key update",
    )
    .await?;
    Ok(row.try_get("plan")?)
}

/// `409 conflict`: the limit lock of the space was not free within [`LIMIT_LOCK_WAIT`] (a plan
/// change or many new items at the same time). Retryable.
pub fn limits_busy() -> crate::error::Error {
    crate::error::Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the space is busy with another change of its items or its plan",
        )
        .with_hint("try again in a moment")
        .with_retry_after(5),
    )
}

/// Locks the tenant row shared for a write of file content (the storage quota). Waits at most
/// [`LIMIT_LOCK_WAIT`]. The caller reads the plan and the usage after it, in the same
/// transaction.
pub async fn lock_for_storage(conn: &mut PgConnection, tenant: TenantId) -> Result<()> {
    lock_row(
        conn,
        tenant,
        "select 1 as one from tenants where id = $1 for share",
    )
    .await?;
    Ok(())
}

/// The version limits that a smaller plan keeps until `until` (see the module docs). `None`
/// is no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionGrace {
    pub until: OffsetDateTime,
    pub days: Option<u32>,
    pub count: Option<u32>,
}

/// The larger of two limits, where `None` is no limit.
fn larger(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        _ => None,
    }
}

impl VersionGrace {
    /// Whether the grace still holds at `now`.
    pub fn active(&self, now: OffsetDateTime) -> bool {
        now < self.until
    }

    /// `limits` with the version limits widened by the grace while it holds at `now`.
    pub fn widen(grace: Option<&Self>, mut limits: Limits, now: OffsetDateTime) -> Limits {
        if let Some(g) = grace.filter(|g| g.active(now)) {
            limits.version_days = larger(limits.version_days, g.days);
            limits.version_count = larger(limits.version_count, g.count);
        }
        limits
    }

    /// The grace that a change from limits `before` to limits `after` at `now` sets, when it
    /// lowers a version limit; `current` is the grace the tenant has now (an active one is
    /// kept in the new one, so a second smaller plan within the grace keeps the first
    /// plan's history too). `None` when no version limit gets lower.
    pub fn after_change(
        before: &Limits,
        after: &Limits,
        current: Option<&Self>,
        now: OffsetDateTime,
    ) -> Option<Self> {
        let lower = |from: Option<u32>, to: Option<u32>| match (from, to) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(f), Some(t)) => t < f,
        };
        if !lower(before.version_days, after.version_days)
            && !lower(before.version_count, after.version_count)
        {
            return None;
        }
        let (mut days, mut count) = (before.version_days, before.version_count);
        if let Some(c) = current.filter(|c| c.active(now)) {
            days = larger(days, c.days);
            count = larger(count, c.count);
        }
        Some(Self {
            until: now + time::Duration::days(VERSION_GRACE_DAYS),
            days,
            count,
        })
    }

    /// Reads the grace of a `tenants` row (`version_grace_until`, `version_grace_days`,
    /// `version_grace_count`).
    pub fn from_columns(
        until: Option<OffsetDateTime>,
        days: Option<i32>,
        count: Option<i32>,
    ) -> Option<Self> {
        let to_u32 = |v: Option<i32>| v.map(|v| u32::try_from(v.max(0)).unwrap_or(0));
        until.map(|until| Self {
            until,
            days: to_u32(days),
            count: to_u32(count),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tenants::plan_limits;

    #[test]
    fn a_grace_widens_only_while_it_holds() {
        let now = crate::now();
        let personal = plan_limits(Plan::Personal);
        let team = plan_limits(Plan::Team);
        let g = VersionGrace::after_change(&team, &personal, None, now).expect("lower");
        assert_eq!(g.until, now + time::Duration::days(VERSION_GRACE_DAYS));
        assert_eq!((g.days, g.count), (team.version_days, team.version_count));
        let w = VersionGrace::widen(Some(&g), personal.clone(), now);
        assert_eq!(
            (w.version_days, w.version_count),
            (team.version_days, team.version_count)
        );
        // At the stated time the plan's own limits apply.
        let w = VersionGrace::widen(Some(&g), personal.clone(), g.until);
        assert_eq!(
            (w.version_days, w.version_count),
            (personal.version_days, personal.version_count)
        );
        // A larger plan sets none.
        assert_eq!(
            VersionGrace::after_change(&personal, &team, None, now),
            None
        );
    }

    #[test]
    fn a_second_smaller_plan_keeps_the_first_history() {
        let now = crate::now();
        let (free, personal, team) = (
            plan_limits(Plan::Free),
            plan_limits(Plan::Personal),
            plan_limits(Plan::Team),
        );
        let first = VersionGrace::after_change(&team, &personal, None, now).unwrap();
        let later = now + time::Duration::days(10);
        let second = VersionGrace::after_change(&personal, &free, Some(&first), later).unwrap();
        assert_eq!(
            second.until,
            later + time::Duration::days(VERSION_GRACE_DAYS)
        );
        assert_eq!(
            (second.days, second.count),
            (team.version_days, team.version_count)
        );
        // From Free (no count) to Personal: the count was no limit, and stays so in the grace.
        let g = VersionGrace::after_change(&free, &personal, None, now).unwrap();
        assert_eq!(g.count, None);
        let w = VersionGrace::widen(Some(&g), personal.clone(), now);
        assert_eq!(w.version_count, None);
        assert_eq!(w.version_days, personal.version_days);
    }
}
