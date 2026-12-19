-- The report state of the app gateway in one store for all gateway replicas (card GW-SHARED,
-- backlog T-235; card G-4; design 9.7; decision 0006-1, 0006-19).
--
-- Before this migration the handoff codes, the report sessions and the report limit windows
-- lived in each gateway process. With two replicas, a code made on one replica was unknown to
-- the other, and each replica kept its own limits. Now they live in two tables that only the
-- gateway uses, through nine narrow functions.
--
-- Expand only (design 12.7, decision 42): two new tables and nine new functions. The previous
-- release reads and writes none of them.
--
-- 1. `gateway_report_pending`: the handoff codes (`kind = 'code'`, 60 seconds) and the report
--    sessions (`kind = 'session'`, 15 minutes). `key` is the BLAKE3 hash of the code or of the
--    session cookie, never the value. `payload` is sealed by the gateway (AES-256-GCM, a key
--    derived from the gateway's own key, bound to the kind, the key and the tenant): it holds the
--    visit (with the app session secret of a signed-in visitor) and the hash of the state or of
--    the CSRF token. A reader of this table or of a backup sees no code, session, secret or
--    visit. Per kind the store is bounded in all (`p_max`) and per tenant (`p_tenant_max`), as
--    the gateway's map was: a tenant that holds its share is refused; a full map lets go only the
--    requesting tenant's own oldest entry, or refuses that tenant when it holds none (backlog
--    T-234). A code is spent by any try. A session is claimed (`filing`) while its report is
--    filed, so it cannot be used twice even when its deletion after the filing fails.
-- 2. `gateway_report_windows`: the fixed-window counters of the report limits (per visitor, per
--    app and per tenant). `bucket` is a BLAKE3 hash (of the visit, the pairwise subject, the app
--    or the tenant), never a cookie or subject. Two maps (`map` 0: apps and tenants, 1:
--    visitors), each bounded in all (`p_cap`) and per tenant (`p_tenant_cap`): a new window of a
--    tenant that holds its share, or of a full map, lets go only that tenant's own oldest window,
--    or refuses that tenant when it holds none (Kimi review of GW-SHARED, round 3). A request
--    that one bucket refuses counts in none.
--
-- No foreign key to `tenants`: the rows live at most one window (an hour) and every function
-- and the gateway's sweep delete expired rows; a key would make each handoff lock the tenant
-- row. Row-level security is forced as on every tenant table; the functions set the system flag
-- for their own body only (as `ruum_app_host_lookup`, migration 0013). The time is the
-- database's (`clock_timestamp()`), so all replicas use one clock.
--
-- The gateway's role (`ruum_gateway`) may execute the nine functions and still reads or writes
-- no table (`deploy/staging/k8s/sql/ruum-gateway-grants.sql` checks it). Each function bounds
-- its inputs, so the role cannot grow the tables past the limits below.

create table gateway_report_pending (
    key         bytea primary key check (octet_length(key) = 32),
    kind        text not null check (kind in ('code', 'session')),
    tenant_id   uuid not null,
    -- The order of arrival (the oldest entry of a tenant goes first).
    seq         bigint generated always as identity,
    created_at  timestamptz not null,
    expires_at  timestamptz not null,
    payload     bytea not null check (octet_length(payload) between 1 and 4096),
    previews    integer not null default 0 check (previews >= 0),
    -- A session whose report is being filed: no preview and no second filing meanwhile; it is
    -- deleted when the report is filed, released when the core refused it, and kept (unusable)
    -- until it expires when the answer is unknown (Kimi review of GW-SHARED, finding 1).
    filing      boolean not null default false
);

create index gateway_report_pending_expiry_idx on gateway_report_pending (kind, expires_at);
create index gateway_report_pending_tenant_idx on gateway_report_pending (kind, tenant_id, seq);

create table gateway_report_windows (
    tenant_id    uuid not null,
    kind         smallint not null check (kind between 1 and 32),
    bucket       bytea not null check (octet_length(bucket) = 32),
    map          smallint not null check (map in (0, 1)),
    window_start timestamptz not null,
    count        integer not null check (count >= 0),
    primary key (tenant_id, kind, bucket)
);

create index gateway_report_windows_age_idx on gateway_report_windows (map, window_start);

alter table gateway_report_pending enable row level security;
alter table gateway_report_pending force row level security;
create policy tenant_isolation on gateway_report_pending
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

alter table gateway_report_windows enable row level security;
alter table gateway_report_windows force row level security;
create policy tenant_isolation on gateway_report_windows
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- ---------------------------------------------------------------------------- codes and sessions

