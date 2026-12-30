-- "Add a way to sign in" (card A-34, design 4.2.1).
--
-- Expand only (design 12.7, decision 42): two new tables, and the check of `mail_outbox.kind` takes
-- one more value. The previous release reads and writes none of it. Its mail worker leaves a row of
-- a kind that it does not know for a worker that knows it (see migration 0085), so no mail is lost
-- or held up in a rolling deploy.

-- A link that a signed-in person started, bound to the session that started it. The callback spends
-- the row once, so a callback cannot be used again on any server.
create table identity_link_flows (
    state_hash      bytea primary key,                      -- SHA-256 of the OIDC `state`
    tenant_id       uuid not null references tenants (id),  -- the user's home tenant
    user_id         uuid not null references users (id),
    session_id      uuid not null references sessions (id) on delete cascade,
    created_at      timestamptz not null default now(),
    expires_at      timestamptz not null,
    used_at         timestamptz
);
create index identity_link_flows_expiry_idx on identity_link_flows (expires_at);
create index identity_link_flows_user_idx on identity_link_flows (user_id);
create index identity_link_flows_session_idx on identity_link_flows (session_id);

-- The ways to sign in that a person removed from the account. A sign-in with one of them never links
-- to that account again by its verified address; only the person can add it again. The subject is
-- kept as a hash.
create table removed_identities (
    tenant_id       uuid not null references tenants (id),  -- the user's home tenant
    user_id         uuid not null references users (id),
    issuer          text not null,
    subject_hash    bytea not null,                         -- SHA-256 of the subject
    removed_at      timestamptz not null default now(),
    primary key (user_id, issuer, subject_hash)
);

do $$
declare
    t text;
begin
    foreach t in array array['identity_link_flows', 'removed_identities'] loop
        execute format('alter table %I enable row level security', t);
        execute format('alter table %I force row level security', t);
        execute format(
            'create policy tenant_isolation on %I
                 using (tenant_id = ruum_current_tenant() or ruum_is_system())
                 with check (tenant_id = ruum_current_tenant() or ruum_is_system())', t);
    end loop;
end
$$;

alter table mail_outbox drop constraint mail_outbox_kind_check;
alter table mail_outbox add constraint mail_outbox_kind_check
    check (kind in ('share', 'invitation', 'issue_reveal', 'identity_linked',
                    'identity_email_changed', 'identity_removed'));
