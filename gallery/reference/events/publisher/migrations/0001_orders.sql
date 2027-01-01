-- The orders, and the events that are not yet published.
-- ruum:classes public.orders.id=normal public.orders.total_cents=normal
-- ruum:classes public.waiting_events.id=normal public.waiting_events.topic=normal
-- ruum:classes public.waiting_events.data=personal public.waiting_events.refused=normal
create table orders (
    id text primary key,
    total_cents bigint not null
);

create table waiting_events (
    id uuid primary key default gen_random_uuid(),
    topic text not null,
    data jsonb not null,
    refused text
);
