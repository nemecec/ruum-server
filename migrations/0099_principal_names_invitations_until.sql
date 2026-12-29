-- The invitations that no longer let a person in who left a tenant (card SMALL-49, backlog T-592).
--
-- `acceptInvitation` refuses an invitation dated at or before this time, as it refuses one dated at
-- or before `updated_at`, the time of the removal. `null`: only `updated_at` counts. The next
-- migration fills it for the removals of before; nothing else writes it.
--
-- It is not `updated_at` itself: the email grants and app roles that wait for the person's address
-- count from that time too. The database dates those, so a later `updated_at` would end the ones
-- that an admin gave after the removal.
--
-- Expand only (design 12.7, decision 42): one nullable column without a default, so no row is
-- rewritten. The previous release does not read or write it.
--
-- The change takes a short exclusive lock on the table. `lock_timeout` ends the step instead of
-- letting reads of names wait behind it; the next run of the step tries again.
set local lock_timeout = '10s';
alter table principal_names add column if not exists invitations_until timestamptz;
