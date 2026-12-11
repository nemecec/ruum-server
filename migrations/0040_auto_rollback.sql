-- Automatic rollback after a publish on server-side signals (card W-3c; docs/STEP3.md
-- "Deploy, publish, roll back" and card W-3c; decision 0006-17; design 9.6, 19.1).
--
-- Expand only (design 12.7, decision 42): two new tenant-scoped tables with forced row-level
-- security. The previous release does not read or write them.
--
-- 1. `app_gateway_metrics`: per-minute server-side HTTP request and 5xx counters reported by
--    `ruum-gateway` for live deployments only. Browser events (`/.ruum/v1/telemetry`), 4xx
--    client responses and gateway capacity/hold 503s never enter this table.
-- 2. `app_rollback_watches`: one watch per forward publish that had a previous live deployment,
--    active for 15 minutes after `published_at`. Tracks runtime crash and unhealthy-check
--    observations and records the final outcome (`rolled_back`, `migration_blocked`,
--    `rollback_blocked`, `passed`, `superseded`) so each publish is acted on at most once across
--    all server replicas.

create table app_gateway_metrics (
    tenant_id       uuid not null references tenants (id),
    app_node_id     uuid not null,
    deployment_id   uuid not null,
    bucket_at       timestamptz not null,
    requests        bigint not null default 0 check (requests >= 0),
    errors_5xx      bigint not null default 0 check (errors_5xx >= 0 and errors_5xx <= requests),
    gateway_5xx     bigint not null default 0 check (gateway_5xx >= 0),
    upstream_5xx    bigint not null default 0 check (upstream_5xx >= 0),
    check (gateway_5xx + upstream_5xx = errors_5xx),
    primary key (tenant_id, app_node_id, deployment_id, bucket_at),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade,
    foreign key (tenant_id, deployment_id) references app_deployments (tenant_id, id) on delete cascade
);

create index app_gateway_metrics_app_bucket_idx
    on app_gateway_metrics (tenant_id, app_node_id, bucket_at);

create index app_gateway_metrics_bucket_idx
    on app_gateway_metrics (bucket_at);

alter table app_gateway_metrics enable row level security;
alter table app_gateway_metrics force row level security;
create policy tenant_isolation on app_gateway_metrics
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

create table app_rollback_watches (
    tenant_id               uuid not null references tenants (id),
    app_node_id             uuid not null,
    deployment_id           uuid not null,
    previous_deployment_id  uuid not null,
    published_at            timestamptz not null,
    watch_until             timestamptz not null,
    migrations_applied      integer not null default 0 check (migrations_applied >= 0),
    state                   text not null default 'watching'
                                check (state in (
                                    'watching',
                                    'rolled_back',
                                    'migration_blocked',
                                    'rollback_blocked',
                                    'passed',
                                    'superseded'
                                )),
    crash_count             integer not null default 0 check (crash_count >= 0),
    unhealthy_count         integer not null default 0 check (unhealthy_count >= 0),
    last_crashed_instance   uuid,
    resolved_at             timestamptz,
    reason                  text,
    issue_node_id           uuid,
    rolled_back_to_id       uuid,
    created_at              timestamptz not null default now(),
    check (watch_until >= published_at),
    primary key (tenant_id, deployment_id),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade,
    foreign key (tenant_id, deployment_id) references app_deployments (tenant_id, id) on delete cascade,
    foreign key (tenant_id, previous_deployment_id) references app_deployments (tenant_id, id) on delete cascade
);

create index app_rollback_watches_active_idx
    on app_rollback_watches (watch_until)
    where state = 'watching';

create index app_rollback_watches_app_idx
    on app_rollback_watches (tenant_id, app_node_id, published_at desc);

alter table app_rollback_watches enable row level security;
alter table app_rollback_watches force row level security;
create policy tenant_isolation on app_rollback_watches
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
