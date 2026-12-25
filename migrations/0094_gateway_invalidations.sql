-- App gateway cache invalidation feed (card GW-FEED; backlog T-549, T-190, PR1-4, T-209, G1A-1;
-- decision 0006-1; design 12.7).
--
-- Expand only (design 12.7, decision 42): two new tables and three new functions. The previous
-- release reads and writes none of them; a rollback ignores them.
--
-- 1. `gateway_invalidations`: short-lived technical queue of cache invalidation hints written in
--    the same database transaction as each change that affects what `ruum-gateway` caches. Holds
--    only IDs, kinds and host names — never emails, secrets, tokens or event payloads. Rows older
--    than a few minutes are swept in small batches (`ruum_gateway_invalidations_sweep`).
--    Each row records `txid = pg_current_xact_id()` so readers follow committed transactions using
--    `pg_snapshot` (`pg_snapshot_xmin` / `pg_visible_in_snapshot`) and never skip a row whose
--    transaction committed out of identity `seq` order.
-- 2. `gateway_invalidation_state`: single-row watermark recording the highest `txid` deleted by the
--    sweeper so a reader whose cursor is older than swept rows receives `resync: true` without
--    silently missing deleted invalidations.
-- 3. `ruum_gateway_invalidations_head()`, `ruum_gateway_invalidations_after(...)` and
--    `ruum_gateway_invalidations_sweep(...)`: narrow `SECURITY DEFINER` functions that set
--    `ruum.system = 'on'` for their own body only and restore the caller's setting before
--    returning (also on error). `PUBLIC` has no execute privilege; `ruum_app` (the runtime role of
--    `ruum-server`) gets execute, while `ruum_gateway` never accesses these tables or functions
--    (Option A: the gateway polls `ruum-server`'s internal listener).
--
-- No foreign key to `tenants` (as migrations 0045 and 0046): rows live only a few minutes and a
-- foreign key would contend on the tenant row. Row-level security is forced on both tables as on
-- their neighbours (`gateway_visit_entries` in 0046, `authz_schema_version` in 0072).

create table gateway_invalidations (
    seq        bigint generated always as identity primary key,
    txid       xid8 not null default pg_current_xact_id(),
    created_at timestamptz not null default clock_timestamp(),
    kind       smallint not null check (kind between 1 and 32),
    tenant_id  uuid not null,
    app_id     uuid,
    target_id  uuid,
    host       text check (host is null or char_length(host) between 1 and 255)
);

create index gateway_invalidations_txid_seq_idx on gateway_invalidations (txid, seq);
create index gateway_invalidations_created_idx on gateway_invalidations (created_at, seq);

alter table gateway_invalidations enable row level security;
alter table gateway_invalidations force row level security;
create policy tenant_isolation on gateway_invalidations
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

create table gateway_invalidation_state (
    one_row           boolean primary key default true check (one_row),
    swept_through_xid xid8 not null,
    swept_at          timestamptz not null default clock_timestamp()
);

alter table gateway_invalidation_state enable row level security;
alter table gateway_invalidation_state force row level security;
create policy system_only on gateway_invalidation_state
    using (ruum_is_system())
    with check (ruum_is_system());

-- Returns the current MVCC snapshot, the sweep watermark (if any), and the database clock.
-- Call inside a REPEATABLE READ READ ONLY transaction together with
-- `ruum_gateway_invalidations_after` so both observe the exact same snapshot.
create function ruum_gateway_invalidations_head()
returns table (snap text, swept_xid text, db_now timestamptz)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before text := current_setting('ruum.system', true);
    v_swept  xid8;
begin
    perform set_config('ruum.system', 'on', true);
    select s.swept_through_xid into v_swept
      from public.gateway_invalidation_state s
     where s.one_row;
    snap := pg_current_snapshot()::text;
    swept_xid := v_swept::text;
    db_now := clock_timestamp();
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return next;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Returns up to `p_limit` (bounded to 1..=513, i.e. 512 + 1 lookahead) invalidations committed
-- since `p_after_snap`, ordered by `(txid, seq)`. When paginating mid-transaction, `p_partial_xid`
-- and `p_partial_seq` skip rows of that transaction with `seq <= p_partial_seq` while still
-- returning any earlier transaction that committed after `p_after_snap`.
create function ruum_gateway_invalidations_after(
    p_after_snap  text,
    p_partial_xid text default null,
    p_partial_seq bigint default null,
    p_limit       integer default 512
)
returns table (
    seq        bigint,
    txid       text,
    created_at timestamptz,
    kind       smallint,
    tenant_id  uuid,
    app_id     uuid,
    target_id  uuid,
    host       text
)
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before      text := current_setting('ruum.system', true);
    v_snap        pg_snapshot;
    v_xmin        xid8;
    v_partial_xid xid8;
    v_limit       integer;
begin
    if p_after_snap is null
       or char_length(p_after_snap) not between 3 and 16384
       or p_limit is null
       or p_limit not between 1 and 513
       or ((p_partial_xid is null) <> (p_partial_seq is null))
       or (p_partial_seq is not null and p_partial_seq < 1) then
        raise exception 'ruum_gateway_invalidations_after: bad input' using errcode = '22023';
    end if;
    v_snap := p_after_snap::pg_snapshot;
    v_xmin := pg_snapshot_xmin(v_snap);
    if p_partial_xid is not null then
        v_partial_xid := p_partial_xid::xid8;
    end if;
    v_limit := least(greatest(p_limit, 1), 513);
    perform set_config('ruum.system', 'on', true);
    return query
        select g.seq,
               g.txid::text,
               g.created_at,
               g.kind,
               g.tenant_id,
               g.app_id,
               g.target_id,
               g.host
          from public.gateway_invalidations g
         where g.txid >= v_xmin
           and not pg_visible_in_snapshot(g.txid, v_snap)
           and (v_partial_xid is null or g.txid <> v_partial_xid or g.seq > p_partial_seq)
         order by g.txid, g.seq
         limit v_limit;
    perform set_config('ruum.system', coalesce(v_before, ''), true);
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

-- Sweeps at most `p_batch` (bounded to 1..=5000) settled rows older than `p_cutoff` and advances
-- the sweep watermark. Returns the number of deleted rows (0 if another replica holds the sweep
-- lock or nothing is old enough).
create function ruum_gateway_invalidations_sweep(
    p_cutoff timestamptz,
    p_batch  integer default 500
)
returns bigint
language plpgsql
volatile
security definer
set search_path = pg_catalog, pg_temp
as $$
declare
    v_before   text := current_setting('ruum.system', true);
    v_batch    integer;
    v_deleted  bigint := 0;
    v_max_txid xid8;
begin
    if p_cutoff is null or p_batch is null or p_batch not between 1 and 5000 then
        raise exception 'ruum_gateway_invalidations_sweep: bad input' using errcode = '22023';
    end if;
    -- At most one sweeper across replicas at a time (lock family 7262402, distinct from 7262401).
    if not pg_try_advisory_xact_lock(7262402, 1) then
        return 0;
    end if;
    v_batch := least(greatest(p_batch, 1), 5000);
    perform set_config('ruum.system', 'on', true);
    with victim as (
        select g.seq
          from public.gateway_invalidations g
         where g.created_at < p_cutoff
           and g.txid < pg_snapshot_xmin(pg_current_snapshot())
         order by g.created_at, g.seq
         limit v_batch
    ),
    deleted as (
        delete from public.gateway_invalidations g
         using victim v
         where g.seq = v.seq
         returning g.txid
    )
    select count(*), (select d.txid from deleted d order by d.txid desc limit 1)
      into v_deleted, v_max_txid
      from deleted;

    if v_max_txid is not null then
        insert into public.gateway_invalidation_state (one_row, swept_through_xid, swept_at)
        values (true, v_max_txid, clock_timestamp())
        on conflict (one_row) do update
        set swept_through_xid = case
                when excluded.swept_through_xid > public.gateway_invalidation_state.swept_through_xid
                then excluded.swept_through_xid
                else public.gateway_invalidation_state.swept_through_xid
            end,
            swept_at = clock_timestamp();
    end if;

    perform set_config('ruum.system', coalesce(v_before, ''), true);
    return v_deleted;
exception when others then
    perform set_config('ruum.system', coalesce(v_before, ''), true);
    raise;
end
$$;

revoke all on function ruum_gateway_invalidations_head() from public;
revoke all on function ruum_gateway_invalidations_after(text, text, bigint, integer) from public;
revoke all on function ruum_gateway_invalidations_sweep(timestamptz, integer) from public;

-- Only `ruum_app` (the serving role of `ruum-server`) gets execute; `ruum_gateway` never touches
-- these tables or functions (Option A, decision 0006-1). In the dev stack and tests the server
-- connects as the owner.
do $$
begin
    if exists (select 1 from pg_roles where rolname = 'ruum_app') then
        execute 'grant execute on function ruum_gateway_invalidations_head() to ruum_app';
        execute 'grant execute on function ruum_gateway_invalidations_after(text, text, bigint, integer) to ruum_app';
        execute 'grant execute on function ruum_gateway_invalidations_sweep(timestamptz, integer) to ruum_app';
    end if;
end
$$;
