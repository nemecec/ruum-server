-- The workspace limits on running sandboxes and builds (card LIM-1; decision of the person of
-- 2026-12-05, item 2, which replaces the per-app preview cap of backlog T-129).
--
-- - `sandbox_slots.active_until`: until when the slot's instance counts as running for the
--   workspace limit. The sandbox directory sets it when it admits a start or a wake (under the
--   workspace's lock, after it counted the other slots of the workspace), moves it on while
--   requests reach the instance, and clears it when it sees the instance scaled to zero,
--   stopped or ended. An instance that scaled to zero without anyone seeing it stops counting
--   when the time runs out (the idle time of the instance plus a margin).
-- - `build_slots`: one row per deployment whose build (or start check) runs or holds a slot. A
--   row counts while its lease runs; the holder renews it while the work goes on. A replica
--   that crashed leaves a row that stops counting when its lease runs out.
-- - `tenants.max_sandboxes` and `tenants.max_builds`: a workspace's own limit; `null` takes the
--   server's setting (`RUUM_WORKSPACE_MAX_SANDBOXES`, `RUUM_WORKSPACE_MAX_BUILDS`). Operators set
--   them by SQL; no API changes them yet.
--
-- Expand only (design 12.7, decision 42): new nullable columns and a new table. The previous
-- release does not read or write them: during a rolling deploy its replicas start instances and
-- builds without the limit, and its slot writes leave `active_until` as it was. If the release
-- rolls back, the columns and the table are ignored.

alter table sandbox_slots add column active_until timestamptz;

alter table tenants
    add column max_sandboxes integer check (max_sandboxes is null or max_sandboxes between 1 and 10000),
    add column max_builds integer check (max_builds is null or max_builds between 1 and 1000);

-- The two partial indexes of the admission count (`sandbox_slots_active_idx`,
-- `sandbox_slots_lease_idx`) are built in migrations 0028 and 0029 with `CONCURRENTLY`, one
-- statement each outside a transaction, so the previous release's slot writes never wait for an
-- index build (Kimi review of LIM-1, run 24, finding 3). Until they exist, the count reads the
-- tenant's slots by the primary key; the result is the same.

create table build_slots (
    tenant_id       uuid not null references tenants (id),
    deployment_id   uuid not null,
    lease_token     uuid not null,
    lease_until     timestamptz not null,
    created_at      timestamptz not null default now(),
    primary key (tenant_id, deployment_id),
    foreign key (tenant_id, deployment_id)
        references app_deployments (tenant_id, id) on delete cascade
);

alter table build_slots enable row level security;
alter table build_slots force row level security;
create policy tenant_isolation on build_slots
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
