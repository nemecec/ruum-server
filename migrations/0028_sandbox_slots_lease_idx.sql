-- no-transaction
--
-- The starts whose lease runs, for the count of a sandbox admission (card LIM-1): the admission
-- reads `where tenant_id = $1 and pending_id is not null and lease_until > $5`, a range read of
-- this partial index.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not read it.
-- Built with `CONCURRENTLY` for the reason in migration 0027 (Kimi review of LIM-1, run 24,
-- finding 3): this file opts out of the migration transaction (the first line) and holds this
-- one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- sandbox_slots_lease_idx;` as the owner, then run the step again. No `if not exists` on
-- purpose: that would accept the invalid index, which the planner ignores.
create index concurrently sandbox_slots_lease_idx on sandbox_slots (tenant_id, lease_until)
    where pending_id is not null;
