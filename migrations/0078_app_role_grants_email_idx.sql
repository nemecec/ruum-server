-- The look-up of email app role grants by address (card PEOPLE; backlog S-44). Each sign-in and
-- the bind check of a web session ask over all tenants whether an app role waits for the person's
-- verified address, as they do for `grants` (`grants_email_lookup_idx`, migration 0006). The unique
-- index of the table starts with the tenant and cannot serve that.
--
-- Expand only (design 12.7, decision 42): an index. The previous release does not depend on it.
create index app_role_grants_email_lookup_idx on app_role_grants (lower(grantee_email))
    where grantee_kind = 'email';
