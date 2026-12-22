-- no-transaction
--
-- The index of the foreign key `uploads.node_id` (card CORE-3, review 2), for the same reason as
-- migration 0055: for each deleted node, Postgres looks for uploads that name it. A completed upload
-- keeps its row, so without an index that is one scan of the uploads for each deleted file. The
-- purge deletes its uploads first, in the same transaction, but the check still reads the dead rows.
-- Only an upload of a new version has the column.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY` (a plain `create index` holds a SHARE lock on
-- the table and blocks every write while it builds), so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- uploads_node_idx;` as the owner, then run the step again. No `if not exists` on purpose: that
-- would accept the invalid index, which the planner ignores.
create index concurrently uploads_node_idx on uploads (tenant_id, node_id)
    where node_id is not null;
