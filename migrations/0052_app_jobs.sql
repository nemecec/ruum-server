-- The scheduled jobs of apps (card R-5; docs/DESIGN.md section 9.11, decision 21): one row per
-- job of an app that was due at least once. The row is the lease that all replicas of the runtime
-- API share: a due time is claimed by one transaction that locks the row, so it starts one run,
-- and a run that is still going keeps the next one out.
--
-- - `last_slot`: the newest due time that was handled (started, skipped or missed). It only grows.
-- - `schedule`: the schedule `last_slot` belongs to (a new schedule counts from its release).
-- - `run_id`, `run_slot`, `run_deployment`, `lease_until`: the claimed run. The claim lasts until
--   `lease_until`, by the database clock.
-- - `started_at`: when the run was allowed to call the app. A claim without it that ran out (its
--   replica stopped before the call) may be claimed again for the same due time. A started run is
--   never started again: when its lease runs out, it counts as lost.
--
-- The row holds no result: runs are records in the app's logs. The rows go with the app.
--
-- Expand only (design 12.7, decision 42): a new table; the previous release does not read it.

create table app_jobs (
    tenant_id           uuid not null references tenants (id),
    app_node_id         uuid not null,
    job                 text not null check (job ~ '^[a-z][a-z0-9_]{0,31}$'),
    schedule            text not null check (length(schedule) between 9 and 500),
    last_slot           timestamptz not null,
    run_id              uuid,
    run_slot            timestamptz,
    run_deployment      uuid,
    started_at          timestamptz,
    lease_until         timestamptz,
    updated_at          timestamptz not null default now(),
    primary key (tenant_id, app_node_id, job),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade,
    check ((run_id is null) = (run_slot is null)),
    check ((run_id is null) = (run_deployment is null)),
    check ((run_id is null) = (lease_until is null)),
    check (started_at is null or run_id is not null)
);

-- The runs of a tenant that go on (the bound of runs per tenant).
create index app_jobs_running_idx on app_jobs (tenant_id, lease_until) where run_id is not null;

alter table app_jobs enable row level security;
alter table app_jobs force row level security;
create policy tenant_isolation on app_jobs
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
