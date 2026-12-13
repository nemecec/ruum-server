-- Shared public database query rate limits (card PUBQ-2, backlog T-250; design 9.9, 21.2).
--
-- Replaces the single-process in-memory rate limit maps of `queryPublicDatabase` with fixed-window
-- counters in Postgres so multiple `ruum-server` replicas enforce one visitor and per-database
-- window together.
--
-- Privacy (design 21.2): `bucket_key` never stores a raw visitor IP address or user ID. Visitor
-- keys are domain-separated, tenant-scoped BLAKE3 digests keyed with a server secret derived from
-- the signing key (`ip:<32 hex>` over canonical IPv4 or IPv6 /64 prefix, `u:<32 hex>` over user
-- ID), so a reader of this table or of a backup cannot enumerate addresses back without that
-- key; database keys are `db:<node_id>`. Rows expire after their 1-minute window and are deleted
-- by `identity::sweep`.
--
-- Expand only (design 12.7, decision 42): one new tenant-scoped table with forced row-level
-- security. The previous release does not read or write it.

create table public_query_limits (
    tenant_id    uuid not null references tenants (id) on delete cascade,
    scope        text not null check (scope in ('visitor', 'database')),
    bucket_key   text not null check (char_length(bucket_key) between 1 and 128),
    window_start timestamptz not null,
    count        integer not null default 0 check (count >= 0),
    primary key (tenant_id, scope, bucket_key, window_start)
);

create index public_query_limits_window_idx
    on public_query_limits (window_start);

alter table public_query_limits enable row level security;
alter table public_query_limits force row level security;
create policy tenant_isolation on public_query_limits
    using (tenant_id = ruum_current_tenant() or ruum_is_system())
    with check (tenant_id = ruum_current_tenant() or ruum_is_system());
