-- App secret values (card W-4; design 9.9 and 9.12; docs/STEP3.md area 1 rule 7).
--
-- Expand only (design 12.7, decision 42): one new table and one new nullable column. The
-- previous release does not read `app_secret_values` and never reads or writes `app_secrets`
-- (its `setAppSecret` answers 501 and it refuses a manifest with `secrets`), so it keeps
-- working while this release rolls out.
--
-- The values are sealed, never plain: AES-256-GCM under a key derived from the tenant's key of
-- `tenant_keys` (HMAC-SHA-256 of the tenant key with `app-secrets:v1:<app node id>`), which is
-- itself wrapped by the persistent key-encryption key (fix/kek-hsts). The additional
-- authenticated data binds a sealed value to its tenant, app, name and environment, so a
-- value copied to another row does not open. A reader of this table without the KEK learns
-- names, sizes and times only. (Card W-4 named OpenBao KV v2; staging has no OpenBao yet,
-- backlog KEK-1, so the values use the tenant key of the platform database. A move to OpenBao
-- re-seals every row in one job.)
--
-- One row per value: `environment` `live` holds the value the live deployment gets;
-- `preview` holds the preview value of a generated secret (previews never get a live
-- generated value, decision 0006-5). `expires_at` is null for the current value; a previous
-- value (after a rotation or a new entered value) keeps a time until which the runtime
-- redacts it from the logs and, for a generated secret with `overlap`, gives it to the app as
-- `RUUM_SECRET_<NAME>_PREVIOUS`. At most one current and one previous value per name and
-- environment; older values are deleted.

create table app_secret_values (
    tenant_id           uuid not null references tenants (id),
    app_node_id         uuid not null,
    name                text not null,
    environment         app_environment not null,
    version             integer not null check (version >= 1),
    -- nonce (12 bytes) || ciphertext || tag (16 bytes).
    sealed              bytea not null check (length(sealed) between 29 and 16412),
    -- Which key sealed it: `tenant-key:v1`.
    key_id              text not null check (length(key_id) between 1 and 64),
    created_at          timestamptz not null default now(),
    expires_at          timestamptz,
    primary key (tenant_id, app_node_id, name, environment, version),
    foreign key (tenant_id, app_node_id, name)
        references app_secrets (tenant_id, app_node_id, name) on delete cascade
);
-- At most one current value per name and environment.
create unique index app_secret_values_current_idx
    on app_secret_values (tenant_id, app_node_id, name, environment) where expires_at is null;

-- The last time a live value of the secret changed (set, generated, rotated, removed, or the
-- preview flag), and a counter that grows by one with each such change. The sandbox sweep
-- compares the sum of an app's counters with the one read before an instance's spec was made,
-- and stops an instance whose secrets changed since, so the next request starts it again with
-- the new values ("within a minute", setAppSecret). A counter, not a time: a time taken before
-- a row lock can be older than a start that read the old value (Kimi re-check of W-4).
alter table app_secrets add column changed_at timestamptz;
alter table app_secrets add column revision bigint not null default 0 check (revision >= 0);
-- The highest version any value of the secret had, in either environment. It is never lowered
-- (also not when deleteAppSecret removes every value), and a new value takes the next one, so
-- a version, which the sealed value authenticates, is used once: an old sealed value copied
-- back under a reused version would otherwise open (Kimi re-check of W-4).
alter table app_secrets add column max_version integer not null default 0 check (max_version >= 0);

alter table app_secret_values enable row level security;
alter table app_secret_values force row level security;
create policy tenant_isolation on app_secret_values
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
