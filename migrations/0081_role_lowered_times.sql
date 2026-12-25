-- The members whose role was lowered in the days before this release (card INV-ROLE).
--
-- From this release on, `acceptInvitation` compares the time of an invitation with
-- `memberships.role_lowered_at` (migration 0080). This fills it for the changes of before, from the
-- audit entries that `updateMember` wrote. An invitation works for 14 days, so older changes need no
-- time; and only a tenant with an open invitation needs any. So each tenant reads a few days of its
-- own audit, by the index on tenant and time.
--
-- The previous release dated invitations by the clock of the server and a change by the clock of
-- the database. So the time moves on to the newest open invitation of the five minutes after the
-- change, as in the migration of the removal times (card PEOPLE). A new one of those five minutes
-- does not raise the role: an admin sends it again.
--
-- A step of its own, so the lock that adds the column is not held while this reads. It locks only
-- the rows that it changes; `lock_timeout` ends it instead of a long wait, and the next run tries
-- again. Expand only (design 12.7, decision 42): the previous release never reads the column.
set local lock_timeout = '10s';

-- The tables force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

with changes as materialized (
    -- Materialized: the casts below see only entries of this action.
    select a.tenant_id, a.target_id, a.at, a.data
    from (
        select distinct tenant_id from invitations
        where accepted_at is null and revoked_at is null
    ) t
    join audit a on a.tenant_id = t.tenant_id
    where a.at > now() - interval '15 days'
      and a.action = 'member.role_changed'
), lowered as (
    select c.tenant_id, c.target_id::uuid as user_id, max(greatest(c.at, (
        select max(i.created_at) from invitations i
        where i.tenant_id = c.tenant_id and i.accepted_at is null and i.revoked_at is null
          and i.created_at > c.at and i.created_at <= c.at + interval '5 minutes'
    ))) as at
    from changes c
    where (c.data->>'new_role')::member_role < (c.data->>'old_role')::member_role
       or (c.data->>'new_role' = c.data->>'old_role'
           and (c.data->>'new_content_role')::grant_role
               < (c.data->>'old_content_role')::grant_role)
    group by c.tenant_id, c.target_id
)
update memberships m
set role_lowered_at = greatest(m.role_lowered_at, l.at)
from lowered l
where m.tenant_id = l.tenant_id
  and m.user_id = l.user_id;
