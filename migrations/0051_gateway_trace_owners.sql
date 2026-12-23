-- Which page keeps a trace, for all gateway replicas (card CONSENT-1; card REPORT-5, migration
-- 0046; design 9.7).
--
-- A page shows a proof of a trace that the gateway started for it, and the first page that shows it
-- keeps the trace. Each replica knew only the pages that reached it. Now a replica claims each
-- trace here before it writes the trace to `gateway_visit_entries`, and a report uses no trace
-- without a claim.
--
-- Expand only (design 12.7, decision 42): one new table, one new function, and
-- `ruum_gateway_visit_sweep` also deletes old claims (same signature, same answer). The release
-- before calls the sweep as it is and does not know the claims.
--
-- `gateway_trace_owners`: `trace` and `visit` are keyed BLAKE3 hashes (the key is derived from the
-- gateway's own key), so a reader of the table or of a backup sees no trace and no page.
-- `proof_end` is the end time in the proof, which the gateway signs. A claim lives five minutes
-- longer than the proof (the clocks of the replicas differ a little), so no proof outlives its
-- claim.
--
-- Bounds: at most `p_max` claims in all (at most 200,000; then no new claim) and `p_tenant_max` of
-- a tenant. A tenant at its share lets go the claim whose proof ends first, and takes no trace
-- whose proof ends at that time or before. So what it let go cannot be claimed again: each claim
-- that is left lives at least as long as the proof of the one that went. A refused claim means
-- fewer records in a report, never another page's.
--
-- No foreign key to `tenants` (as migration 0045). Row-level security is forced; the functions
-- set the system flag for their own body only.

create table gateway_trace_owners (
    tenant_id uuid not null,
    trace     bytea not null check (octet_length(trace) = 32),
    visit     bytea not null check (octet_length(visit) = 32),
    proof_end timestamptz not null,
    primary key (tenant_id, trace)
);

create index gateway_trace_owners_tenant_idx on gateway_trace_owners (tenant_id, proof_end);
create index gateway_trace_owners_end_idx on gateway_trace_owners (proof_end);

alter table gateway_trace_owners enable row level security;
alter table gateway_trace_owners force row level security;
create policy tenant_isolation on gateway_trace_owners
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- Claims a batch of traces (at most 512) in the order given (quickest when the traces of a tenant
-- are together). For each: whether the trace is this visit's now.
create function ruum_gateway_trace_claim(
    p_tenants uuid[],
    p_traces bytea[],
    p_visits bytea[],
    p_ends bigint[],
    p_max integer,
    p_tenant_max integer
)
returns boolean[]
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
set lock_timeout = '2s'
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_n integer := coalesce(cardinality(p_tenants), 0);
    v_max integer;
    v_tenant_max integer;
    v_all integer;
    v_mine integer;
    v_counted uuid;
    v_owner bytea;
    v_end timestamptz;
    v_first timestamptz;
    v_out boolean[] := '{}';
begin
    if v_n not between 1 and 512
       or coalesce(cardinality(p_traces), 0) <> v_n
       or coalesce(cardinality(p_visits), 0) <> v_n
       or coalesce(cardinality(p_ends), 0) <> v_n
       or array_position(p_tenants, null) is not null
       or array_position(p_traces, null) is not null
       or array_position(p_visits, null) is not null
       or array_position(p_ends, null) is not null
       or exists (select 1 from unnest(p_traces) t where octet_length(t) <> 32)
       or exists (select 1 from unnest(p_visits) v where octet_length(v) <> 32)
       or exists (select 1 from unnest(p_ends) e where e not between 0 and 253402300799)
       or p_max is null or p_tenant_max is null then
        raise exception 'ruum_gateway_trace_claim: bad input' using errcode = '22023';
    end if;
    -- As in ruum_gateway_visit_put: each statement must see what the writer before committed.
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'ruum_gateway_trace_claim: read committed only' using errcode = '25001';
    end if;
    v_max := least(greatest(p_max, 1), 200000);
    v_tenant_max := least(greatest(p_tenant_max, 1), v_max);
    perform set_config('ruum.system', 'on', true);
    -- One writer at a time (lock 5 of the gateway's report state; 4 is migration 0046's).
    perform pg_advisory_xact_lock(7262401, 5);
    delete from public.gateway_trace_owners
        where proof_end <= clock_timestamp() - interval '5 minutes';
    select count(*) into v_all from public.gateway_trace_owners;
    for i in 1 .. v_n loop
        select o.visit into v_owner from public.gateway_trace_owners o
            where o.tenant_id = p_tenants[i] and o.trace = p_traces[i];
        if found then
            v_out := v_out || (v_owner = p_visits[i]);
            continue;
        end if;
        v_end := to_timestamp(p_ends[i]);
        if v_counted is distinct from p_tenants[i] then
            v_counted := p_tenants[i];
            select count(*) into v_mine from public.gateway_trace_owners where tenant_id = v_counted;
        end if;
        if v_mine >= v_tenant_max then
            select min(proof_end) into v_first from public.gateway_trace_owners
                where tenant_id = p_tenants[i];
            if v_end <= v_first then
                v_out := v_out || false;
                continue;
            end if;
            delete from public.gateway_trace_owners
                where (tenant_id, trace) = (
                    select o.tenant_id, o.trace from public.gateway_trace_owners o
                        where o.tenant_id = p_tenants[i] order by o.proof_end limit 1);
            v_mine := v_mine - 1;
            v_all := v_all - 1;
        end if;
        if v_all >= v_max or v_end <= clock_timestamp() - interval '5 minutes' then
            v_out := v_out || false;
            continue;
        end if;
        insert into public.gateway_trace_owners (tenant_id, trace, visit, proof_end)
            values (p_tenants[i], p_traces[i], p_visits[i], v_end);
        v_mine := v_mine + 1;
        v_all := v_all + 1;
        v_out := v_out || true;
    end loop;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_out;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- As migration 0046, and the old claims. The answer is still the number of entries deleted.
create or replace function ruum_gateway_visit_sweep()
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
    delete from public.gateway_trace_owners
        where proof_end <= clock_timestamp() - interval '5 minutes';
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_n;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_gateway_trace_claim(uuid[], bytea[], bytea[], bigint[], integer, integer) from public;

-- As migration 0046: a migration runner without the role skips the grant; the deployment grants it.
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_gateway') then
        execute 'grant execute on function ruum_gateway_trace_claim(uuid[], bytea[], bytea[], bigint[], integer, integer) to ruum_gateway';
    end if;
end
$$;
