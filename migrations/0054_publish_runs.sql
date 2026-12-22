-- A publish and a preview that outlive their request and their server (card PUBLISH-2;
-- RELIABILITY-1 and RELIABILITY-3; docs/STEP3.md "A publish ends whole").
--
-- Expand only (design 12.7, decision 42): one nullable column and one tenant-scoped table with
-- forced row-level security. The previous release does not read or write either: its inserts
-- leave the column null, and a preview without a lease is judged by its age.
--
-- `app_deployments.run_lease_until`: until when the server that runs the stages of a `pending`
-- or `running` preview says that it still does. It renews the lease every minute; a preview
-- whose lease ran out has no runner any more (a restart), and the preview sweeper fails it.
--
-- `app_release_runs`: one row per publish or rollback that is changing the live side of an app.
-- The release writes it under the app's live switch before it changes anything, and deletes it
-- once everything follows the live manifest again. A server that stops in between leaves the
-- row. The sweeper takes the live switch (so no release of the app runs), puts the role flags,
-- the secret options and the live grants right and deletes the row. The actor is who published:
-- the repair grants only with that person's rights of now.

alter table app_deployments add column run_lease_until timestamptz;

create table app_release_runs (
    tenant_id      uuid not null references tenants (id),
    deployment_id  uuid not null,          -- the new live deployment; it has a row once it is live
    app_node_id    uuid not null,
    actor_kind     principal_kind not null,
    actor_id       uuid not null,
    actor_obo      uuid,
    started_at     timestamptz not null default now(),
    primary key (tenant_id, deployment_id),
    foreign key (tenant_id, app_node_id)
        references apps (tenant_id, node_id) on delete cascade
);

create index app_release_runs_app_idx on app_release_runs (tenant_id, app_node_id);
create index app_release_runs_started_idx on app_release_runs (started_at);

alter table app_release_runs enable row level security;
alter table app_release_runs force row level security;
create policy tenant_isolation on app_release_runs
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
