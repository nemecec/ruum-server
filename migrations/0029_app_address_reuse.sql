-- App addresses are scoped to the workspace (card ADDR-1; the person's decision of 2026-12-05,
-- item 1, which changes decision 0006 "retired_app_slugs"; docs/STEP3.md "Host names and slugs").
-- Numbered 0029 by the integration of run 24 (merge order: after LIM-1's 0026 to 0028; the branch had 0027).
--
-- A former app address of a tenant (a row of `retired_app_slugs`, kind `app`, that no app row
-- holds) may now be given again to another app of the same tenant, when a person asks for it
-- explicitly (`createApp` with `reuse_retired_address: true`). The row already names its tenant
-- (`tenant_id`, and the unique index `retired_app_slugs_app_idx` is per tenant), so a reuse only
-- moves the row to the new app node. A slug of another tenant is never visible and never in the
-- way (hosts have the tenant slug).
--
-- Expand only (design 12.7, decision 42): four nullable columns, two checks added `not valid`
-- (each holds for every existing row), and one new function. The previous release inserts rows with the old column list
-- and never reads the new columns; its `ruum_app_host_lookup` is unchanged.
--
-- 1. `app_name`: the name of the app that last held the slug, so a refusal can say "this address
--    was used by <app>" to a member of the tenant. Recorded when an app gets the slug; rows
--    from before this migration have none.
-- 2. `moved_to_app_node_id`, `moved_at`, `moved_by`: the optional "moved" page (the tenant's
--    choice). While set, the gateway answers the former address with a small page that links
--    to the address of that app of the same tenant, without starting any sandbox. It ends when
--    the slug is given again or a person removes it; the gateway shows nothing when the app is
--    in the trash or gone. `moved_by` is the user who set it (a person; agents cannot).
-- 3. `ruum_app_moved_lookup`: the narrow system lookup "former address to moved page" of the
--    gateway, as `ruum_app_host_lookup` (migration 0013): `security definer`, the system flag
--    for its own body only, a fixed `search_path`, and it returns only the app slug of the new
--    address (the tenant slug is the host's own), never an ID, a name or another tenant's data.

-- The checks are added `not valid` (Kimi review of ADDR-1, finding 1): Postgres then checks new
-- and changed rows at once but does not scan the table under the `alter table` lock. Every
-- existing row has the new columns null, so each check holds for it; a later migration may
-- `validate constraint` them (that step takes a lock that allows reads and writes).
alter table retired_app_slugs add column app_name text;
alter table retired_app_slugs add column moved_to_app_node_id uuid;
alter table retired_app_slugs add column moved_at timestamptz;
alter table retired_app_slugs add column moved_by uuid;
alter table retired_app_slugs add constraint retired_app_slugs_app_name_check
    check (app_name is null or char_length(app_name) between 1 and 255) not valid;
alter table retired_app_slugs add constraint retired_app_slugs_moved_check check (
    (moved_to_app_node_id is null or kind = 'app')
    and ((moved_to_app_node_id is null) = (moved_at is null))
) not valid;

create function ruum_app_moved_lookup(p_tenant_slug text, p_app_slug text)
returns table (app_slug text)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    perform set_config('ruum.system', 'on', true);
    return query
        select t.slug
        from public.tenant_app_settings s
        join public.retired_app_slugs r on r.tenant_id = s.tenant_id and r.kind = 'app'
            and r.slug = p_app_slug and r.moved_to_app_node_id is not null
        join public.apps t on t.tenant_id = s.tenant_id and t.node_id = r.moved_to_app_node_id
        join public.nodes n on n.tenant_id = t.tenant_id and n.id = t.node_id
            and n.trashed_at is null
        where s.slug = p_tenant_slug
          -- No app of the tenant holds the former address (also not one in the trash).
          and not exists (select 1 from public.apps h
                          where h.tenant_id = s.tenant_id and h.slug = p_app_slug)
          and t.slug <> p_app_slug
          -- The reserved slugs of docs/STEP3.md "Host names and slugs" (tenant and app).
          and not (p_tenant_slug = any (array['content', 'www', 'api', 'admin', 'static',
                   'internal', 'ruum', 'status', 'mail', 'report', 'preview', 'app', 'apps',
                   'auth', 'login', 'id', 'cdn', 'assets', 'docs', 'help', 'support', 'blog',
                   'dev', 'staging', 'test', 'mta-sts', 'autoconfig'])
                   or length(p_tenant_slug) < 3 or p_tenant_slug like '\_%')
          and not (p_app_slug = any (array['content', 'www', 'api', 'admin', 'static',
                   'internal', 'ruum', 'status', 'mail', 'report', 'preview', 'app', 'apps',
                   'auth', 'login', 'id', 'cdn', 'assets', 'docs', 'help', 'support', 'blog',
                   'dev', 'staging', 'test', 'mta-sts', 'autoconfig'])
                   or length(p_app_slug) < 3 or p_app_slug like '\_%');
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_app_moved_lookup(text, text) from public;

-- The gateway's role may execute the new lookup too (and still nothing else). A migration
-- runner without the role skips the grant; the deployment grants it (as for 0013).
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_app_moved_lookup(text, text) to ruum_gateway';
    end if;
end
$$;
