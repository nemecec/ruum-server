-- The rebuilds of lost app images (card APP-HEAL; backlog T-288; docs/STEP3.md "Lost app
-- images come back (APP-HEAL, run 40)").
--
-- Expand only (design 12.7, decision 42): one new tenant-scoped table with forced row-level
-- security. The previous release does not read or write it.
--
-- `app_image_heals`: one row per rebuild of the image of a release (a live deployment of the
-- release history) whose image is missing from the cluster registry. The platform rebuilds the
-- image from the deployment's stored archive, as the app (no person). The row is the audit
-- record of that rebuild: what started it (`trigger`), the lost digest and the new one, the end
-- and its reason, and the issue that told the owner. It is also the bound: at most one
-- `running` row per deployment (the unique index; a claim with `claimed_until`, so a crashed
-- server's rebuild is taken over later), and a count of the rows of a tenant per window (the
-- caller's bound, counted under the tenant's advisory lock of rebuilds). A `source_gone` row
-- stops every later rebuild of its deployment.

create table app_image_heals (
    tenant_id       uuid not null references tenants (id),
    id              uuid not null,
    app_node_id     uuid not null,
    deployment_id   uuid not null,
    trigger         text not null check (trigger in ('start', 'sweep', 'release', 'command')),
    state           text not null default 'running'
                        check (state in ('running', 'done', 'failed', 'source_gone')),
    old_digest      text not null check (old_digest ~ '^sha256:[0-9a-f]{64}$'),
    new_digest      text check (new_digest ~ '^sha256:[0-9a-f]{64}$'),
    reason          text check (reason ~ '^[a-z][a-z0-9_]{0,62}$'),
    started_at      timestamptz not null default now(),
    ended_at        timestamptz,
    claim_token     uuid not null,
    claimed_until   timestamptz not null,
    issue_node_id   uuid,
    check ((state = 'running') = (ended_at is null)),
    check (state = 'done' or new_digest is null),
    primary key (tenant_id, id),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade,
    foreign key (tenant_id, deployment_id) references app_deployments (tenant_id, id) on delete cascade
);

-- At most one rebuild of a deployment runs.
create unique index app_image_heals_running_idx
    on app_image_heals (tenant_id, deployment_id)
    where state = 'running';

-- The last rebuild of a deployment.
create index app_image_heals_deployment_idx
    on app_image_heals (tenant_id, deployment_id, started_at desc);

-- The rebuilds of a tenant in the window of the bound.
create index app_image_heals_tenant_idx
    on app_image_heals (tenant_id, started_at);

alter table app_image_heals enable row level security;
alter table app_image_heals force row level security;
create policy tenant_isolation on app_image_heals
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
