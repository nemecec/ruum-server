-- no-transaction
-- Partial index for the cross-replica sweep of sandbox slots that name an instance
-- (card LR-4, backlog I613-12): lets the sweep page in key order without reading
-- historical slots whose instance_id is null, and builds without taking a table-locking
-- write lock on a large sandbox_slots table.
--
-- If an interrupted build leaves an INVALID index:
--   drop index concurrently sandbox_slots_instance_idx;
-- and re-run the migration.
create index concurrently sandbox_slots_instance_idx
    on sandbox_slots (tenant_id, deployment_id, environment)
    where instance_id is not null;
