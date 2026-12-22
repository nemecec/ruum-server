-- no-transaction
--
-- The index of the foreign key `versions.restored_from` (card CORE-3, review 1). When a version is
-- deleted, Postgres looks for versions that name it here; without an index that is one scan of
-- the versions of the tenant for each deleted row, so the purge of a large folder took a time
-- that grows with the square of its size (10,000 files with 30,000 versions: 64 s in the delete
-- of the versions; with the index under 2 s). Only restored versions have the column, so the index is
-- small. Pruning old versions uses it too.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY` (a plain `create index` holds a SHARE lock on
-- the table and blocks every write while it builds), so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- versions_restored_from_idx;` as the owner, then run the step again. No `if not exists` on purpose: that
-- would accept the invalid index, which the planner ignores.
create index concurrently versions_restored_from_idx on versions (tenant_id, restored_from)
    where restored_from is not null;
