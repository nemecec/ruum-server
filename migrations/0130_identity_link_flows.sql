-- Card A-34 ("Add a way to sign in", design 4.2.1): server-side state for linking an extra
-- OIDC identity to a signed-in account. Bound to the session that started the link and spent
-- atomically on the first callback so a callback cannot be replayed across replicas or
-- concurrent requests.

create table identity_link_flows (
    state_hash      bytea primary key,
    tenant_id       uuid not null references tenants (id), -- the user's home tenant
    user_id         uuid not null references users (id),
    session_id      uuid not null references sessions (id) on delete cascade,
    created_at      timestamptz not null default now(),
    expires_at      timestamptz not null,
    used_at         timestamptz
);
create index identity_link_flows_expiry_idx on identity_link_flows (expires_at);
create index identity_link_flows_user_idx on identity_link_flows (user_id);

alter table identity_link_flows enable row level security;
alter table identity_link_flows force row level security;
create policy tenant_isolation on identity_link_flows
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

-- Allow new mail kinds (such as `identity_removed`, card A-34) without altering a CHECK list
-- on every release; the outbox worker sets aside any kind it does not know (card MAIL-1).
do $$
declare
    c text;
begin
    for c in
        select conname
        from pg_constraint
        where conrelid = 'mail_outbox'::regclass
          and contype = 'c'
          and pg_get_constraintdef(oid) ilike '%kind%'
    loop
        execute format('alter table mail_outbox drop constraint %I', c);
    end loop;
end
$$;
