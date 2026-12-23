-- no-transaction
--
-- The finished hook deliveries that still hold their payload, by age (card ERASE-1): the payload names
-- the person and the item of a change, so the sweep clears it after 90 days, as the journal.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY`, so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- provider_deliveries_payload_idx;` as the owner, then run the step again.
create index concurrently provider_deliveries_payload_idx on provider_deliveries (tenant_id, created_at)
    where delivered_at is not null and payload <> '{}'::jsonb;