-- Adds a code or a session. `false` (nothing added) when the tenant holds its share, or when the
-- map is full and the tenant holds no entry to let go. Expired entries of the kind go first.
create function ruum_gateway_report_put(
    p_kind text,
    p_key bytea,
    p_tenant uuid,
    p_payload bytea,
    p_ttl_ms integer,
    p_max integer,
    p_tenant_max integer
)
returns boolean
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
-- A wait for the lock below ends with an error after 2 s, so a flood of handoffs cannot hold
-- the gateway's connections (review of GW-SHARED, finding 1).
set lock_timeout = '2s'
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_now timestamptz;
    v_max integer;
    v_tenant_max integer;
    v_all integer;
    v_mine integer;
    v_gone integer;
begin
    if p_kind is null or p_kind not in ('code', 'session')
       or p_key is null or octet_length(p_key) <> 32
       or p_tenant is null
       or p_payload is null or octet_length(p_payload) not between 1 and 4096
       or p_ttl_ms is null or p_ttl_ms not between 1 and 3600000
       or p_max is null or p_tenant_max is null then
        raise exception 'ruum_gateway_report_put: bad input' using errcode = '22023';
    end if;
    -- At most 100,000 entries of a kind, whatever the caller asks.
    v_max := least(greatest(p_max, 1), 100000);
    v_tenant_max := least(greatest(p_tenant_max, 1), v_max);
    perform set_config('ruum.system', 'on', true);
    -- One writer of a kind at a time, so the counts below hold for the insert.
    perform pg_advisory_xact_lock(7262401, case p_kind when 'code' then 1 else 2 end);
    -- The time after the wait for the lock (Kimi review of GW-SHARED, finding 2).
    v_now := clock_timestamp();
    delete from public.gateway_report_pending
        where kind = p_kind and expires_at <= v_now;
    select count(*) into v_mine from public.gateway_report_pending
        where kind = p_kind and tenant_id = p_tenant;
    if v_mine >= v_tenant_max then
        perform set_config('ruum.system', coalesce(v_before, ''), true);
        return false;
    end if;
    select count(*) into v_all from public.gateway_report_pending where kind = p_kind;
    -- A full map lets go the requesting tenant's own oldest entry, never another tenant's.
    while v_all >= v_max loop
        delete from public.gateway_report_pending
            where key = (select p.key from public.gateway_report_pending p
                         where p.kind = p_kind and p.tenant_id = p_tenant
                         order by p.seq limit 1);
        get diagnostics v_gone = row_count;
        if v_gone = 0 then
            perform set_config('ruum.system', coalesce(v_before, ''), true);
            return false;
        end if;
        v_all := v_all - 1;
    end loop;
    insert into public.gateway_report_pending (key, kind, tenant_id, created_at, expires_at, payload)
        values (p_key, p_kind, p_tenant, v_now,
                v_now + make_interval(secs => p_ttl_ms::double precision / 1000), p_payload)
        on conflict (key) do nothing;
    get diagnostics v_gone = row_count;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_gone = 1;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Takes a code (spent by any try): its tenant and sealed payload when it was live, nothing
-- otherwise.
create function ruum_gateway_report_take(p_key bytea)
returns table (tenant_id uuid, payload bytea)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    if p_key is null or octet_length(p_key) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    return query
        with gone as (
            delete from public.gateway_report_pending p
                where p.key = p_key and p.kind = 'code'
                returning p.tenant_id, p.payload, p.expires_at
        )
        select g.tenant_id, g.payload from gone g where g.expires_at > clock_timestamp();
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- A live report session that is not being filed: its tenant and sealed payload. An expired
-- session is deleted.
create function ruum_gateway_report_session(p_key bytea)
returns table (tenant_id uuid, payload bytea)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    if p_key is null or octet_length(p_key) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    delete from public.gateway_report_pending p
        where p.key = p_key and p.kind = 'session' and p.expires_at <= clock_timestamp();
    return query
        select p.tenant_id, p.payload from public.gateway_report_pending p
        where p.key = p_key and p.kind = 'session' and p.expires_at > clock_timestamp()
          and not p.filing;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Counts one preview of a live session: 'counted', 'limited' (it had `p_max` already) or
-- 'missing' (no live session).
create function ruum_gateway_report_preview(p_key bytea, p_max integer)
returns text
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_n integer;
    v_answer text;
begin
    if p_key is null or octet_length(p_key) <> 32 or p_max is null then
        return 'missing';
    end if;
    perform set_config('ruum.system', 'on', true);
    update public.gateway_report_pending p set previews = p.previews + 1
        where p.key = p_key and p.kind = 'session' and p.expires_at > clock_timestamp()
          and not p.filing
          and p.previews < p_max;
    get diagnostics v_n = row_count;
    if v_n = 1 then
        v_answer := 'counted';
    elsif exists (select 1 from public.gateway_report_pending p
                  where p.key = p_key and p.kind = 'session'
                    and p.expires_at > clock_timestamp() and not p.filing) then
        v_answer := 'limited';
    else
        v_answer := 'missing';
    end if;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_answer;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Claims a live session for the filing of its report: `true` when it was live and not claimed.
