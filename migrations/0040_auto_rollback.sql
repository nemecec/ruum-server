-- Automatic rollback after a publish on server-side signals (card W-3c; docs/STEP3.md
-- "Deploy, publish, roll back" and card W-3c; decision 0006-17; design 9.6, 19.1).
--
-- Expand only (design 12.7, decision 42): two new tenant-scoped tables with forced row-level
-- security. The previous release does not read or write them.
--
-- 1. `app_gateway_metrics`: cumulative server-side counts that `ruum-gateway` reports for the
--    current live deployment of an app, one row per deployment, gateway process and counting
--    slot (15 minutes from the deployment's first request at that gateway). A resent report
--    keeps the larger value of each field, so it never counts twice. The rollback rule counts
--    visitors: `sources` are distinct people the workspace itself admitted and partner keys
--    (the gateway keeps their keyed hashes in memory only; no visitor identifier is stored),
--    and all other visitors (anonymous, signed-in outsiders of a public app or of a `signed_in`
--    publication) together are one visitor (`anonymous`). The rule reads the largest visitor
--    count of one row, so a person who reaches several gateways counts once. A row of a slot
--    that starts in a watch window takes no report the core receives after the window ends.
--    Browser events (`/.ruum/v1/telemetry`), 4xx client responses and gateway capacity/hold
--    503s never enter this table.
-- 2. `app_rollback_watches`: one watch per forward publish that had a previous live deployment,
--    active for 15 minutes after `published_at`. Tracks runtime crash and unhealthy-check
--    observations, failed tries with a back-off (`attempts`, `next_attempt_at`), the last check
--    (`checked_at`: the watches checked longest ago go first), the claim of one watcher tick
--    (`claimed_until`, so two server replicas never evaluate one watch at once; `claim_token`,
--    so a tick whose claim ran out changes nothing after another tick took the watch), and records
--    the final outcome (`rolled_back`, `migration_blocked`, `rollback_blocked`, `passed`,
--    `superseded`) so each publish is acted on at most once across all server replicas. A resolved watch without its issue gets the issue
--    on a later try (`issue_plan` says what it says, `issue_attempts` and `issue_retry_at` back
--    the tries off).

create table app_gateway_metrics (
    tenant_id       uuid not null references tenants (id),
    app_node_id     uuid not null,
    deployment_id   uuid not null,
    gateway_id      uuid not null,
    slot_at         timestamptz not null,
    requests        bigint not null default 0 check (requests >= 0),
    gateway_5xx     bigint not null default 0 check (gateway_5xx >= 0 and gateway_5xx <= requests),
    upstream_5xx    bigint not null default 0 check (upstream_5xx >= 0 and upstream_5xx <= requests),
    sources         bigint not null default 0 check (sources >= 0 and sources <= requests),
    error_sources   bigint not null default 0 check (error_sources >= 0 and error_sources <= sources),
    anonymous       boolean not null default false,
    anonymous_error boolean not null default false check (anonymous or not anonymous_error),
    updated_at      timestamptz not null default now(),
    primary key (tenant_id, app_node_id, deployment_id, gateway_id, slot_at),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade,
    foreign key (tenant_id, deployment_id) references app_deployments (tenant_id, id) on delete cascade
);

create index app_gateway_metrics_deployment_slot_idx
    on app_gateway_metrics (tenant_id, app_node_id, deployment_id, slot_at);

create index app_gateway_metrics_slot_idx
    on app_gateway_metrics (slot_at);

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
    attempts                integer not null default 0 check (attempts >= 0),
    next_attempt_at         timestamptz,
    checked_at              timestamptz,
    claimed_until           timestamptz,
    claim_token             uuid,
    issue_plan              jsonb,
    issue_attempts          integer not null default 0 check (issue_attempts >= 0),
    issue_retry_at          timestamptz,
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

create index app_rollback_watches_without_issue_idx
    on app_rollback_watches (resolved_at)
    where issue_node_id is null
      and state in ('rolled_back', 'migration_blocked', 'rollback_blocked');

alter table app_rollback_watches enable row level security;
alter table app_rollback_watches force row level security;
create policy tenant_isolation on app_rollback_watches
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
