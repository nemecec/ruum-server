-- The subscriptions of Ruum's own events that the reader of the journal looks for each second (card R-6e;
-- docs/design-proposals/2026-12-22-app-events.md, section 3.4).
--
-- Expand only (design 12.7, decision 42): one index. The table is empty while the switch of events is off.
set local lock_timeout = '10s';

create index app_event_subscriptions_node_idx on app_event_subscriptions (tenant_id, id)
    where source = 'node' and state = 'active';
