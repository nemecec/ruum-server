-- The feed that tells the app gateways of a change (card GW-FEED; backlog T-549, T-190, PR1-4,
-- T-209, G1A-1; decision 0006-1; design 12.7).
--
-- A gateway keeps answers for up to 3 seconds. A write that makes such an answer wrong adds a row
-- here in its own transaction, and `ruum-server` passes the rows on to the gateways that wait on
-- its internal listener (`GET /internal/gateway/v1/invalidations`). The time limits of the
-- gateway's caches stay: a missing row or a missing feed only means that a change takes them.
--
-- Expand only (design 12.7, decision 42): two new tables and two new functions. The previous
-- release neither reads nor writes them, so its changes reach the gateways after the time limits.
--
-- `gateway_invalidations`: which answers to drop. IDs, a kind and a host name; no names of people,
-- no addresses, no secrets. The rows of one transaction are unique, so a transaction that writes
-- a thousand grants adds one row.
--
-- There is no number that readers count on: numbers of a sequence are not in the order of the
-- commits. A reader names what it has seen by a snapshot (`pg_snapshot`): the rows that are new to
-- it are those of the transactions that had not begun then, and of those that were still open.
-- Both are index lookups, so a transaction that stays open for hours makes no read longer.
--
-- No `NOTIFY`: at the commit of a transaction that notifies, Postgres takes one lock for the
-- whole cluster, so all these writes would commit one after the other. The servers look instead.
--
-- No foreign key to `tenants` (as migrations 0045 and 0046): the rows live a few minutes.
create table gateway_invalidations (
    txid      xid8 not null default pg_current_xact_id(),
    tenant_id uuid not null,
    kind      smallint not null check (kind between 1 and 32),
    app_id    uuid,
    target_id uuid,
    host      text check (char_length(host) between 1 and 255),
    constraint gateway_invalidations_once
        unique nulls not distinct (txid, tenant_id, kind, app_id, target_id, host)
);

alter table gateway_invalidations enable row level security;
alter table gateway_invalidations force row level security;
create policy tenant_isolation on gateway_invalidations
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- How far the rows are swept. A row can commit long after it was written, so its age says nothing
-- about who has seen it. The sweep remembers a snapshot (`pending`) and, when that is old enough,
-- deletes what was visible in it. One row for the platform (as `authz_schema_version`).
create table gateway_invalidation_sweeps (
    one_row    boolean primary key default true check (one_row),
    pending    pg_snapshot not null,
    pending_at timestamptz not null,
    -- Rows visible in this snapshot may be gone: a reader that has not seen all of it starts again.
    swept      pg_snapshot,
    -- All rows visible in this snapshot are gone: the next sweep does not look at them again.
    done       pg_snapshot
);

alter table gateway_invalidation_sweeps enable row level security;
alter table gateway_invalidation_sweeps force row level security;
create policy system_only on gateway_invalidation_sweeps
    using (ruum_is_system())
    with check (ruum_is_system());

-- What is new since the snapshot `p_after` (null: nothing, only the snapshot of now).
--
-- `how` 0: `items` are the rows. 1: there are more than `p_max`, so `items` names each tenant
-- once and each host name once (a gateway keeps "no such domain" by the host only). 2: there are
-- more than `p_max` of these or more than `p_scan` rows; `items` is empty and
-- the reader starts again.
--
-- STABLE, so every query in it uses the one snapshot of the calling statement: `snap` says
-- exactly which transactions the answer covers.
create function ruum_gateway_invalidations_read(
    p_after pg_snapshot,
    p_max   integer default 512,
    p_scan  integer default 50000
)
returns table (snap text, swept_snap text, how integer, items jsonb)
language plpgsql
stable
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before  text := current_setting('ruum.system', true);
    v_rows    bigint;
    v_names   bigint;
