-- no-transaction
--
-- The live deployments that ask to run all the time (card LR-5a, `AppStore::always_on_apps`): with the
-- keeper on, every server process reads them every 30 s, so it must not walk every deployment.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not read it.
-- Built with `CONCURRENTLY` for the reason in migration 0027: the previous release writes
-- `app_deployments` while the migration step runs. This file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- app_deployments_always_on_idx;` as the owner, then run the step again. No `if not exists` on
-- purpose: that would accept the invalid index, which the planner ignores.
create index concurrently app_deployments_always_on_idx on app_deployments (tenant_id, app_node_id)
    where environment = 'live' and state = 'live' and manifest->>'runtime' <> 'static'
        and manifest#>'{resources,min_instances}' > '0'::jsonb
        and jsonb_typeof(manifest#>'{resources,min_instances}') = 'number';
