-- Events between apps: the store (card R-6b1; docs/design-proposals/2026-12-22-app-events.md,
-- decision 0011-4). The code and the order of locks: `ruum_core::apps::events`.
--
-- - `app_event_subscriptions`: what a live app receives. `waiting` counts its deliveries that are
--   waiting or leased. `failed_events`: the events of the last failures (at most 5), with no success
--   between. `pauses` above 0: the subscription is paused and gets one trial at a time. `looks`: how
--   often in a row the app was not ready. `paused_until`: nothing is claimed before.
-- - `app_events`: an accepted event. `content` is sealed with a tenant key of the purpose
--   `app-events`; null after it had to make room. `key_hash` and `content_hash` are keyed hashes.
--   `open` counts the deliveries that are waiting, leased or dead: while it is above 0, nothing
--   removes the event.
-- - `app_event_deliveries`: one event (or, for Ruum's own events, one place `seq` of the journal) on
--   its way to one subscription.
-- - `app_event_usage`: what the tenant stores, and its publish window. Its row is the lock of the
--   tenant's caps.
-- - `app_event_rates`: the publish window of one publishing app.
-- - `app_event_erased_people`: people whose ID no later event may store, for an hour after the pass.
-- - `app_event_erasure_jobs`: the people to erase, written by triggers (as migration 0031).
--
-- No foreign key to `apps` cascades, except that of the rates: one cascade over 100,000 rows would hold
-- the purge for long. The purge deletes the rows in batches first, and a row that came in between
-- makes the delete of the app fail, so the purge runs again.
--
-- Expand only (design 12.7, decision 42): new tables, and a wider check of `tenant_keys`. The previous
-- release does not read them. Its changes to members and accounts fire the triggers, which only add a
-- row to the new table of jobs.

-- The foreign keys and the triggers take short locks on tables that are in use. `lock_timeout`
-- ends the step instead of letting their writes wait behind it; the next run tries again.
set local lock_timeout = '10s';

alter table tenant_keys drop constraint tenant_keys_purpose_check;
alter table tenant_keys add constraint tenant_keys_purpose_check
    check (purpose in ('pseudonym', 'app-secrets', 'telemetry-raw', 'app-events'));

create table app_event_subscriptions (
    tenant_id       uuid not null references tenants (id),
    id              uuid not null,
    app_node_id     uuid not null,
    binding         text not null check (binding ~ '^[a-z][a-z0-9_]{0,31}$'),
    -- A topic, or a pattern that ends in `.*`.
    topic           text not null check (length(topic) between 1 and 100),
    source          text not null check (source in ('app', 'node')),
    target_node_id  uuid not null,
    -- The publishing app, for the foreign key.
    target_app_id   uuid generated always as (case when source = 'app' then target_node_id end) stored,
    api             text check (api ~ '^[a-z][a-z0-9_]{0,31}$'),
    -- The scopes that the binding has: a pattern gives only their topics.
    scopes          text[] not null default '{}' check (cardinality(scopes) <= 50),
    state           text not null default 'active' check (state in ('active', 'ended')),
    active_since    timestamptz not null default clock_timestamp(),
    ended_at        timestamptz,
    -- Ruum's own events: the place in the journal up to which deliveries were made.
    last_seq        bigint,
    waiting         integer not null default 0 check (waiting >= 0),
    failed_events   uuid[] not null default '{}' check (cardinality(failed_events) <= 5),
    pauses          integer not null default 0 check (pauses >= 0),
    looks           integer not null default 0 check (looks >= 0),
    paused_until    timestamptz,
    created_at      timestamptz not null default clock_timestamp(),
    primary key (tenant_id, id),
    constraint app_event_subscriptions_once
        unique nulls not distinct (tenant_id, app_node_id, binding, topic, target_node_id, api),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id),
    foreign key (tenant_id, target_app_id) references apps (tenant_id, node_id),
    check ((source = 'app') = (api is not null)),
    check ((source = 'node') = (last_seq is not null)),
    check ((state = 'ended') = (ended_at is not null))
);
create index app_event_subscriptions_target_idx on app_event_subscriptions (tenant_id, target_app_id)
    where target_app_id is not null;

create table app_events (
    tenant_id       uuid not null references tenants (id),
    id              uuid not null,
    source_app_id   uuid not null,
    topic           text not null check (length(topic) between 1 and 100),
    scope           text not null check (length(scope) between 1 and 200),
    on_behalf_of    uuid,
    trace           text check (trace ~ '^00-[0-9a-f]{32}-[0-9a-f]{16}-[0-9a-f]{2}$'),
    -- 256 KiB (the contract), the nonce and the tag.
    content         bytea check (length(content) between 28 and 262172),
    bytes           integer not null,
    key_hash        bytea check (length(key_hash) = 32),
    content_hash    bytea not null check (length(content_hash) = 32),
    subscribers     integer not null check (subscribers > 0),
    open            integer not null check (open >= 0),
    published_at    timestamptz not null,
    primary key (tenant_id, id),
    foreign key (tenant_id, source_app_id) references apps (tenant_id, node_id),
    check (bytes = coalesce(length(content), 0))
);
-- Sealed content does not compress.
alter table app_events alter column content set storage external;
create unique index app_events_key_idx on app_events (tenant_id, source_app_id, key_hash)
    where key_hash is not null;
create index app_events_source_idx on app_events (tenant_id, source_app_id);
-- What may go: the oldest first, for room and when it is old enough.
create index app_events_settled_idx on app_events (tenant_id, published_at, id)
    where open = 0 and content is not null;
create index app_events_emptied_idx on app_events (tenant_id, published_at) where content is null;
create index app_events_person_idx on app_events (tenant_id, on_behalf_of)
    where on_behalf_of is not null;

