-- The restarts of a sandbox deployment's shared slot (card SANDBOX-2, finding RUNTIME-2; design
-- 9.10 "restart on crash with backoff").
--
-- An instance that ended by itself (a crash, a lost node, a launch that failed) stayed in its
-- slot until the runtime forgot it, about 15 minutes, and the app answered nobody meanwhile. A
-- request now replaces it, with a growing wait between the restarts of a crash loop. The state
-- of that wait is in the slot, so all server replicas agree, and the database clock decides:
--
-- - `restart_count`: the crashes of the app in a row, at the last restart.
-- - `restarted_at`, `restarted_instance`: the last restart and the instance that it replaced
--   (a restart counts once per instance, whichever replica asks).
-- - `crashed_instance`, `crashed_at`: the last instance replaced after a crash of the app. The
--   automatic rollback reads it, because the slot names the new instance at once.
--
-- The waits themselves are settings of the code (`RestartPolicy`), not of the table.
--
-- Expand only (design 12.7, decision 42): new columns, nullable or with a constant default, so
-- no row is written again. The previous release does not read or write them: during a rolling
-- deploy its replicas keep an ended instance as before (they answer `crashed`), and a replica of
-- this release replaces it. If the release rolls back, the columns are ignored.
--
-- The number 0063 is provisional (another open branch uses it too): the integration gives the
-- final one.

alter table sandbox_slots
    add column restart_count integer not null default 0 check (restart_count >= 0),
    add column restarted_at timestamptz,
    add column restarted_instance uuid,
    add column crashed_instance uuid,
    add column crashed_at timestamptz;
