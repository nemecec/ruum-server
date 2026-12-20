-- The visit map of the app gateway in one store for all gateway replicas (card REPORT-5, backlog
-- T-325; card G-4; card GW-SHARED, migration 0045; design 9.7; decision 0006-1, 0006-19).
--
-- Each gateway process keeps a map of the traces that it started for a visit (a proxied request)
-- and of the raw-copy locators that the core gave back for a visit's browser telemetry batches.
-- A report attaches only records of that map. With two replicas, a report read only the map of
-- the replica that served the preview or the filing, so records whose requests or batches
-- reached the other replica were not attached. Now every replica also writes its entries here
-- (in batches, about once a second) and a report reads them from here too.
--
-- Expand only (design 12.7, decision 42): one new table and three new functions. The previous
-- release reads and writes none of them; a rollback ignores them.
--
-- `gateway_visit_entries`: one row per trace (`kind` 1) or raw-copy locator (`kind` 2) of a
-- visit. `visit` is a keyed BLAKE3 hash of the visit cookie (the key is derived from the
-- gateway's own key), never the cookie. `payload` is sealed by the gateway (AES-256-GCM, a key
-- derived from the gateway's own key, bound to the kind, the visit hash and the tenant): it holds
-- the trace ID or the locator, the hash of the app session secret and the app and deployment. A
-- reader of this table or of a backup sees no visit, session, trace or record. Rows live at most
-- an hour.
--
-- Bounds (every function bounds its inputs, so the gateway's role cannot grow the table past
-- them): at most 64 traces and 256 locators per visit and tenant (the gateway's own map keeps
-- the same; the oldest go first), at most `p_max` rows in all (at most 200,000) and `p_tenant_max`
-- per tenant. A tenant at its share, or in a full table, lets go its own oldest row; a tenant
-- that holds none in a full table gets nothing stored (its report then has the records of the
-- serving replica only, as before). A write never ends another tenant's row (backlog T-234).
--
-- No foreign key to `tenants` (as migration 0045). Row-level security is forced; the functions
-- set the system flag for their own body only. The time is the database's.

create table gateway_visit_entries (
    seq        bigint generated always as identity primary key,
    tenant_id  uuid not null,
    visit      bytea not null check (octet_length(visit) = 32),
    kind       smallint not null check (kind in (1, 2)),
    expires_at timestamptz not null,
    payload    bytea not null check (octet_length(payload) between 1 and 4096)
);

create index gateway_visit_entries_visit_idx on gateway_visit_entries (tenant_id, visit, kind, seq);
create index gateway_visit_entries_tenant_idx on gateway_visit_entries (tenant_id, seq);
create index gateway_visit_entries_expiry_idx on gateway_visit_entries (expires_at);

alter table gateway_visit_entries enable row level security;
alter table gateway_visit_entries force row level security;
create policy tenant_isolation on gateway_visit_entries
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- Stores a batch of entries (at most 512) in the order given. The number of entries stored.
create function ruum_gateway_visit_put(
    p_tenants uuid[],
    p_visits bytea[],
    p_kinds smallint[],
    p_payloads bytea[],
    p_ttl_ms integer,
    p_max integer,
    p_tenant_max integer
)
returns integer
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
-- A wait for the lock below ends with an error after 2 s (as migration 0045).
set lock_timeout = '2s'
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_n integer;
    v_now timestamptz;
    v_max integer;
    v_tenant_max integer;
    v_all integer;
    v_mine integer;
    v_visit integer;
    v_cap integer;
    v_gone integer;
    v_done integer := 0;
    v_t uuid;
begin
    v_n := coalesce(cardinality(p_tenants), 0);
    if v_n not between 1 and 512
       or coalesce(cardinality(p_visits), 0) <> v_n
       or coalesce(cardinality(p_kinds), 0) <> v_n
       or coalesce(cardinality(p_payloads), 0) <> v_n
       or array_position(p_tenants, null) is not null
       or array_position(p_visits, null) is not null
       or array_position(p_kinds, null) is not null
       or array_position(p_payloads, null) is not null
       or exists (select 1 from unnest(p_visits) v where octet_length(v) <> 32)
       or exists (select 1 from unnest(p_kinds) k where k not in (1, 2))
       or exists (select 1 from unnest(p_payloads) p where octet_length(p) not between 1 and 4096)
       or p_ttl_ms is null or p_ttl_ms not between 1 and 3600000
       or p_max is null or p_tenant_max is null then
        raise exception 'ruum_gateway_visit_put: bad input' using errcode = '22023';
    end if;
    -- The counts below hold only when each statement sees the rows that the writer before it
    -- committed: under repeatable read or serializable the caller's snapshot is older than the
    -- lock, and the bounds would not hold (Kimi review of REPORT-5, finding 2).
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'ruum_gateway_visit_put: read committed only' using errcode = '25001';
    end if;
    -- At most 200,000 rows in all, whatever the caller asks.
    v_max := least(greatest(p_max, 1), 200000);
    v_tenant_max := least(greatest(p_tenant_max, 1), v_max);
    perform set_config('ruum.system', 'on', true);
    -- One writer at a time, so the counts below hold for the inserts (lock 4 of the gateway's
    -- report state; 1 to 3 are migration 0045's).
    perform pg_advisory_xact_lock(7262401, 4);
    v_now := clock_timestamp();
    -- Expired rows are nobody's live entries.
    delete from public.gateway_visit_entries where expires_at <= v_now;
    select count(*) into v_all from public.gateway_visit_entries;
    for v_t in select distinct t from unnest(p_tenants) t loop
        select count(*) into v_mine from public.gateway_visit_entries where tenant_id = v_t;
        for i in 1 .. v_n loop
            continue when p_tenants[i] <> v_t;
            v_cap := case p_kinds[i] when 1 then 64 else 256 end;
            -- A full visit lets go its own oldest entry of the kind.
            select count(*) into v_visit from public.gateway_visit_entries
                where tenant_id = v_t and visit = p_visits[i] and kind = p_kinds[i];
            while v_visit >= v_cap loop
                delete from public.gateway_visit_entries
                    where seq = (select e.seq from public.gateway_visit_entries e
                                 where e.tenant_id = v_t and e.visit = p_visits[i] and e.kind = p_kinds[i]
                                 order by e.seq limit 1);
                get diagnostics v_gone = row_count;
                exit when v_gone = 0;
                v_visit := v_visit - 1;
                v_mine := v_mine - 1;
                v_all := v_all - 1;
            end loop;
            -- A tenant at its share, or a full table, lets go the tenant's own oldest row, never
            -- another tenant's.
            v_gone := 1;
            while v_mine >= v_tenant_max or v_all >= v_max loop
                delete from public.gateway_visit_entries
                    where seq = (select e.seq from public.gateway_visit_entries e
                                 where e.tenant_id = v_t order by e.seq limit 1);
                get diagnostics v_gone = row_count;
                exit when v_gone = 0;
                v_mine := v_mine - 1;
                v_all := v_all - 1;
            end loop;
            continue when v_gone = 0;
            insert into public.gateway_visit_entries (tenant_id, visit, kind, expires_at, payload)
                values (v_t, p_visits[i], p_kinds[i],
                        v_now + make_interval(secs => p_ttl_ms::double precision / 1000), p_payloads[i]);
            v_mine := v_mine + 1;
            v_all := v_all + 1;
            v_done := v_done + 1;
        end loop;
    end loop;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_done;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- The live entries of one visit of one tenant, oldest first (at most 64 traces and 256
-- locators, as the put keeps them).
create function ruum_gateway_visit_get(p_tenant uuid, p_visit bytea)
returns table (kind smallint, payload bytea)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    if p_tenant is null or p_visit is null or octet_length(p_visit) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    return query
        select e.kind, e.payload from public.gateway_visit_entries e
            where e.tenant_id = p_tenant and e.visit = p_visit and e.expires_at > clock_timestamp()
            order by e.seq
            limit 320;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Deletes expired entries. The gateway calls it every minute (every replica). The number of rows
-- deleted.
create function ruum_gateway_visit_sweep()
returns bigint
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_n bigint;
begin
    perform set_config('ruum.system', 'on', true);
    delete from public.gateway_visit_entries where expires_at <= clock_timestamp();
    get diagnostics v_n = row_count;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_n;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_gateway_visit_put(uuid[], bytea[], smallint[], bytea[], integer, integer, integer) from public;
revoke all on function ruum_gateway_visit_get(uuid, bytea) from public;
revoke all on function ruum_gateway_visit_sweep() from public;

-- The gateway's role may execute the three functions (and still no table). A migration runner
-- without the role skips the grants; the deployment grants them (as for 0013 and 0045).
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_gateway_visit_put(uuid[], bytea[], smallint[], bytea[], integer, integer, integer) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_visit_get(uuid, bytea) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_visit_sweep() to ruum_gateway';
    end if;
end
$$;
