-- Role changes that a server without `role_lowered_at` wrote (card SMALL-50, backlog T-619).
--
-- `acceptInvitation` compares the time of an invitation with `memberships.role_lowered_at`
-- (migration 0095). For the changes of such a server the audit has the time of the change and of each
-- invitation, by the clock of the database, as in migration 0096.
--
-- An entry has the time when its transaction began, and the two did not wait for each other. So the
-- audit cannot order an invitation and a change that are close to each other. A change is always a
-- request, and it is rolled back when the request ends (RUUM_REQUEST_TIMEOUT_SECONDS, two minutes
-- unless an installation sets it). So an invitation counts as new only when its entry is more than a
-- day later than the change. One of that day, one with an earlier date than an older one, and one
-- without an entry do not raise the member's role: an admin sends it again. Other people can still
-- accept them. Nobody's role changes here.
--
-- A server that writes `role_lowered_at` holds the limit lock for a change and for an invitation, so
-- its times are exact. Its entries have `waiting_invitations_ended`, always, and this skips them. A
-- server from before migration 0095 does not write that field, also not during a rolling update. When
-- a member has a change of each in one day, nobody can tell which was last: a request that began
-- first can wait for the lock and end last. Then the day of the older server's change holds.
--
-- Only an invitation that still works matters, and only the changes since the first of them. So a
-- tenant without one reads no audit, and the others read their own, by the indexes on actor and time
-- and on tenant and time.
--
-- It locks only the rows that it changes; `lock_timeout` ends it instead of a long wait, and the
-- next run tries again. It can run again at any time: a time only moves on. Expand only (design 12.7,
-- decision 42): no table changes, and the release before works on.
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
), changes as materialized (
    -- Materialized: the casts below see only entries of this action.
    select a.tenant_id, a.target_id, a.at, a.data
    from (select tenant_id, min(made) as made from open group by tenant_id) t
    join audit a on a.tenant_id = t.tenant_id
    where a.at >= t.made - interval '1 day'
      and a.action = 'member.role_changed'
      and not a.data ? 'waiting_invitations_ended'
), last_change as (
    -- The last one of each member covers all that an earlier one covers.
    select c.tenant_id, c.target_id::uuid as user_id, max(c.at) as at
    from changes c
    where (c.data->>'new_role')::member_role < (c.data->>'old_role')::member_role
       or (c.data->>'new_role' = c.data->>'old_role'
           and (c.data->>'new_content_role')::grant_role
               < (c.data->>'old_content_role')::grant_role)
    group by c.tenant_id, c.target_id
), in_order as (
    -- For each change, the newest date of the invitations that were made before it.
    select o.tenant_id, o.user_id, o.at,
           max(o.created_at) over (partition by o.tenant_id order by o.at) as newest
    from (
        select tenant_id, null::uuid as user_id, made - interval '1 day' as at, created_at
        from open
        union all
        select tenant_id, user_id, at, null from last_change
    ) o
), lowered as (
    select tenant_id, user_id, greatest(at, newest) as at from in_order
    where user_id is not null
)
update memberships m
set role_lowered_at = greatest(m.role_lowered_at, l.at)
from lowered l
where m.tenant_id = l.tenant_id
  and m.user_id = l.user_id
  and (m.role_lowered_at is null or l.at > m.role_lowered_at);
