-- no-transaction
--
-- The index of the monitoring issues of one publish (card O-3a): the publish window of an app
-- reads its monitoring issues of one deployment (`publish_children`).
--
-- Expand only (design 12.7, decision 42): the previous release does not use the index. The
-- previous release serves while the migration step runs, so the index is built with
-- `CONCURRENTLY` (a plain `create index` holds a SHARE lock on `issues` and blocks every issue
-- write). `CONCURRENTLY` cannot run in a transaction, so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- issues_publish_groups;` as the owner, then run the step again. No `if not exists` on purpose:
-- that would accept the invalid index, which the planner ignores.
create index concurrently issues_publish_groups on issues (tenant_id, app_node_id, deployment_id)
    where source = 'monitoring' and deployment_id is not null;
