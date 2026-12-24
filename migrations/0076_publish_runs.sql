-- A publish and a preview that outlive their request and their server (card PUBLISH-2;
-- RELIABILITY-1 and RELIABILITY-3; docs/STEP3.md "A publish ends whole").
--
-- Expand only (design 12.7, decision 42): two nullable columns, indexes and one tenant-scoped table
-- with forced row-level security. The previous release does not read or write either: its inserts
-- leave the column null, and the sweeper only counts a preview without a lease unless the
-- operator says that it may end them (RUUM_APPS_END_OLD_PREVIEWS).
--
-- `app_deployments.run_lease_until`: until when the server that runs the stages of a `pending`
-- or `running` preview says that it still does. The row starts with a lease, and the server
-- renews it every minute; a preview whose lease ran out has no runner any more (a restart), and
-- the preview sweeper fails it.
--
-- `app_release_runs`: one row per publish or rollback that is changing the live side of an app.
-- The release writes it under the app's live switch before it changes anything, and deletes it
-- once everything follows the live manifest again. A server that stops in between leaves the
-- row. The sweeper takes the live switch (so no release of the app runs), puts the role flags,
-- the secret options and the live grants right and deletes the row. The actor is who published:
-- the repair grants only with that person's rights of now. `regrant_live_id`: the version that
-- was live with all its grants when the release began, or null. Only when it still is live does
-- the repair give back grants that a release ended without going live. `migrations`: what the
-- release was about to run on live databases (`[{database_id, name}]`), so a release that was cut
-- off before it went live can say in an issue which of them ran. `targets`: the node of each live
-- binding by its name, of the new version and of the one before
-- (`{"release": {name: id}, "live": {name: id}}`): the repair grants on these nodes only, never on
-- what a path names by then. `owner_id`: who may act for the row, the release (its deployment) or
-- the sweep that took it over last (`taken_at`). The writes of a release check it in their own
-- transaction, so a release that lost the live switch writes nothing after a sweep or the trash.
-- `trash_seq`: the journal entry of the last trash of the app when the release was asked for (0: none).
-- A later one ends the right to write too: after a restore a person publishes again.

--
-- `app_approvals.trash_seq`: the same for the decision of a person: the last trash of the app when the
-- person decided. A later one ends the approval, whatever the clocks of the servers say. Null (a
-- decision that the previous release wrote) counts as 0.

alter table app_deployments add column run_lease_until timestamptz;
alter table app_approvals add column trash_seq bigint;

create table app_release_runs (
    tenant_id      uuid not null references tenants (id),
    deployment_id  uuid not null,          -- the new live deployment; it has a row once it is live
    app_node_id    uuid not null,
    actor_kind     principal_kind not null,
    actor_id       uuid not null,
    actor_obo      uuid,
    regrant_live_id uuid,
    migrations     jsonb not null default '[]',
    targets        jsonb not null default '{}',
    owner_id       uuid not null,
    taken_at       timestamptz,
    trash_seq      bigint not null,
    started_at     timestamptz not null default now(),
    primary key (tenant_id, deployment_id),
    foreign key (tenant_id, app_node_id)
        references apps (tenant_id, node_id) on delete cascade
);

create index app_release_runs_app_idx on app_release_runs (tenant_id, app_node_id);
create index app_release_runs_order_idx
    on app_release_runs ((coalesce(taken_at, started_at)), deployment_id);

alter table app_release_runs enable row level security;
alter table app_release_runs force row level security;
create policy tenant_isolation on app_release_runs
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- When an app last went to the trash: a release and the repair of one ask it before they grant.
create index provider_deliveries_trashed_idx
    on provider_deliveries (tenant_id, node_id, seq) where hook = 'trashed';
