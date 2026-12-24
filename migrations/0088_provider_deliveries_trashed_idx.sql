-- no-transaction
--
-- When an app last went to the trash (card PUBLISH-2): a release and the repair of one ask it before they
-- grant.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- migration 0083 on the same table it is built with `CONCURRENTLY`, so hook deliveries go on
-- meanwhile. This file opts out of the migration transaction (the first line) and holds this one
-- statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- provider_deliveries_trashed_idx;` as the owner, then run the step again.
create index concurrently provider_deliveries_trashed_idx
    on provider_deliveries (tenant_id, node_id, seq) where hook = 'trashed';
