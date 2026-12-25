-- When a member's role or content role was last lowered in a tenant (card INV-ROLE).
--
-- `acceptInvitation` refuses an invitation made at or before this time when accepting it would
-- raise the member's role or content role. `null`: the member's role has not been lowered since
-- joining (every row before this migration, and every member whose role only stayed or rose).
--
-- Expand only (design 12.7, decision 42): one nullable column without a default, so no row is
-- rewritten. The previous release does not read or write it.
--
-- The change takes a short exclusive lock on the table. `lock_timeout` ends the step instead of
-- letting membership writes wait behind it; the next run of the step tries again.
set local lock_timeout = '10s';
alter table memberships add column role_lowered_at timestamptz;
