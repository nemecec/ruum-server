-- A suggestion of the automatic rollback (card W-3s; docs/STEP3.md "Automatic rollback as built",
-- docs/design-proposals/2026-12-22-automatic-rollback.md section 4.4).
--
-- Ruum saw a problem of a new live version, but it is no proof, so the version stays live and a
-- person gets the advice to go back. This is a mark on the watch and not a state: the watch goes
-- on, and a later proof still takes the version back.
--
--   suggested_at         when the watcher made the suggestion (once per watch);
--   signal               what it saw (`error_rate`, `crashes`, ...; an open set);
--   suggestion_issue_id  the issue of the suggestion. A later rollback has an issue of its own
--                        (`issue_node_id`).
--
-- Expand only (design 12.7, decision 42): three new columns without a default. The previous
-- release does not read or write them; a watch that it takes over keeps the mark and ends by its
-- rule. The change takes a short exclusive lock; `lock_timeout` ends the step instead of letting
-- writes wait behind it, and the next run tries again.
set local lock_timeout = '10s';
alter table app_rollback_watches
    add column suggested_at timestamptz,
    add column signal text check (signal ~ '^[a-z_]{1,64}$'),
    add column suggestion_issue_id uuid;
