-- The start check of the automatic rollback (card W-3f1; docs/STEP3.md "Automatic rollback as
-- built", docs/design-proposals/2026-12-22-automatic-rollback.md section 4.2).
--
-- After a publish Ruum tries whether the new live version starts and records what it found. The
-- record decides nothing.
--
--   check_starts    the starts that the check made, counted before each start;
--   check_failures  the starts in a row that the app did not survive;
--   check_result    the last result (`ok`, `failed`, `unknown`; an open set); null: none yet;
--   check_at        when the last start was counted or the last result was recorded.
--
-- Expand only (design 12.7, decision 42): four new columns, two with a constant default (no
-- rewrite of the table). The previous release does not read or write them. The change takes a
-- short exclusive lock; `lock_timeout` ends the step instead of letting writes wait behind it, and
-- the next run tries again.
set local lock_timeout = '10s';
alter table app_rollback_watches
    add column check_starts integer not null default 0 check (check_starts >= 0),
    add column check_failures integer not null default 0 check (check_failures >= 0),
    add column check_result text check (check_result ~ '^[a-z_]{1,64}$'),
    add column check_at timestamptz;
