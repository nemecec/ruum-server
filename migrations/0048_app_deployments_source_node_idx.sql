-- no-transaction
--
-- The deployments whose source is one version of a file (card APP-HEAL, backlog T-286): content
-- maintenance holds the versions that a kept deployment names as its source
-- (`app_deployments.source_version_id`, which has no foreign key), so a deployment's source
-- never disappears under it. `PgContentStore::prune` asks, for one file node, `where tenant_id
-- = $1 and source_node_id = $2 and source_version_id is not null` and the condition of a kept
-- deployment (a release, or a preview that has not ended); this index serves it and holds no
-- ended preview, so the many of them cost a content write nothing.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not read it.
-- As in migration 0015, the index is built with `CONCURRENTLY` (a plain `create index` holds a
-- SHARE lock on `app_deployments` and blocks every deployment write while it builds), so this
-- file opts out of the migration transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- app_deployments_source_node_idx;` as the owner, then run the step again. The statement has no
-- `if not exists` on purpose: that would accept the invalid index, which the planner ignores.
create index concurrently app_deployments_source_node_idx
    on app_deployments (tenant_id, source_node_id)
    where source_version_id is not null
      and (version_id is not null or state in ('pending', 'running', 'ready'));
