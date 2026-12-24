-- App version lifecycle, sweep leases and durable purge tombstones (card IMAGE-LIFE;
-- decision 0011-2; backlogs T-304, W2S-4 of 2026-11-13, T-303, T-311, T-301).
--
-- Expand only (design 12.7, decision 42): two new nullable columns on `app_deployments` and
-- two new tables. The previous release does not read or write them; its inserts leave the new
-- columns null, and a rollback to the previous release ignores them.
--
-- 1. `app_deployments.artifacts_reclaimed_at`:
--    Set BEFORE the sweep deletes an old release's registry image or static site index/files.
--    A rollback to a deployment with this column set refuses immediately before changing
--    anything (`409 conflict`, reason `version_reclaimed`), and `image_heal` never rebuilds it.
--    Because the column is committed before any delete, a crash in the middle of a sweep never
--    leaves a version that looks usable while its image or files are gone.
--
-- 2. `app_deployments.image_delete_failed_at`:
--    Set when a sweep's manifest delete for this deployment's image failed (backlog T-311).
--    Later sweeps try never-failed candidates first, so a new deletable image is tried in one
--    run instead of waiting behind permanently refused digests.
--
-- 3. `app_sweep_leases`:
--    Platform-wide lease so two server replicas never run the periodic image sweep or static
--    site garbage collection twice (backlog T-303). One row per sweep kind (`image_gc`,
--    `static_gc`), with `claimed_until` (crash takeover) and `next_run_at` (cooldown between
--    completed runs). Platform-wide (no `tenant_id`, as `authz_schema_version`); system-only
--    row-level security.
--
-- 4. `app_image_purge_tombstones`:
--    Durable evidence that an app was purged (backlog T-301, the erasure half). Written in
--    `remove_app` when an app that may have images is purged, so the periodic image sweep can
--    distinguish a late push to a purged app's repository from a wrong or restored database.
--    The sweep deletes it once no build of the app can push any more and the repository is
--    empty. Tenant-scoped with forced row-level security.
--
-- 5. The trigger `ruum_release_comes_last`:
--    Which versions are the last 10 follows `created_at` of the releases, and each server writes it
--    from its own clock. A release always comes after the newest one of its app that is there. In
--    the database, so that it holds for a server of the previous release too, whose rows are there
--    when the deletion is turned on later. The releases of one app take turns (the app's row).
--    The releases that are there already get the same order from the journal, which has one number
--    after the other: only a release whose time is not after the one before it changes.

alter table app_deployments add column artifacts_reclaimed_at timestamptz;
alter table app_deployments add column image_delete_failed_at timestamptz;

create table app_sweep_leases (
    kind            text primary key check (kind in ('image_gc', 'static_gc')),
    holder          uuid not null,
    claimed_until   timestamptz not null,
    next_run_at     timestamptz not null,
    updated_at      timestamptz not null default now()
);

alter table app_sweep_leases enable row level security;
alter table app_sweep_leases force row level security;
create policy system_only on app_sweep_leases
    using (ruum_is_system())
    with check (ruum_is_system());

create table app_image_purge_tombstones (
    tenant_id       uuid not null references tenants (id) on delete cascade,
    app_node_id     uuid not null,
    purged_at       timestamptz not null default now(),
    primary key (tenant_id, app_node_id)
);

alter table app_image_purge_tombstones enable row level security;
alter table app_image_purge_tombstones force row level security;
create policy tenant_isolation on app_image_purge_tombstones
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

create function ruum_release_comes_last() returns trigger
language plpgsql as $$
declare
    newest timestamptz;
begin
    select max(d.created_at) into newest from app_deployments d
        where d.tenant_id = new.tenant_id and d.app_node_id = new.app_node_id
        and d.environment = 'live' and d.version_id is not null;
    if newest >= new.created_at then
        new.created_at := newest + interval '1 microsecond';
        new.published_at := new.created_at;
    end if;
    return new;
end
$$;

create trigger app_deployments_release_comes_last
    before insert on app_deployments
    for each row when (new.environment = 'live' and new.version_id is not null)
    execute function ruum_release_comes_last();

-- Two servers must not insert between the order of the old releases and the trigger's first row: the
-- trigger above holds the table until this migration ends.
-- `app_deployments` and `journal` force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

-- order of the old releases: begin
with releases as (
    select d.tenant_id, d.app_node_id, d.id, d.created_at, j.seq
    from app_deployments d
    join lateral (
        select min(e.seq) as seq from journal e
        where e.tenant_id = d.tenant_id and e.node_id = d.app_node_id
        and e.type = 'app.deployed' and e.data->>'deployment_id' = d.id::text
        and e.data->>'environment' = 'live'
    ) j on j.seq is not null
    where d.environment = 'live' and d.version_id is not null
), placed as (
    select *, row_number() over (partition by tenant_id, app_node_id order by seq)
        * interval '1 microsecond' as place
    from releases
), ordered as (
    -- Each release at its own time, or 1 microsecond after the (new) time of the one before it:
    -- t(i) = max(created_at(i), t(i-1) + 1), which is the running maximum of created_at(k) - k, plus i.
    select *, place + max(created_at - place) over (
        partition by tenant_id, app_node_id order by seq
        rows between unbounded preceding and current row) as went_live
    from placed
)
update app_deployments d
set created_at = o.went_live, published_at = o.went_live
from ordered o
where d.tenant_id = o.tenant_id and d.id = o.id and o.went_live <> o.created_at;
-- order of the old releases: end

select set_config('ruum.system', '', true);
