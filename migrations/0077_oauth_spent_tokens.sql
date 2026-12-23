-- Every spent OAuth refresh token of a live grant (card IDEMP-1, AUTH-2).
--
-- `agent_oauth_grants.previous_refresh_hash` holds one old token, so reuse was found only one
-- rotation back: a thief who refreshed twice was never found. This table keeps the hash of each
-- spent token. When one comes back, the grant ends (`agent.oauth_reuse_detected`).
--
-- Only SHA-256 hashes (decision 0001-7). A row lives as long as its grant, and at most as long as a
-- refresh token (30 days, `agents::oauth::REFRESH_DAYS`). A client that refreshes every 15 minutes
-- has about 2,900 rows.
--
-- Triggers on the grants fill the table and clean it, so both also hold for a server of the previous
-- release (during the rollout and after a rollback). The sweeper of the new release takes the old
-- rows of clients that no longer refresh.
--
-- Expand only (design 12.7, decision 42): the previous release does not read the table and still
-- finds reuse one step back. `previous_refresh_hash` stays, because it reads and writes it.

create table agent_oauth_spent_tokens (
    token_hash  bytea primary key check (length(token_hash) = 32),
    tenant_id   uuid not null,
    grant_id    uuid not null,
    spent_at    timestamptz not null default now(),
    foreign key (tenant_id, grant_id) references agent_oauth_grants (tenant_id, id)
        on delete cascade
);
create index agent_oauth_spent_tokens_grant_idx
    on agent_oauth_spent_tokens (tenant_id, grant_id, spent_at);
create index agent_oauth_spent_tokens_spent_idx on agent_oauth_spent_tokens (spent_at);

alter table agent_oauth_spent_tokens enable row level security;
alter table agent_oauth_spent_tokens force row level security;
create policy tenant_isolation on agent_oauth_spent_tokens
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

create function ruum_keep_spent_refresh_token() returns trigger
language plpgsql as $$
begin
    insert into agent_oauth_spent_tokens (token_hash, tenant_id, grant_id)
        values (old.refresh_token_hash, old.tenant_id, old.id)
        on conflict (token_hash) do nothing;
    delete from agent_oauth_spent_tokens
        where tenant_id = old.tenant_id and grant_id = old.id
        and spent_at < now() - interval '30 days';
    return null;
end
$$;
create trigger agent_oauth_grants_spent_token
    after update of refresh_token_hash on agent_oauth_grants
    for each row
    when (old.refresh_token_hash is not null
          and old.refresh_token_hash is distinct from new.refresh_token_hash)
    execute function ruum_keep_spent_refresh_token();

create function ruum_drop_spent_refresh_tokens() returns trigger
language plpgsql as $$
begin
    delete from agent_oauth_spent_tokens where tenant_id = new.tenant_id and grant_id = new.id;
    return null;
end
$$;
create trigger agent_oauth_grants_ended
    after update of ended_at on agent_oauth_grants
    for each row
    when (old.ended_at is null and new.ended_at is not null)
    execute function ruum_drop_spent_refresh_tokens();

-- The one old token that each live grant knows. After the triggers: their lock keeps a rotation from
-- passing between the two. Forced row-level security: the migration works on all tenants.
select set_config('ruum.system', 'on', true);
insert into agent_oauth_spent_tokens (token_hash, tenant_id, grant_id)
    select previous_refresh_hash, tenant_id, id from agent_oauth_grants
    where previous_refresh_hash is not null and ended_at is null
    on conflict (token_hash) do nothing;
select set_config('ruum.system', '', true);
