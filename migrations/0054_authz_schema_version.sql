-- The number of the newest permission schema that a server wrote to SpiceDB (card OPS-9,
-- RELIABILITY-5; design 12.7).
--
-- Every start of ruum-server writes the schema that is compiled into it, and a write replaces the
-- whole schema. So a pod of the previous release that started during a rollout, or a rollback,
-- wrote the older schema over the newer one: SpiceDB refused it (the pod did not start), or
-- dropped the new relations. Now a start reads this row first and leaves a newer schema alone
-- (`crates/ruum-core/src/authz/schema_version.rs`).
--
-- One row for the platform: SpiceDB has one schema for all tenants, so the table has no
-- `tenant_id` (as `oauth_clients`); only system code reads or writes it.
--
-- Expand only (design 12.7, decision 42): a new table. The previous release does not read it and
-- still writes its own schema at each start; both releases have the same schema (number 1), so
-- the protection counts from the release after this one.
create table authz_schema_version (
    one_row     boolean primary key default true check (one_row),
    version     bigint not null check (version > 0),
    written_at  timestamptz not null default now()
);

alter table authz_schema_version enable row level security;
alter table authz_schema_version force row level security;
create policy system_only on authz_schema_version
    using (ruum_is_system())
    with check (ruum_is_system());
