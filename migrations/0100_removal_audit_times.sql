-- The members who were removed before this release (card SMALL-49, backlog T-592).
--
-- `acceptInvitation` compares the time of an invitation with the person's last removal. A release of
-- before dated invitations by the clock of the server, so one of before a removal can have a later
-- date. Migration 0090 covered five minutes of that. This follows the audit, as migration 0096
-- does for role changes: the database dates the entries of both. So `invitations_until` (migration
-- 0099) becomes the newest date of the open invitations that were made before the removal.
--
-- An entry has the time when its transaction began, and the two did not wait for each other. So an
-- invitation with a later entry than a removal can still be stored before that removal is, and a
-- removal of many grants can be slow. The audit cannot order the two then. A removal is always a
-- request, and it is rolled back when the request ends (RUUM_REQUEST_TIMEOUT_SECONDS, two minutes
-- unless an installation sets it). So an invitation counts as new only when its entry is more than a
-- day later; only a server that gave its requests more than a day could have an older one there. One
-- of that day, one with an earlier date than an older one, and one without an entry do not let the
-- person in: an admin sends it again. Other people can still accept them.
--
-- Only an invitation that still works matters, and only the removals since the first of them. So a
-- tenant without one reads no audit, and the others read their own, by the indexes on actor and time
-- and on tenant and time.
--
-- A step of its own, so the lock that adds the column is not held while this reads. It locks only
-- the rows that it changes; `lock_timeout` ends it instead of a long wait, and the next run tries
-- again. It can run again at any time: a time only moves on. Expand only (design 12.7, decision 42):
-- the previous release never reads the column.
set local lock_timeout = '10s';

-- The tables force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

-- Each audit entry is read once, and what belongs together is found by sorting: no step looks through
-- one list for each row of another, whatever the planner knows about the tables.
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
    where a.at >= t.made - interval '1 day'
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
        select tenant_id, null::uuid as user_id, made - interval '1 day' as at, created_at
        from open
        union all
        select tenant_id, user_id, at, null from last_removal
    ) o
), removed as (
    select tenant_id, user_id, greatest(at, newest) as at from in_order
    where user_id is not null
)
update principal_names p
set invitations_until = greatest(p.invitations_until, r.at)
from removed r
where p.tenant_id = r.tenant_id
  and p.principal_id = r.user_id
  and p.principal_kind = 'user'
  and r.at > greatest(p.updated_at, p.invitations_until);
