-- The time when a person last left a tenant also covers rights that waited for their address then
-- (card PEOPLE).
--
-- `principal_names.updated_at` of a user is written by `removeMember` only. From this release on,
-- a sign-in binds an email grant or an email app role grant only when it is newer than that time, and
-- the person can accept an invitation only when it is newer.
-- The previous release dated grants on nodes and invitations by the clock of the server and removals by the clock
-- of the database, so one of just before a removal can look newer than it. This moves the time of
-- each such removal on, to the newest grant or open invitation that waits in the tenant and was made
-- within five minutes after it: more than the clocks can differ. A later one is new and still counts.
-- A new one of those five minutes that still waits does not count: an admin makes it again.
--
-- Expand only (design 12.7, decision 42): no schema change, only times, which the previous release
-- never reads.

-- The tables force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

update principal_names p
set updated_at = w.newest
from (
    select q.tenant_id, q.principal_id, max(g.created_at) as newest
    from principal_names q
    join (
        select tenant_id, created_at from grants where grantee_kind = 'email'
        union all
        select tenant_id, created_at from app_role_grants where grantee_kind = 'email'
        union all
        select tenant_id, created_at from invitations
        where accepted_at is null and revoked_at is null
    ) g on g.tenant_id = q.tenant_id
       and g.created_at > q.updated_at
       and g.created_at <= q.updated_at + interval '5 minutes'
    where q.principal_kind = 'user'
    group by q.tenant_id, q.principal_id
) w
where p.tenant_id = w.tenant_id
  and p.principal_id = w.principal_id;
