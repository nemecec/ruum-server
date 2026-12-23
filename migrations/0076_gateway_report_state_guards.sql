-- Report state guards and lock-free room pre-check (card GATEWAY-LOAD; backlogs T-340 and T-344;
-- extends migration 0045).
--
-- Expand only (design 12.7, decision 42):
-- 1. T-340: `ruum_gateway_report_put` and `ruum_gateway_report_admit` (and `_admit_v2`) count
--    before they write; under `repeatable read` or `serializable` the caller's snapshot predates
--    the advisory lock and the bounds can slip. Refuse any isolation level other than
--    `read committed` (SQLSTATE `25001`, as migrations 0046 and 0073).
-- 2. T-344: `ruum_gateway_report_admit_v2` checks every requested bucket for room in its live
--    window BEFORE taking the global advisory lock `pg_advisory_xact_lock(7262401, 3)`, and
--    returns which bucket was full and how many milliseconds remain in its window so each gateway
--    replica can answer `429` before taking a tenant turn or hitting Postgres.
-- 3. `ruum_gateway_report_admit` keeps its exact boolean signature (rolling-deploy and rollback
--    compatible) and delegates to `ruum_gateway_report_admit_v2`.

-- Adds a code or a session. `false` (nothing added) when the tenant holds its share, or when the
-- map is full and the tenant holds no entry to let go. Expired entries of the kind go first.
create or replace function ruum_gateway_report_put(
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
    -- The counts below hold only when each statement sees the rows that the writer before it
    -- committed (backlog T-340; as migrations 0046 and 0073).
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'ruum_gateway_report_put: read committed only' using errcode = '25001';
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

-- Counts one request in each bucket only when every bucket has room (backlogs T-340 and T-344).
-- Checks live buckets for room BEFORE taking the global advisory lock so refused flood requests
-- never serialize behind or hold the lock. On refusal due to a full bucket, returns that bucket's
-- kind, hash and remaining window time in milliseconds so the gateway replica can short-circuit
-- subsequent requests before taking a tenant turn.
create function ruum_gateway_report_admit_v2(
    p_tenant uuid,
    p_kinds smallint[],
    p_buckets bytea[],
    p_maxes integer[],
    p_maps smallint[],
    p_window_ms integer,
    p_cap integer,
    p_tenant_cap integer
)
returns table (
    admitted boolean,
    full_kind smallint,
    full_bucket bytea,
    full_until_ms integer
)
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
    v_window interval;
    v_n integer := coalesce(array_length(p_kinds, 1), 0);
    v_since timestamptz;
    v_cap integer;
    v_tenant_cap integer;
    v_count integer;
    v_start timestamptz;
    v_left_ms integer;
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
    -- The counts below hold only when each statement sees the rows that the writer before it
    -- committed (backlog T-340; as migrations 0046 and 0073).
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'ruum_gateway_report_admit: read committed only' using errcode = '25001';
    end if;
    -- At most 100,000 windows in each map, whatever the caller asks.
    v_cap := least(greatest(p_cap, 1), 100000);
    v_tenant_cap := least(greatest(p_tenant_cap, 1), v_cap);
    v_window := make_interval(secs => p_window_ms::double precision / 1000);
    perform set_config('ruum.system', 'on', true);
    -- Lock-free pre-check (backlog T-344): refuse a bucket that is already full in its live
    -- window without waiting for the global advisory lock. Expired windows (window_start <=
    -- v_since) are ignored here and reset under the lock below.
    v_now := clock_timestamp();
    v_since := v_now - v_window;
    for i in 1 .. v_n loop
        if p_maxes[i] <= 0 then
            perform set_config('ruum.system', coalesce(v_before, ''), true);
            return query select false, null::smallint, null::bytea, null::integer;
            return;
        end if;
        select w.count, w.window_start into v_count, v_start
            from public.gateway_report_windows w
            where w.tenant_id = p_tenant and w.kind = p_kinds[i] and w.bucket = p_buckets[i]
              and w.window_start > v_since;
        if found and v_count >= p_maxes[i] then
            v_left_ms := least(
                p_window_ms::double precision,
                greatest(
                    1::double precision,
                    ceil(extract(epoch from ((v_start + v_window) - v_now))::double precision * 1000)
                )
            )::integer;
            perform set_config('ruum.system', coalesce(v_before, ''), true);
            return query select false, p_kinds[i], p_buckets[i], v_left_ms;
            return;
        end if;
    end loop;
    perform pg_advisory_xact_lock(7262401, 3);
    -- The time after the wait for the lock (Kimi review of GW-SHARED, finding 2).
    v_now := clock_timestamp();
    v_since := v_now - v_window;
    -- Expired windows of the request's maps go first.
    delete from public.gateway_report_windows w
        where w.map = any (p_maps) and w.window_start <= v_since;
    -- Room in every bucket first: a refused request counts nowhere.
    for i in 1 .. v_n loop
        select w.count, w.window_start into v_count, v_start
            from public.gateway_report_windows w
            where w.tenant_id = p_tenant and w.kind = p_kinds[i] and w.bucket = p_buckets[i];
        if found then
            if v_count >= p_maxes[i] then
                v_left_ms := least(
                    p_window_ms::double precision,
                    greatest(
                        1::double precision,
                        ceil(extract(epoch from ((v_start + v_window) - v_now))::double precision * 1000)
                    )
                )::integer;
                perform set_config('ruum.system', coalesce(v_before, ''), true);
                return query select false, p_kinds[i], p_buckets[i], v_left_ms;
                return;
            end if;
        elsif p_maxes[i] <= 0 then
            perform set_config('ruum.system', coalesce(v_before, ''), true);
            return query select false, null::smallint, null::bytea, null::integer;
            return;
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
            return query select false, null::smallint, null::bytea, null::integer;
            return;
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
    return query select true, null::smallint, null::bytea, null::integer;
    return;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Compatibility wrapper with the exact signature of migration 0045 (for older gateway replicas
-- during a rolling deploy and for direct callers that only need a boolean).
create or replace function ruum_gateway_report_admit(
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
set lock_timeout = '2s'
as $$
declare
    v_admitted boolean;
begin
    select a.admitted into v_admitted
        from public.ruum_gateway_report_admit_v2(
            p_tenant, p_kinds, p_buckets, p_maxes, p_maps, p_window_ms, p_cap, p_tenant_cap
        ) a;
    return coalesce(v_admitted, false);
end
$$;

revoke all on function ruum_gateway_report_put(text, bytea, uuid, bytea, integer, integer, integer) from public;
revoke all on function ruum_gateway_report_admit(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer) from public;
revoke all on function ruum_gateway_report_admit_v2(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer) from public;

do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_gateway_report_put(text, bytea, uuid, bytea, integer, integer, integer) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_admit(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer) to ruum_gateway';
        execute 'grant execute on function ruum_gateway_report_admit_v2(uuid, smallint[], bytea[], integer[], smallint[], integer, integer, integer) to ruum_gateway';
    end if;
end
$$;