create function ruum_gateway_report_claim(p_key bytea)
returns boolean
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_n integer;
begin
    if p_key is null or octet_length(p_key) <> 32 then
        return false;
    end if;
    perform set_config('ruum.system', 'on', true);
    update public.gateway_report_pending p set filing = true
        where p.key = p_key and p.kind = 'session' and p.expires_at > clock_timestamp()
          and not p.filing;
    get diagnostics v_n = row_count;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_n = 1;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Releases the claim of a session whose report the core refused (the reporter may try again).
create function ruum_gateway_report_release(p_key bytea)
returns void
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    if p_key is null or octet_length(p_key) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    update public.gateway_report_pending p set filing = false
        where p.key = p_key and p.kind = 'session';
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Ends a report session (a filed report).
create function ruum_gateway_report_end(p_key bytea)
returns void
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
begin
    if p_key is null or octet_length(p_key) <> 32 then
        return;
    end if;
    perform set_config('ruum.system', 'on', true);
    delete from public.gateway_report_pending p where p.key = p_key and p.kind = 'session';
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- ---------------------------------------------------------------------------- windows

-- Counts one request in each bucket (`p_kinds[i]`, `p_buckets[i]`, at most `p_maxes[i]` per
-- window, in map `p_maps[i]`) only when every bucket has room: `false` and nothing counted
-- otherwise. Each map holds at most `p_cap` windows, and at most `p_tenant_cap` of one tenant.
-- A new bucket of a tenant that holds its share, or of a full map, lets go the requesting
-- tenant's own oldest window (never one of this request's buckets); when the tenant holds none
-- to let go, the request is refused. So a tenant never ends another tenant's window (Kimi
-- review of GW-SHARED, round 3), and to fill a map at least `p_cap / p_tenant_cap` tenants
-- must each hold their whole share (as for codes and sessions, backlog T-234).
create function ruum_gateway_report_admit(
    p_tenant uuid,
    p_kinds smallint[],
    p_buckets bytea[],
    p_maxes integer[],
    p_maps smallint[],
    p_window_ms integer,
    p_cap integer,
    p_tenant_cap integer
)
returns boolean
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
-- A wait for the lock below ends with an error after 2 s, so a flood of handoffs cannot hold
-- the gateway's connections (review of GW-SHARED, finding 1).
set lock_timeout = '2s'
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_now timestamptz;
    v_n integer := coalesce(array_length(p_kinds, 1), 0);
    v_since timestamptz;
    v_cap integer;
    v_tenant_cap integer;
    v_count integer;
    v_all integer;
    v_mine integer;
    v_new integer;
    v_kept integer;
    v_evict integer[] := array[0, 0];
    v_done integer;
