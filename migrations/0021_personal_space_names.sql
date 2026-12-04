-- A personal space is named with the person's plain name (card ADMIN-2, backlog P-152).
--
-- Sign-up named a personal tenant "<display name>'s space" (the first 80 characters of the
-- display name), in English also for people who use the Estonian UI. The person decided on
-- 2026-12-04: the name is the plain name ("Neeme Praks"), with no suffix in any language; the UI
-- shows the kind ("Personal space", "Isiklik ruum") apart. New personal tenants get the plain
-- name from this release on (`identity::memory::personal_tenant_name`).
--
-- This migration renames, once, the personal tenants whose name is still exactly the generated
-- one for their owner's current display name, and that the person never renamed (no
-- `tenant.updated` entry with another name). A name the person changed stays. So does a
-- generated name of an older display name: it cannot be told apart from a name the person chose.
-- The new name is the display name without surrounding spaces, at most 100 characters (the limit
-- of tenant names). A display name with control characters is left alone (a name may not hold
-- them).
--
-- Expand only (design 12.7, decision 42): no schema change, only names. The previous release
-- reads any name. While both releases run, a sign-up on the previous release still gets the old
-- form; the person can rename it on the Admin page.
--
-- The rename writes no audit entry: it is not an action of a person or an agent in the tenant
-- (the audit log has no system actor), and the name before is the generated one.

-- `tenants` and `users` force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

update tenants t
set name = n.new_name,
    updated_at = now()
from (
    select u.tenant_id,
           left(u.display_name, 80) || '''s space' as old_name,
           nullif(rtrim(left(btrim(u.display_name), 100)), '') as new_name
    from users u
    join memberships m on m.tenant_id = u.tenant_id and m.user_id = u.id and m.role = 'owner'
    where u.deleted_at is null
) n
where t.id = n.tenant_id
  and t.kind = 'personal'
  and t.name = n.old_name
  and n.new_name is not null
  and n.new_name !~ '[[:cntrl:]]'
  and t.name <> n.new_name
  -- Renamed away and back by hand (Kimi review of ADMIN-2): an earlier `tenant.updated` entry
  -- with another name means the person chose this name. (A policy change writes the current
  -- name, so it does not count; nor does an entry without a name, such as the choice of the app
  -- slug.)
  and not exists (
      select 1 from audit a
      where a.tenant_id = t.id
        and a.action = 'tenant.updated'
        and a.data ? 'name'
        and a.data ->> 'name' is distinct from t.name
  );
