-- Every spent OAuth refresh token of a live grant (card IDEMP-1, AUTH-2).
--
-- `agent_oauth_grants.previous_refresh_hash` holds one old token, so reuse was found only one
-- rotation back: a thief who refreshed twice was never found. This table keeps the hash of each
-- spent token. When one comes back, the grant ends (`agent.oauth_reuse_detected`).
--
-- Only SHA-256 hashes (decision 0001-7). The sweeper deletes the rows of ended grants, and rows
-- older than the life of a refresh token (30 days). A client that refreshes every 15 minutes has
-- about 2,900 rows.
--
-- A trigger on the grants fills the table, so the rotations of a server of the previous release are
-- kept too (during the rollout and after a rollback).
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
create index agent_oauth_spent_tokens_grant_idx on agent_oauth_spent_tokens (tenant_id, grant_id);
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
    return null;
end
$$;
create trigger agent_oauth_grants_spent_token
    after update of refresh_token_hash on agent_oauth_grants
    for each row
    when (old.refresh_token_hash is not null
          and old.refresh_token_hash is distinct from new.refresh_token_hash)
    execute function ruum_keep_spent_refresh_token();

-- The one old token that each live grant knows. After the trigger: its lock keeps a rotation from
-- passing between the two. Forced row-level security: the migration works on all tenants.
select set_config('ruum.system', 'on', true);
insert into agent_oauth_spent_tokens (token_hash, tenant_id, grant_id)
    select previous_refresh_hash, tenant_id, id from agent_oauth_grants
    where previous_refresh_hash is not null and ended_at is null
    on conflict (token_hash) do nothing;
select set_config('ruum.system', '', true);
