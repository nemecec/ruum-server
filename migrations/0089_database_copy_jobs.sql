-- Durable provisioning and copy jobs for databases (card DB-COPY; P-18, DB-5, DB-8, P-20).
--
-- Expand only (design 12.7, decision 42): one new tenant-scoped table with forced row-level
-- security. The previous release does not read or write it, and works next to it and after a
-- rollback (`on delete cascade` on `typed_nodes` lets a rolled-back server finish a purge without
-- knowing about this table).
--
-- One row per database node being created, branched or copied (`primary key (tenant_id, node_id)`).
-- A lease with the database's clock (`claim_token`, `lease_until`, checked with `clock_timestamp()`)
-- decides which server makes the database. Every state change and the final commit check
-- `claim_token` and `lease_until > clock_timestamp()`, so a late server that lost its lease
-- changes nothing. A staged engine database (`staged_cluster`, `staged_engine_name`) from an
-- abandoned attempt is dropped before any retry, on failure and on purge, and is never given out.
-- `trashed` records a `trashed` hook that arrived while the node was still `provisioning` (P-20),
-- so the copy ends `suspended` instead of `ready`.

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
    trashed             boolean not null default false,
    attempts            integer not null default 0 check (attempts >= 0),
    claim_token         uuid,
    lease_until         timestamptz,
    staged_cluster      text,
    staged_engine_name  text check (staged_engine_name is null or staged_engine_name ~ '^[a-z0-9_./-]{1,200}$'),
    error_reason        text check (error_reason is null or error_reason ~ '^[a-z][a-z0-9_]{0,62}$'),
    ready_message       text check (ready_message is null or length(ready_message) <= 1000),
    created_at          timestamptz not null default now(),
    updated_at          timestamptz not null default now(),
    primary key (tenant_id, node_id),
    foreign key (tenant_id, node_id) references typed_nodes (tenant_id, node_id) on delete cascade,
    check ((kind = 'empty') = (source_node_id is null)),
    check ((kind = 'empty') = (data is null)),
    check ((claim_token is null) = (lease_until is null)),
    check ((staged_cluster is null) = (staged_engine_name is null)),
    check (state = 'running' or (claim_token is null and lease_until is null)),
    check (state = 'running' or staged_engine_name is null),
    check (state = 'failed' or error_reason is null)
);

-- The sweeper finds running jobs whose lease expired (or that were released for retry).
create index database_copy_jobs_due_idx on database_copy_jobs (lease_until nulls first, updated_at)
    where state = 'running';

alter table database_copy_jobs enable row level security;
alter table database_copy_jobs force row level security;
create policy tenant_isolation on database_copy_jobs
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
