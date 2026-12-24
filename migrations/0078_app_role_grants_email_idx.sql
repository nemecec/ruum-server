-- no-transaction
--
-- The look-up of email app role grants by address (card PEOPLE; backlog S-44). Each sign-in and
-- the bind check of a web session ask over all tenants whether an app role waits for the person's
-- verified address, as they do for `grants` (`grants_email_lookup_idx`, migration 0006). The unique
-- index of the table starts with the tenant and cannot serve that.
--
-- Expand only (design 12.7, decision 42): a new index; the previous release does not need it.
-- As in migration 0015, the index is built with `CONCURRENTLY`, so this file opts out of the
-- migration transaction (the first line) and holds this one statement only.
--
-- If the build fails, Postgres leaves an INVALID index of this name and sqlx records nothing,
-- so the next migration step fails with "already exists". Repair: `drop index concurrently
-- app_role_grants_email_lookup_idx;` as the owner, then run the step again. The statement has no
-- `if not exists` on purpose: that would accept the invalid index, which the planner ignores.
create index concurrently app_role_grants_email_lookup_idx
    on app_role_grants (lower(grantee_email)) where grantee_kind = 'email';
