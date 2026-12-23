-- no-transaction
--
-- The audit rows that still hold a network address or a browser, by age (card ERASE-1): the
-- sweep clears both after 90 days and keeps the row for a year. Without this index each pass
-- would read every row between 90 days and a year again to find that nothing is left to clear.
--
-- Expand only (design 12.7, decision 42): a new index that the previous release does not need. As
-- in migration 0015 it is built with `CONCURRENTLY`, so this file opts out of the migration
-- transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing, so
-- the next migration step fails with "already exists". Repair: `drop index concurrently
-- audit_client_idx;` as the owner, then run the step again.
create index concurrently audit_client_idx on audit (tenant_id, at)
    where ip is not null or user_agent is not null;
