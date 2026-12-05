-- no-transaction
--
-- The index of the open previews of one app, newest first (card SEC-2, backlog P-158, Kimi
-- review sec2k finding 2): `AppStore::list_open_previews` reads `where tenant_id = $1 and
-- app_node_id = $2 and environment = 'preview' and state in ('pending', 'running', 'ready')
-- ... order by created_at desc, id desc limit $6`. Without it, the scan of
-- `app_deployments_app_idx` walks past every ended preview and live deployment of the app
-- before it fills a page. The query repeats this predicate word for word (no casts), so the
-- planner can prove that the partial index applies.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not read it.
-- As in migration 0015, the index is built with `CONCURRENTLY` (a plain `create index` holds a
-- SHARE lock on `app_deployments` and blocks every deployment write while it builds), so this
-- file opts out of the migration transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- app_deployments_open_previews_idx;` as the owner, then run the step again. The statement has
-- no `if not exists` on purpose: that would accept the invalid index, which the planner ignores.
create index concurrently app_deployments_open_previews_idx
    on app_deployments (tenant_id, app_node_id, created_at desc, id desc)
    where environment = 'preview' and state in ('pending', 'running', 'ready');
