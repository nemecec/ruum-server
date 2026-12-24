-- App version lifecycle, sweep leases and durable purge tombstones (card IMAGE-LIFE;
-- decision 0011-2; backlogs T-304, W2S-4 of 2026-11-13, T-303, T-311, T-301).
--
-- Expand only (design 12.7, decision 42): new nullable columns on `app_deployments`,
-- `app_approvals` and `app_image_heals`, two new tables and two triggers. The previous release does
-- not read or write the columns; its inserts leave them null, and a rollback to it ignores them.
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
--    The next migration puts the releases that are there already in order. It is a file of its own,
--    so that the locks on `app_deployments` that this one takes end at once.
--
-- 6. `app_approvals.kept_until`:
--    Until when a request keeps the version it names, written with the database's clock. The sweep
--    also uses that clock, and `expires_at` comes from the clock of a server, which may be behind.
--    Null in the rows of the previous release: `expires_at` alone counts then.
--
-- 7. `app_image_heals.moved_to`:
--    The image that the releases got. It connects the two images: releases that name one or the other
--    are one version. `new_digest` comes later, at the end of the rebuild, and never when the server
--    stops before it. So the trigger `ruum_image_moved` writes this one with the move, also when a
--    server of the previous release moves a release. The next migration fills it for older rebuilds.

alter table app_deployments add column artifacts_reclaimed_at timestamptz;
alter table app_deployments add column image_delete_failed_at timestamptz;
alter table app_approvals add column kept_until timestamptz;
alter table app_image_heals add column moved_to text check (moved_to ~ '^sha256:[0-9a-f]{64}$');

create function ruum_image_moved() returns trigger
language plpgsql as $$
begin
    update app_image_heals set moved_to = new.image_digest
        where tenant_id = new.tenant_id and deployment_id = new.id
        and state = 'running' and old_digest = old.image_digest;
    return null;
end
$$;

create trigger app_deployments_image_moved
    after update of image_digest on app_deployments
    for each row when (old.version_id is not null and old.image_digest <> new.image_digest)
    execute function ruum_image_moved();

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
