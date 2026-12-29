-- The members removed before this release whose open invitations were dated by a server clock
-- (card SMALL-49, backlog T-592).
--
-- Migration 0090 moved `principal_names.updated_at` across a five-minute window only, so an open
-- invitation dated further ahead by a server clock could still look newer than an older removal.
-- This runs the same audit-based rule as migration 0096 once for removals (`member.removed`): the
-- database dates both `invitation.created` and `member.removed` in `audit`, so each removal's
-- `principal_names.updated_at` moves on to the newest `created_at` of open unexpired invitations
-- made before it (with a five-minute window for concurrent transactions that did not wait for each
-- other). An invitation without an `invitation.created` audit entry counts as older.
--
-- Only an invitation that still works matters, and only removals since the first of them. So a
-- tenant without one reads no audit, and the others read their own by the indexes on actor and
-- time and on tenant and time.
--
-- Locks only the rows of `principal_names` whose time moves on; `lock_timeout` ends the step
-- instead of a long wait, and the next run tries again. It can run again at any time: a time only
-- moves on. Expand only (design 12.7, decision 42): no schema change, only times that the previous
-- release never reads.
set local lock_timeout = '10s';

-- The tables force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

-- Each audit entry is read once, and what belongs together is found by sorting: no step looks
-- through one list for each row of another, whatever the planner knows about the tables.
with works as materialized (
    select tenant_id, id, created_by, created_at from invitations
    where accepted_at is null and revoked_at is null and expires_at > now()
), open as materialized (
    -- When each invitation was made, by its audit entry.
    select e.tenant_id, max(e.created_at) as created_at, coalesce(min(e.at), '-infinity') as made
    from (
        select tenant_id, id::text as invitation, created_at, null::timestamptz as at from works
        union all
        select a.tenant_id, a.target_id, null, a.at
        from (select distinct tenant_id, created_by from works) w
        join audit a on a.tenant_id = w.tenant_id and a.actor = w.created_by
        where a.action = 'invitation.created'
    ) e
    group by e.tenant_id, e.invitation
    having max(e.created_at) is not null
), removals as materialized (
    -- Materialized: the uuid cast below sees only entries of this action.
    select a.tenant_id, a.target_id, a.at
    from (select tenant_id, min(made) as made from open group by tenant_id) t
    join audit a on a.tenant_id = t.tenant_id
    where a.at >= t.made - interval '5 minutes'
      and a.action = 'member.removed'
), last_removal as (
    -- The last removal of each user covers all that an earlier one covers.
    select r.tenant_id, r.target_id::uuid as user_id, max(r.at) as at
    from removals r
    group by r.tenant_id, r.target_id
), in_order as (
    -- For each removal, the newest date of the invitations that were made before it.
    select o.tenant_id, o.user_id, o.at,
           max(o.created_at) over (partition by o.tenant_id order by o.at) as newest
    from (
        select tenant_id, null::uuid as user_id, made - interval '5 minutes' as at, created_at
        from open
        union all
        select tenant_id, user_id, at, null from last_removal
    ) o
), removed as (
    select tenant_id, user_id, greatest(at, newest) as at from in_order
    where user_id is not null
)
update principal_names p
set updated_at = greatest(p.updated_at, r.at)
from removed r
where p.tenant_id = r.tenant_id
  and p.principal_id = r.user_id
  and p.principal_kind = 'user'
  and r.at > p.updated_at;
