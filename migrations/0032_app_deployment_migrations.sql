-- Recorded migration runs on app deployments (card W-3a-m).
--
-- Expand only (design 12.7, decision 42): one new column with a default. The previous release
-- does not read or write it (it refuses publishing deployments with migrations), and its inserts
-- use the default empty array.

alter table app_deployments
    add column migrations jsonb not null default '[]'::jsonb;
