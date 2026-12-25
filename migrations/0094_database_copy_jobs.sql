-- Durable provisioning and copy jobs for databases (card DB-COPY; P-18, DB-5, DB-8, P-20).
--
-- Expand only (design 12.7, decision 42): one new tenant-scoped table with forced row-level
-- security. The previous release does not read or write it, and works next to it and after a
-- rollback. A purge by such a server deletes the `typed_nodes` row: the trigger below deletes an
-- ended job with it. A running job may name a half-made copy that only this row knows, so it keeps
-- the row: the older server then keeps the hidden tombstone of the node, as it does for every row
-- of a provider that is left, and a server of this release drops the copy and then the tombstone.
--
-- One row per database node being created, branched or copied (`primary key (tenant_id, node_id)`).
-- A lease with the database's clock (`claim_token`, `lease_until`, checked with `clock_timestamp()`)
-- decides which server makes the database. Every state change and the final commit check
-- `claim_token` and `lease_until > clock_timestamp()`, so a late server that lost its lease
-- changes nothing. Between two attempts the job has no `claim_token`, and `lease_until` is the
-- time of the next attempt.
-- `engine_names`: every attempt adds a fresh name before the engine makes anything, so these are
-- all the engine databases that the job ever made. Only they are dropped (before the next
-- attempt, on failure and on purge), and never the one that the `databases` row has.
-- `made_version`: the manifest version that the database was made from, for the status report.

-- The foreign keys and the trigger take short locks on `tenants` and `typed_nodes`. `lock_timeout`
-- ends the step instead of letting their writes wait behind it; the next run of the step tries again.
set local lock_timeout = '10s';

create table database_copy_jobs (
    tenant_id           uuid not null references tenants (id),
    node_id             uuid not null,
    kind                text not null check (kind in ('empty', 'branch', 'copy')),
    source_node_id      uuid,
    data                data_copy,
    version_id          uuid not null,
    delivery_id         uuid,
    actor_kind          principal_kind not null,
    actor               uuid not null,
    on_behalf_of        uuid,
    state               text not null default 'running'
                            check (state in ('running', 'ready', 'failed')),
    attempts            integer not null default 0 check (attempts >= 0),
    claim_token         uuid,
    lease_until         timestamptz,
    cluster             text,
    engine_names        text[] not null default '{}',
    made_version        uuid,
    error_reason        text check (error_reason is null or error_reason ~ '^[a-z][a-z0-9_]{0,62}$'),
    message             text,
    created_at          timestamptz not null default now(),
    updated_at          timestamptz not null default now(),
    primary key (tenant_id, node_id),
    foreign key (tenant_id, node_id) references typed_nodes (tenant_id, node_id),
    check ((kind = 'empty') = (source_node_id is null)),
    check ((kind = 'empty') = (data is null)),
    check ((state = 'running') = (lease_until is not null)),
    check (state = 'running' or claim_token is null),
    check ((cluster is null) = (engine_names = '{}')),
    check ((state = 'failed') = (error_reason is not null))
);

-- Every server asks for the due jobs every few seconds: the oldest first, over all tenants.
create index database_copy_jobs_due_idx on database_copy_jobs (lease_until)
    where state = 'running';

alter table database_copy_jobs enable row level security;
alter table database_copy_jobs force row level security;
create policy tenant_isolation on database_copy_jobs
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());

create function ruum_delete_ended_copy_job() returns trigger
    language plpgsql as $$
begin
    delete from database_copy_jobs
     where tenant_id = old.tenant_id and node_id = old.node_id and state <> 'running';
    return old;
end $$;

create trigger typed_nodes_ended_copy_job
    before delete on typed_nodes
    for each row execute function ruum_delete_ended_copy_job();
