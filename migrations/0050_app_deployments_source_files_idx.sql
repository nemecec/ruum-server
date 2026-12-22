-- no-transaction
--
-- The deployments whose source is a folder, by the files they packed (card APP-HEAL, backlog
-- T-286): content maintenance holds the file versions that a kept deployment names in
-- `app_deployments.source_files` (a JSON array of `{node_id, version_id, path}`, no foreign
-- key), so a deployment's source never disappears under it. `PgContentStore::prune` asks, for
-- one file node, `where tenant_id = $1 and source_files @> jsonb_build_array(jsonb_build_object(
-- 'node_id', $2::text))`; this GIN index (`jsonb_path_ops`, which serves `@>`) finds those rows
-- without a scan of the tenant's deployments at every content write. It holds only the kept
-- deployments (a release, or a preview that has not ended), the condition of the query.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not read it.
-- As in migration 0015, the index is built with `CONCURRENTLY`, so this file opts out of the
-- migration transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- app_deployments_source_files_idx;` as the owner, then run the step again. The statement has
-- no `if not exists` on purpose: that would accept the invalid index, which the planner ignores.
create index concurrently app_deployments_source_files_idx
    on app_deployments using gin (source_files jsonb_path_ops)
    where source_files is not null
      and (version_id is not null or state in ('pending', 'running', 'ready'));
