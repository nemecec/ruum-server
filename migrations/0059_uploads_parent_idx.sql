-- no-transaction
--
-- The index of the foreign key `uploads.parent_id` (card CORE-3, review 2), for the same reason as
-- migration 0058: a deleted node is also looked up as the folder of an upload. Only an upload of a
-- new file has the column.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY` (a plain `create index` holds a SHARE lock on
-- the table and blocks every write while it builds), so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- uploads_parent_idx;` as the owner, then run the step again. No `if not exists` on purpose: that
-- would accept the invalid index, which the planner ignores.
create index concurrently uploads_parent_idx on uploads (tenant_id, parent_id)
    where parent_id is not null;