begin
    if p_max is null or p_max not between 1 and 5000
       or p_scan is null or p_scan not between 1 and 1000000 then
        raise exception 'ruum_gateway_invalidations_read: bad input' using errcode = '22023';
    end if;
    perform set_config('ruum.system', 'on', true);
    snap := pg_current_snapshot()::text;
    select s.swept::text into swept_snap from public.gateway_invalidation_sweeps s;
    how := 0;
    items := '[]'::jsonb;
    if p_after is not null then
        select count(*),
               coalesce(jsonb_agg(jsonb_build_object(
                   'kind', r.kind, 'tenant_id', r.tenant_id, 'app_id', r.app_id,
                   'target_id', r.target_id, 'host', r.host, 'tenant_slug', t.slug)), '[]'::jsonb)
          into v_rows, items
          from (
              (select g.* from public.gateway_invalidations g
                where g.txid >= pg_snapshot_xmax(p_after))
              union all
              (select g.* from public.gateway_invalidations g
                where g.txid = any (array(select pg_snapshot_xip(p_after))))
              limit p_max + 1
          ) r
          left join public.tenant_app_settings t on t.tenant_id = r.tenant_id;
        if v_rows > p_max then
            with some_rows as materialized (
                (select g.tenant_id, g.host from public.gateway_invalidations g
                  where g.txid >= pg_snapshot_xmax(p_after))
                union all
                (select g.tenant_id, g.host from public.gateway_invalidations g
                  where g.txid = any (array(select pg_snapshot_xip(p_after))))
                limit p_scan + 1
            ), names as materialized (
                select distinct a.tenant_id, a.host
                  from (select s.tenant_id, null::text as host from some_rows s
                        union all
                        select s.tenant_id, s.host from some_rows s where s.host is not null) a
                 limit p_max + 1
            )
            select (select count(*) from some_rows), count(*),
                   jsonb_agg(jsonb_build_object('tenant_id', n.tenant_id, 'host', n.host,
                                                'tenant_slug', t.slug))
              into v_rows, v_names, items
              from names n
              left join public.tenant_app_settings t on t.tenant_id = n.tenant_id;
            how := 1;
            if v_rows > p_scan or v_names > p_max then
                how := 2;
                items := '[]'::jsonb;
            end if;
        end if;
    end if;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return next;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Deletes at most `p_batch` rows that every reader of the last `p_age_ms` has seen. Returns how
-- many. 0 also while another server sweeps.
create function ruum_gateway_invalidations_sweep(p_age_ms integer, p_batch integer)
returns integer
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_state  public.gateway_invalidation_sweeps;
    v_now    timestamptz := clock_timestamp();
    v_gone   integer := 0;
begin
    if p_age_ms is null or p_age_ms not between 0 and 86400000
       or p_batch is null or p_batch not between 1 and 5000 then
        raise exception 'ruum_gateway_invalidations_sweep: bad input' using errcode = '22023';
    end if;
    -- 7262401 is the lock family of migration 0045.
    if not pg_try_advisory_xact_lock(7262402, 1) then
        return 0;
    end if;
    perform set_config('ruum.system', 'on', true);
    select * into v_state from public.gateway_invalidation_sweeps;
    if not found then
        insert into public.gateway_invalidation_sweeps (pending, pending_at)
            values (pg_current_snapshot(), v_now);
    elsif v_state.pending_at > v_now then
        -- The clock went back: the age counts from now.
        update public.gateway_invalidation_sweeps set pending_at = v_now;
    elsif v_state.pending_at <= v_now - make_interval(secs => p_age_ms::double precision / 1000) then
        delete from public.gateway_invalidations d
         where d.ctid = any (array(
            select r.ctid from (
                (select g.ctid, g.txid from public.gateway_invalidations g
                  where g.txid >= coalesce(pg_snapshot_xmax(v_state.done), '0'::xid8)
                    and g.txid < pg_snapshot_xmax(v_state.pending))
                union all
                (select g.ctid, g.txid from public.gateway_invalidations g
                  where g.txid = any (array(select pg_snapshot_xip(v_state.done))))
            ) r
            where pg_visible_in_snapshot(r.txid, v_state.pending)
            limit p_batch));
        get diagnostics v_gone = row_count;
        if v_gone < p_batch then
            update public.gateway_invalidation_sweeps
               set swept = v_state.pending, done = v_state.pending,
                   pending = pg_current_snapshot(), pending_at = v_now;
        else
            update public.gateway_invalidation_sweeps set swept = v_state.pending;
        end if;
    end if;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_gone;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_gateway_invalidations_read(pg_snapshot, integer, integer) from public;
revoke all on function ruum_gateway_invalidations_sweep(integer, integer) from public;

-- Only the serving role of `ruum-server` calls them. The gateway's role `ruum_gateway` gets
-- nothing: a gateway asks the server. A database without the role (a laptop, a test) skips the
-- grant (as migration 0033).
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_app') then
        execute 'grant execute on function ruum_gateway_invalidations_read(pg_snapshot, integer, integer) to ruum_app';
        execute 'grant execute on function ruum_gateway_invalidations_sweep(integer, integer) to ruum_app';
    end if;
end
$$;
