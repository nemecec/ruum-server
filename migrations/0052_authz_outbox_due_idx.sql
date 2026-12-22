-- no-transaction
--
-- The pending rows of one tenant in their order, and the next tenant that has any (card TREE-1,
-- RELIABILITY-4; `crates/ruum-core/src/authz/outbox.rs`, `apply_pending`). The outbox worker goes
-- from tenant to tenant with it, so the many rows of one tenant do not slow the others down.
-- Applied rows, nearly all of the table, are not in it.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not need it.
-- As in migration 0015, the index is built with `CONCURRENTLY`, so this file opts out of the
-- migration transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- authz_outbox_due_idx;` as the owner, then run the step again. The statement has no
-- `if not exists` on purpose: that would accept the invalid index, which the planner ignores.
create index concurrently authz_outbox_due_idx
    on authz_outbox (tenant_id, id) where applied_at is null;
