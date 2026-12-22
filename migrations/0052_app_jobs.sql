-- The scheduled jobs of apps (card R-5; docs/DESIGN.md section 9.11, decision 21).
--
-- `app_jobs`: one row per job of a live deployment. It is the queue of due times and the lease that
-- all replicas share: a due time is claimed by one transaction that locks the row, so it starts
-- one run, and a run that is still going keeps the next one out. The database clock decides.
--
-- - `deployment_id`, `schedule`: the live deployment the row was made from, and its schedule. The
--   scheduler makes the rows of a new live deployment when it finds it.
-- - `next_due`: the oldest due time that nobody handled; null when the live deployment no longer
--   has the job (the row stays until its run ends).
-- - `run_id`, `run_slot`, `run_deployment`, `lease_until`: the claimed run, until `lease_until`.
-- - `started_at`: when the run was allowed to call the app. A claim without it that ran out goes
--   back into the queue. A started run never starts again: when its lease runs out, it is lost.
--
-- `app_job_records`: the outcomes of due times on their way to the app's logs, written in the
-- transaction that ends the due time and deleted when the log record is written.
--
-- The rows go with the app.
--
-- Expand only (design 12.7, decision 42): new tables; the previous release does not read them.

create table app_jobs (
    tenant_id           uuid not null references tenants (id),
    app_node_id         uuid not null,
    job                 text not null check (job ~ '^[a-z][a-z0-9_]{0,31}$'),
    deployment_id       uuid not null,
    -- `ruum_core::apps::jobs::MAX_SCHEDULE_CHARS`.
    schedule            text not null check (length(schedule) between 9 and 200),
    next_due            timestamptz,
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
    check (started_at is null or run_id is not null),
    check (next_due is not null or run_id is not null)
);

-- The queue: walked tenant by tenant, and each tenant's oldest due times first.
create index app_jobs_due_idx on app_jobs (tenant_id, next_due)
    where next_due is not null and run_id is null;
-- The due times to skip: jobs with a run.
create index app_jobs_busy_idx on app_jobs (next_due)
    where next_due is not null and run_id is not null;
-- The runs that go on: their count per tenant, and the ones that ran out.
create index app_jobs_running_idx on app_jobs (tenant_id, lease_until) where run_id is not null;
create index app_jobs_lease_idx on app_jobs (lease_until) where run_id is not null;

create table app_job_records (
    tenant_id           uuid not null references tenants (id),
    id                  uuid not null,
    app_node_id         uuid not null,
    deployment_id       uuid not null,
    job                 text not null check (job ~ '^[a-z][a-z0-9_]{0,31}$'),
    run_id              uuid,
    due                 timestamptz not null,
    outcome             text not null check (outcome ~ '^[a-z_]{1,32}$'),
    reason              text check (reason ~ '^[a-z_]{1,32}$'),
    status              integer check (status between 0 and 65535),
    duration_ms         bigint check (duration_ms >= 0),
    created_at          timestamptz not null default clock_timestamp(),
    next_try            timestamptz not null default clock_timestamp(),
    tries               integer not null default 0,
    primary key (tenant_id, id),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade
);
create index app_job_records_next_idx on app_job_records (tenant_id, next_try);
create index app_job_records_created_idx on app_job_records (created_at);
create index app_job_records_app_idx on app_job_records (tenant_id, app_node_id);

alter table app_jobs enable row level security;
alter table app_jobs force row level security;
create policy tenant_isolation on app_jobs
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
alter table app_job_records enable row level security;
alter table app_job_records force row level security;
create policy tenant_isolation on app_job_records
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
