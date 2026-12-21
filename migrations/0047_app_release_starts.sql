-- The start before a release, as a stored record (card RT-SEC, backlog T-307; card PREV-START).
--
-- A publish or a rollback of a node22 app without bindings starts the image once as the live
-- environment of the new live deployment before it switches. That deployment has no row until
-- the release writes it, so the server's run token source (`ServingRunTokens`) needs another
-- proof that a release is in progress. Before this migration the proof was only the age of the
-- deployment's UUIDv7 (10 minutes). Now the release writes one row here before that start and
-- deletes it once the start ends (passed or not); the run token source gives a token to such a
-- start only while its row exists and has not expired.
--
-- Expand only (design 12.7, decision 42): one new table. The previous release reads and writes
-- none of it; a rollback ignores it. A row of a server process that stopped in the middle of a
-- release expires at `expires_at` (at most 10 minutes after the start, a bound the code sets) and
-- the next release of the tenant deletes it.

create table app_release_starts (
    tenant_id      uuid not null references tenants (id),
    deployment_id  uuid not null,
    app_node_id    uuid not null,
    created_at     timestamptz not null default now(),
    expires_at     timestamptz not null,
    primary key (tenant_id, deployment_id),
    foreign key (tenant_id, app_node_id)
        references apps (tenant_id, node_id) on delete cascade
);

create index app_release_starts_expiry_idx on app_release_starts (tenant_id, expires_at);

alter table app_release_starts enable row level security;
alter table app_release_starts force row level security;
create policy tenant_isolation on app_release_starts
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
