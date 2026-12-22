-- Metering of apps (card I-8; design 21.2, 21.5; docs/STEP3.md "Costs and metering"; decision
-- 0006-18).
--
-- Expand only (design 12.7, decision 42): seven new tenant-scoped tables with forced row-level
-- security. The previous release does not read or write them; a rollback ignores them.
--
-- Nobody writes here per request. Each server process adds its meters up in memory and writes
-- them every few minutes, so an app costs one row per meter, payer and hour.
--
-- 1. `app_usage_hours`: the counters, one row per app, meter, payer and hour (UTC). `charged` is
--    who pays: the `app` (then `actor_id` and `on_behalf_of` are the nil UUID), or the deployer:
--    a `user`, or an `agent` with the user it acts for (nil when it has none). The check has no
--    value for a visitor: visitors are never recorded in meters (21.5).
-- 2. `app_usage_events`: the costly, countable actions one by one (21.2 "each event recorded":
--    builds, checks, migrations, certificates), so a cost traces back to one action. Their
--    quantities are in `app_usage_hours` too.
-- 3. `app_usage_batches`: the batches that were added, so a batch that is sent again (its answer
--    was lost) adds nothing. The server deletes rows after 7 days and sends no batch for longer
--    than 5.
-- 4. `app_storage_days`: the daily snapshot of the app storage of a space (images, static files,
--    kept archives). Per space: static objects are shared by content between its apps. A row
--    without `measured_at` is claimed by a server process that measures; only the holder of
--    `claim` writes the result.
-- 5. `app_usage_suspensions`: the apps that a hard cap suspended (`over_limit`), so exactly those
--    apps serve again when the space is below its cap.
-- 6. `app_usage_slots`: per counting slot of a gateway (card W-3c) and hour of the report the
--    highest request count that is in `app_usage_hours`, so a report that comes again, or late,
--    adds only what is new. The server deletes rows after 2 days.
-- 7. `app_usage_runs`: per run of an instance the seconds that are in `app_usage_hours`, so a run
--    counts while it goes on and each second once. The server deletes rows 30 days after the
--    last record of the run.
--
-- No foreign keys: the counters of a purged app stay (the ledger of 21.3), and one missing row
-- never stops a batch.

create table app_usage_hours (
    tenant_id     uuid not null,
    hour          timestamptz not null,
    app_node_id   uuid not null,
    meter         text not null check (meter ~ '^[a-z][a-z_]{0,62}$'),
    charged       text not null check (charged in ('app', 'user', 'agent')),
    actor_id      uuid not null,
    on_behalf_of  uuid not null,
    quantity      bigint not null check (quantity >= 0),
    updated_at    timestamptz not null default now(),
    primary key (tenant_id, hour, app_node_id, meter, charged, actor_id, on_behalf_of),
    check ((charged = 'app') = (actor_id = '00000000-0000-0000-0000-000000000000')),
    check (charged <> 'app' or on_behalf_of = '00000000-0000-0000-0000-000000000000')
);
-- The month totals of every space (the check of the hard caps).
create index app_usage_hours_hour_idx on app_usage_hours (hour);

create table app_usage_events (
    tenant_id     uuid not null,
    id            uuid not null,
    app_node_id   uuid not null,
    deployment_id uuid,
    meter         text not null check (meter ~ '^[a-z][a-z_]{0,62}$'),
    charged       text not null check (charged in ('app', 'user', 'agent')),
    actor_id      uuid not null,
    on_behalf_of  uuid not null,
    quantity      bigint not null check (quantity >= 0),
    at            timestamptz not null,
    primary key (tenant_id, id),
    check ((charged = 'app') = (actor_id = '00000000-0000-0000-0000-000000000000')),
    check (charged <> 'app' or on_behalf_of = '00000000-0000-0000-0000-000000000000')
);
create index app_usage_events_app_idx on app_usage_events (tenant_id, app_node_id, at desc);

create table app_usage_batches (
    tenant_id     uuid not null,
    id            uuid not null,
    applied_at    timestamptz not null default now(),
    primary key (tenant_id, id)
);
create index app_usage_batches_applied_idx on app_usage_batches (applied_at);

create table app_storage_days (
    tenant_id     uuid not null,
    day           date not null,
    claim         uuid not null,
    claimed_at    timestamptz not null default now(),
    measured_at   timestamptz,
    bytes         bigint not null default 0 check (bytes >= 0),
    primary key (tenant_id, day)
);

create table app_usage_suspensions (
    tenant_id     uuid not null,
    app_node_id   uuid not null,
    since         timestamptz not null default now(),
    primary key (tenant_id, app_node_id)
);

create table app_usage_slots (
    tenant_id     uuid not null,
    deployment_id uuid not null,
    gateway_id    uuid not null,
    slot_at       timestamptz not null,
    hour          timestamptz not null,
    requests      bigint not null check (requests >= 0),
    primary key (tenant_id, deployment_id, gateway_id, slot_at, hour)
);
create index app_usage_slots_slot_idx on app_usage_slots (slot_at);

create table app_usage_runs (
    tenant_id     uuid not null,
    instance_id   uuid not null,
    run_started   timestamptz not null,
    seconds       bigint not null check (seconds >= 0),
    last_at       timestamptz not null,
    primary key (tenant_id, instance_id, run_started)
);
create index app_usage_runs_last_idx on app_usage_runs (last_at);

do $$
declare t text;
begin
    foreach t in array array['app_usage_hours', 'app_usage_events', 'app_usage_batches',
                             'app_storage_days', 'app_usage_suspensions', 'app_usage_slots', 'app_usage_runs'] loop
        execute format('alter table %I enable row level security', t);
        execute format('alter table %I force row level security', t);
        execute format('create policy tenant_isolation on %I '
            'using (tenant_id = ruum_current_tenant() or ruum_is_system()) '
            'with check (tenant_id = ruum_current_tenant() or ruum_is_system())', t);
    end loop;
end
$$;
