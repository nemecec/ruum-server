-- When a refused row of the permission outbox is tried again (card TREE-1, finding AUTHZ-1;
-- `crates/ruum-core/src/authz/outbox.rs`).
--
-- A row that the engine refuses (not "the engine is away") is set aside: it stays pending
-- (`applied_at` is null) with the updates that are left, and the later rows of its tenant go on.
-- `retry_at` is the time of its next try. Null: the row is due now (every row before this
-- migration, and every row that no refusal touched). To try a row at once, set it to null.
--
-- Expand only (design 12.7, decision 42): one nullable column without a default, so no row is
-- rewritten. The previous release does not read it: it tries a row that is set aside in every
-- round and holds the later rows of the tenant back, as before.
--
-- The change takes a short exclusive lock on the table. `lock_timeout` ends the step instead of
-- letting every permission change wait behind it; the next run of the step tries again.
set local lock_timeout = '10s';
alter table authz_outbox add column retry_at timestamptz;