begin
    if p_tenant is null or v_n > 8
       or coalesce(array_length(p_buckets, 1), 0) <> v_n
       or coalesce(array_length(p_maxes, 1), 0) <> v_n
       or coalesce(array_length(p_maps, 1), 0) <> v_n
       or p_window_ms is null or p_window_ms not between 1 and 3600000
       or p_cap is null or p_tenant_cap is null then
        raise exception 'ruum_gateway_report_admit: bad input' using errcode = '22023';
    end if;
    for i in 1 .. v_n loop
        if p_kinds[i] is null or p_kinds[i] not between 1 and 32
           or p_buckets[i] is null or octet_length(p_buckets[i]) <> 32
           or p_maxes[i] is null or p_maps[i] is null or p_maps[i] not in (0, 1) then
            raise exception 'ruum_gateway_report_admit: bad input' using errcode = '22023';
        end if;
        -- One bucket once per request.
        for j in 1 .. i - 1 loop
            if p_kinds[j] = p_kinds[i] and p_buckets[j] = p_buckets[i] then
                raise exception 'ruum_gateway_report_admit: bad input' using errcode = '22023';
            end if;
        end loop;
    end loop;
    -- At most 100,000 windows in each map, whatever the caller asks.
    v_cap := least(greatest(p_cap, 1), 100000);
    v_tenant_cap := least(greatest(p_tenant_cap, 1), v_cap);
    perform set_config('ruum.system', 'on', true);
    perform pg_advisory_xact_lock(7262401, 3);
    -- The time after the wait for the lock (Kimi review of GW-SHARED, finding 2).
    v_now := clock_timestamp();
    v_since := v_now - make_interval(secs => p_window_ms::double precision / 1000);
    -- Expired windows of the request's maps go first.
    delete from public.gateway_report_windows w
        where w.map = any (p_maps) and w.window_start <= v_since;
    -- Room in every bucket first: a refused request counts nowhere.
    for i in 1 .. v_n loop
        select w.count into v_count
            from public.gateway_report_windows w
            where w.tenant_id = p_tenant and w.kind = p_kinds[i] and w.bucket = p_buckets[i];
        if found then
            if v_count >= p_maxes[i] then
                perform set_config('ruum.system', coalesce(v_before, ''), true);
                return false;
            end if;
        elsif p_maxes[i] <= 0 then
            perform set_config('ruum.system', coalesce(v_before, ''), true);
            return false;
        end if;
    end loop;
    -- Room in each map for the request's new buckets, from the tenant's own windows only.
    for m in 0 .. 1 loop
        v_new := 0;
        v_kept := 0;
        for i in 1 .. v_n loop
            if p_maps[i] = m then
                if exists (select 1 from public.gateway_report_windows w
                           where w.tenant_id = p_tenant and w.kind = p_kinds[i]
                             and w.bucket = p_buckets[i]) then
                    v_kept := v_kept + 1;
                else
                    v_new := v_new + 1;
                end if;
            end if;
        end loop;
        continue when v_new = 0;
        select count(*), count(*) filter (where w.tenant_id = p_tenant)
            into v_all, v_mine
            from public.gateway_report_windows w where w.map = m;
        v_evict[m + 1] := greatest(v_all + v_new - v_cap, v_mine + v_new - v_tenant_cap, 0);
        if v_evict[m + 1] > v_mine - v_kept then
            perform set_config('ruum.system', coalesce(v_before, ''), true);
            return false;
        end if;
    end loop;
    for m in 0 .. 1 loop
        if v_evict[m + 1] > 0 then
            -- The requesting tenant's own oldest windows, never this request's buckets.
            delete from public.gateway_report_windows w
                where (w.tenant_id, w.kind, w.bucket) in (
                    select o.tenant_id, o.kind, o.bucket
                    from public.gateway_report_windows o
                    where o.map = m and o.tenant_id = p_tenant
                      and not exists (select 1 from unnest(p_kinds, p_buckets) as r(k, b)
                                      where r.k = o.kind and r.b = o.bucket)
                    order by o.window_start, o.kind, o.bucket
                    limit v_evict[m + 1]);
        end if;
    end loop;
    for i in 1 .. v_n loop
        update public.gateway_report_windows w
            set count = w.count + 1
            where w.tenant_id = p_tenant and w.kind = p_kinds[i] and w.bucket = p_buckets[i];
        get diagnostics v_done = row_count;
        if v_done = 0 then
            insert into public.gateway_report_windows
                (tenant_id, kind, bucket, map, window_start, count)
                values (p_tenant, p_kinds[i], p_buckets[i], p_maps[i], v_now, 1);
        end if;
    end loop;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return true;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- ---------------------------------------------------------------------------- the sweep

-- Deletes expired codes and sessions, and windows older than `p_window_ms`. The gateway calls it
-- every minute (every replica; a second call finds nothing). The number of rows deleted.
create function ruum_gateway_report_sweep(p_window_ms integer)
returns bigint
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_now timestamptz := clock_timestamp();
    v_a bigint;
    v_b bigint;
begin
    if p_window_ms is null or p_window_ms not between 1 and 86400000 then
        raise exception 'ruum_gateway_report_sweep: bad input' using errcode = '22023';
    end if;
    perform set_config('ruum.system', 'on', true);
    delete from public.gateway_report_pending p where p.expires_at <= v_now;
    get diagnostics v_a = row_count;
    -- No window outlives an hour, whatever the caller asks.
    delete from public.gateway_report_windows w
        where w.window_start <= v_now - make_interval(secs => least(p_window_ms, 3600000)::double precision / 1000);
    get diagnostics v_b = row_count;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_a + v_b;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_gateway_report_put(text, bytea, uuid, bytea, integer, integer, integer) from public;
revoke all on function ruum_gateway_report_take(bytea) from public;
revoke all on function ruum_gateway_report_session(bytea) from public;
revoke all on function ruum_gateway_report_preview(bytea, integer) from public;
revoke all on function ruum_gateway_report_claim(bytea) from public;
revoke all on function ruum_gateway_report_release(bytea) from public;
revoke all on function ruum_gateway_report_end(bytea) from public;
revoke all on function ruum_gateway_report_admit(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer) from public;
revoke all on function ruum_gateway_report_sweep(integer) from public;

-- The gateway's role may execute the nine functions (and still no table). A migration runner
-- without the role skips the grants; the deployment grants them (as for 0013 and 0029).
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_gateway_report_put(text, bytea, uuid, bytea, integer, integer, integer) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_take(bytea) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_session(bytea) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_preview(bytea, integer) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_claim(bytea) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_release(bytea) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_end(bytea) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_admit(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_sweep(integer) to ruum_gateway';
    end if;
end
$$;
