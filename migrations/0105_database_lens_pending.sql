-- Durable mark on a database whose masking views are unbuilt and waiting for a rebuild
-- (card DBSAFE).
--
-- Set before any path that drops the masking views (a migration, a dry-run migration, a schema
-- change through queryDatabase) and cleared only once the lens rebuild succeeds. The lens
-- sweeper scans rows where `lens_pending` is true across all tenants (as the system) and
-- rebuilds the views on any server.
--
-- Expand only (design 12.7, decision 42): one column with a constant default (`false`), so
-- Postgres adds it without rewriting rows. The previous release does not read or write it;
-- new servers also continue to read and clear the legacy `LENS_PENDING` text on
-- `database_migrations.error` so an older server's mark is healed too.
--
-- The change takes a short exclusive lock on `databases`. `lock_timeout` ends the step instead
-- of letting writes wait behind it; the next run tries again.
set local lock_timeout = '10s';
alter table databases add column lens_pending boolean not null default false;