create table app_event_deliveries (
    tenant_id       uuid not null references tenants (id),
    id              uuid not null,
    subscription_id uuid not null,
    event_id        uuid,
    seq             bigint,
    state           text not null default 'waiting'
                    check (state in ('waiting', 'leased', 'delivered', 'dead', 'dropped')),
    -- Failures that count: the tenth ends it.
    attempts        integer not null default 0 check (attempts >= 0),
    -- The lease is a trial of a paused subscription: a failure does not count.
    trial           boolean not null default false,
    replay          boolean not null default false,
    next_try        timestamptz not null,
    last_try        timestamptz,
    claim_id        uuid,
    lease_until     timestamptz,
    started_at      timestamptz,
    last_status     integer check (last_status between 0 and 65535),
    reason          text check (reason ~ '^[a-z_]{1,32}$'),
    -- Since when it waits: its age counts from here.
    queued_at       timestamptz not null,
    finished_at     timestamptz,
    primary key (tenant_id, id),
    foreign key (tenant_id, subscription_id) references app_event_subscriptions (tenant_id, id),
    foreign key (tenant_id, event_id) references app_events (tenant_id, id),
    check (num_nonnulls(event_id, seq) = 1),
    check ((state = 'leased') = (claim_id is not null)),
    check ((state = 'leased') = (lease_until is not null)),
    check (started_at is null or state = 'leased'),
    check ((state in ('delivered', 'dead', 'dropped')) = (finished_at is not null))
);
-- The queue of each subscription. The claim also steps from tenant to tenant by it.
create index app_event_deliveries_due_idx
    on app_event_deliveries (tenant_id, subscription_id, next_try, id) where state = 'waiting';
-- One delivery at a time for each subscription.
create unique index app_event_deliveries_lease_idx
    on app_event_deliveries (tenant_id, subscription_id) where state = 'leased';
create index app_event_deliveries_expired_idx on app_event_deliveries (lease_until)
    where state = 'leased';
create index app_event_deliveries_queued_idx on app_event_deliveries (tenant_id, queued_at)
    where state = 'waiting';
create index app_event_deliveries_ended_idx on app_event_deliveries (tenant_id, finished_at)
    where state in ('dead', 'dropped') or (state = 'delivered' and event_id is null);
create index app_event_deliveries_event_idx on app_event_deliveries (tenant_id, event_id);
create index app_event_deliveries_subscription_idx
    on app_event_deliveries (tenant_id, subscription_id, id);

create table app_event_usage (
    tenant_id       uuid primary key references tenants (id),
    -- The content, and 512 bytes for each event and each delivery.
    stored_bytes    bigint not null default 0 check (stored_bytes >= 0),
    window_at       timestamptz not null default 'epoch',
    window_count    integer not null default 0 check (window_count >= 0)
);

create table app_event_rates (
    tenant_id       uuid not null references tenants (id),
    app_node_id     uuid not null,
    window_at       timestamptz not null default 'epoch',
    window_count    integer not null default 0 check (window_count >= 0),
    primary key (tenant_id, app_node_id),
    foreign key (tenant_id, app_node_id) references apps (tenant_id, node_id) on delete cascade
);

create table app_event_erased_people (
    tenant_id       uuid not null references tenants (id) on delete cascade,
    user_id         uuid not null,
    erased_at       timestamptz not null default clock_timestamp(),
    primary key (tenant_id, user_id)
);
create index app_event_erased_people_age_idx on app_event_erased_people (erased_at);

-- `all_tenants`: a deleted account. Its pass walks the tenants, and `after_tenant` is how far it is.
create table app_event_erasure_jobs (
    tenant_id       uuid not null references tenants (id) on delete cascade,
    user_id         uuid not null,
    all_tenants     boolean not null,
    after_tenant    uuid,
    generation      bigint generated by default as identity,
    primary key (tenant_id, user_id, all_tenants)
);
-- The pass takes the jobs of all tenants in this order.
create index app_event_erasure_jobs_generation_idx on app_event_erasure_jobs (generation);
create function ruum_app_events_member_erasure() returns trigger language plpgsql as $$
begin
    insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants)
        values (old.tenant_id, old.user_id, false)
        on conflict (tenant_id, user_id, all_tenants)
        do update set generation = excluded.generation;
    return null;
end;
$$;
create trigger app_events_member_erasure after delete on memberships
    for each row execute function ruum_app_events_member_erasure();

create function ruum_app_events_account_erasure() returns trigger language plpgsql as $$
begin
    insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants)
        values (old.tenant_id, old.id, true)
        on conflict (tenant_id, user_id, all_tenants)
        do update set after_tenant = null, generation = excluded.generation;
    return null;
end;
$$;
create trigger app_events_account_erasure after update of deleted_at on users for each row
    when (old.deleted_at is null and new.deleted_at is not null)
    execute function ruum_app_events_account_erasure();
create trigger app_events_account_removed after delete on users
    for each row execute function ruum_app_events_account_erasure();

do $$
declare
    t text;
begin
    foreach t in array array[
        'app_event_subscriptions', 'app_events', 'app_event_deliveries', 'app_event_usage',
        'app_event_rates', 'app_event_erased_people', 'app_event_erasure_jobs'
    ] loop
        execute format('alter table %I enable row level security', t);
        execute format('alter table %I force row level security', t);
        execute format(
            'create policy tenant_isolation on %I
                using (tenant_id = ruum_current_tenant() or ruum_is_system())
                with check (tenant_id = ruum_current_tenant() or ruum_is_system())', t);
    end loop;
end
$$;
