-- no-transaction
--
-- The slots whose running time has not run out, for the count of a sandbox admission (card
-- LIM-1): `AppStore::admit_sandbox` and `claim_sandbox_slot_within` read `where tenant_id = $1
-- and active_until > $5`, a range read of this partial index, never the whole history of a
-- tenant's deployments (Kimi review and re-check of LIM-1).
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not read it.
-- The previous release serves while the migration step runs and writes `sandbox_slots` on every
-- sandbox start, so the index is built with `CONCURRENTLY` (a plain `create index` holds a SHARE
-- lock and blocks those writes; Kimi review of LIM-1, run 24, finding 3). `CONCURRENTLY` cannot
-- run in a transaction, so this file opts out of the migration transaction (the first line) and
-- holds this one statement only. The number 0027 is left to card ADDR-1 of the same run.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- sandbox_slots_active_idx;` as the owner, then run the step again. No `if not exists` on
-- purpose: that would accept the invalid index, which the planner ignores.
create index concurrently sandbox_slots_active_idx on sandbox_slots (tenant_id, active_until)
    where active_until is not null;
