-- no-transaction
--
-- The index of the sweep that finds the sandbox instances of retired deployments (card LR-4,
-- `AppStore::retired_sandbox_slots`): every server process reads the slots that name an instance
-- or a start, in the order of the key, every 30 s. A slot stays after its instance stopped, so most
-- rows are history; only those that name one are in this index.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY` (a plain `create index` holds a SHARE lock on
-- the table and blocks every write while it builds), so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair:
-- `drop index concurrently sandbox_slots_instance_idx;` as the owner, then run the step again. No
-- `if not exists` on purpose: that would accept the invalid index, which the planner ignores.
create index concurrently sandbox_slots_instance_idx
    on sandbox_slots (tenant_id, deployment_id)
    where instance_id is not null or pending_id is not null;
