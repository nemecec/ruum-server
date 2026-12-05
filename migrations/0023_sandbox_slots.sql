-- The shared instance slot of a sandbox deployment (card I6-15; backlog I6-15 and I613-12).
--
-- Each server replica's sandbox directory kept its own map of deployment to instance, so a
-- visit to another replica started a second instance of the same deployment (found on staging
-- on 2026-12-05: one app with two live pods, which never scaled to zero). One row per
-- `(tenant, deployment, environment)` now names the one instance across all replicas:
--
-- - `instance_id`: the instance that serves. A replica that finds it stopped or gone may
--   replace it, and only that one (a compare and set on the old ID).
-- - `pending_id`, `lease_token`, `lease_until`: a start in progress. The replica that claims
--   the slot writes the instance ID it will start with first, then starts; only the holder of
--   the token ends the start. When the lease runs out (the replica crashed, or its start
--   was cancelled), no start owns it any more: another replica stops whatever the runtime
--   made of `pending_id` and claims the slot. The database clock decides every lease.
-- - `secrets_rev`: the app's secret revision read before the instance's spec was made (card
--   W-4), so every replica's sweep stops the instance after a secret change, also a replica
--   that did not start it.
-- - `retired_ids`: the instances and pending starts that claims replaced, newest last (at most
--   16). The sweep stops such an instance when the runtime still lists it live: a start that
--   stalled past its lease went on after the takeover, and its replica then crashed (Kimi
--   re-check of I6-15). An instance the slot never named (one of the previous release during a
--   rolling deploy) is never stopped by it.
--
-- At most one of `instance_id` and `pending_id` is set.
--
-- Expand only (design 12.7, decision 42): a new table. The previous release does not read it,
-- so during a rolling deploy its replicas still keep their own maps (the bug this fixes) until
-- they are replaced. If the release rolls back, the table is ignored.

create table sandbox_slots (
    tenant_id           uuid not null references tenants (id),
    deployment_id       uuid not null,
    environment         app_environment not null,
    instance_id         uuid,
    pending_id          uuid,
    lease_token         uuid,
    lease_until         timestamptz,
    secrets_rev         bigint check (secrets_rev is null or secrets_rev >= 0),
    retired_ids         uuid[] not null default '{}' check (cardinality(retired_ids) <= 16),
    updated_at          timestamptz not null default now(),
    primary key (tenant_id, deployment_id, environment),
    foreign key (tenant_id, deployment_id)
        references app_deployments (tenant_id, id) on delete cascade,
    check (instance_id is null or pending_id is null),
    check ((pending_id is null) = (lease_token is null))
);

alter table sandbox_slots enable row level security;
alter table sandbox_slots force row level security;
create policy tenant_isolation on sandbox_slots
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
