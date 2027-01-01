-- The events that this app has handled, and the orders that it made from them.
-- ruum:classes public.received_events.event_id=normal public.received_events.received_at=normal
-- ruum:classes public.orders.id=normal public.orders.total_cents=normal public.orders.received_at=normal
create table received_events (
    event_id uuid primary key,
    received_at timestamptz not null default now()
);

create index received_events_received_at on received_events (received_at);

create table orders (
    id text primary key,
    total_cents bigint not null,
    received_at timestamptz not null default now()
);
