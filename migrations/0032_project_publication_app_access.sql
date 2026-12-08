-- Card V-1a: record each published app's previous `access` setting (`platform` or `public`) so
-- unpublishing, switching away from `public`, moving the app out of the project folder or
-- trashing it restores the app's own `access` setting.
--
-- Expand-only (O-25): older pods ignore the column and keep writing valid rows with the default.

alter table project_publications
    add column app_previous_access jsonb not null default '{}'::jsonb;
