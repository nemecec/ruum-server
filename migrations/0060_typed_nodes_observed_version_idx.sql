-- no-transaction
--
-- The index of the foreign key `typed_nodes.observed_version` (card CORE-3, Kimi review of
-- CORE-3c), for the same reason as migration 0059.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY` (a plain `create index` holds a SHARE lock on
-- the table and blocks every write while it builds), so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- typed_nodes_observed_version_idx;` as the owner, then run the step again. No `if not exists` on
-- purpose: that would accept the invalid index, which the planner ignores.
create index concurrently typed_nodes_observed_version_idx on typed_nodes (tenant_id, observed_version)
    where observed_version is not null;
