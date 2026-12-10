alter table issues add column error_hours jsonb not null default '{}'::jsonb;

-- Admission uses the receipt hour. Retain at most twenty reservations per app.
create table issue_browser_budget (
    tenant_id uuid not null,
    app_node_id uuid not null,
    hour bigint not null,
    fingerprints text[] not null check (cardinality(fingerprints) between 1 and 20),
    primary key (tenant_id, app_node_id),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade
);

create table issue_seen_users (
    tenant_id uuid not null,
    node_id uuid not null,
    pseudonym text not null,
    primary key (tenant_id, node_id, pseudonym),
    foreign key (tenant_id, node_id) references issues (tenant_id, node_id) on delete cascade
);
create index issues_publish_groups on issues (tenant_id, app_node_id, deployment_id)
    where source = 'monitoring' and deployment_id is not null;

alter table issue_seen_users enable row level security;
alter table issue_seen_users force row level security;
create policy tenant_isolation on issue_seen_users
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
alter table issue_browser_budget enable row level security;
alter table issue_browser_budget force row level security;
create policy tenant_isolation on issue_browser_budget
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- A worker flushes serially. Its latest batch makes an ambiguous commit safe to retry.
create table issue_counter_workers (
    tenant_id uuid not null references tenants (id) on delete cascade,
    writer uuid not null,
    last_batch uuid not null,
    primary key (tenant_id, writer)
);
alter table issue_counter_workers enable row level security;
alter table issue_counter_workers force row level security;
create policy tenant_isolation on issue_counter_workers
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- A provider delivery may retry after creation of its node. Keep the chosen UUIDv7.
create table issue_monitoring_files (
    tenant_id uuid not null,
    app_node_id uuid not null,
    fingerprint text not null check (fingerprint ~ '^[0-9a-f]{32}$'),
    node_id uuid not null,
    primary key (tenant_id, app_node_id, fingerprint),
    unique (tenant_id, node_id),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade
);
alter table issue_monitoring_files enable row level security;
alter table issue_monitoring_files force row level security;
create policy tenant_isolation on issue_monitoring_files
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
