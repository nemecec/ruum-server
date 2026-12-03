-- The identity a web session signed in with (card ADMIN-1, the platform admin console).
--
-- A platform admin is a listed identity (issuer and subject, `RUUM_PLATFORM_ADMINS`), never an
-- email (design 4.2). The server checks the identity of the sign-in that made the session, not
-- every identity linked to the account: a second identity linked later by a verified email does
-- not make its holder an admin.
--
-- Expand only (design 12.7, decision 42): one new nullable column. The previous release does not
-- read it, and its inserts leave it null. A session without it (made before this release, or by
-- the previous release during a rolling update) is never an admin session; the admin signs in
-- again. The column becomes null when its identity row goes.

alter table sessions
    add column identity_id uuid references identities (id) on delete set null;
