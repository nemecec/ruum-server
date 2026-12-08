-- Partner API key lookup at the gateway edge (card B-3a; docs/STEP3.md "System lookups" and
-- "Apps calling apps"; decision 0006-1).
--
-- Expand only (design 12.7, decision 42): one new narrow lookup function. The previous release
-- never calls it.
--
-- `ruum_partner_key_lookup`: the narrow system lookup "partner key to key". The gateway holds no
-- tenant keys and no general system access: its database role (`ruum_gateway`) may only execute
-- this function (besides `ruum_app_host_lookup` of 0013 and `ruum_app_moved_lookup` of 0029).
-- The function runs as its owner (`security definer`) with the system flag set for its own body
-- only (`ruum.system`, put back to the caller's value before it returns), a fixed `search_path`,
-- resolves the key by its 32-byte SHA-256 hash (`app_api_keys_hash_idx`), and returns only
-- `(tenant_id, key_id)` — never the key's name, scopes, expiry, revoked state or any other
-- column. The gateway then asks the core's internal API for the key's state inside that tenant.

create function ruum_partner_key_lookup(p_key_hash bytea)
returns table (tenant_id uuid, key_id uuid)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    -- The system flag of the caller, put back before the function returns (also on an error:
    -- the exception block is a subtransaction, which undoes the change).
    v_before text := current_setting('ruum.system', true);
begin
    if p_key_hash is null or octet_length(p_key_hash) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    return query
        select k.tenant_id, k.id
        from public.app_api_keys k
        where k.key_hash = p_key_hash;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_partner_key_lookup(bytea) from public;

-- The gateway's role may execute the new lookup too (and still nothing else). A migration
-- runner without the role skips the grant; the deployment grants it (as for 0013 and 0029).
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_partner_key_lookup(bytea) to ruum_gateway';
    end if;
end
$$;
