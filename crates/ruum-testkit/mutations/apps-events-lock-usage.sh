# Publishers do not wait for each other at the caps (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="publishers do not wait for each other at the caps"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/insert into app_event_usage as u \(tenant_id\) values \(\$1\) \\\n         on conflict \(tenant_id\) do update set stored_bytes \= u\.stored_bytes \\\n         returning stored_bytes\, window_at\, window_count\, clock_timestamp\(\) as now/with i as (insert into app_event_usage (tenant_id) values (\$1) on conflict do nothing) select coalesce(max(stored_bytes), 0)::bigint as stored_bytes, coalesce(max(window_at), now()) as window_at, coalesce(max(window_count), 0) as window_count, clock_timestamp() as now from app_event_usage where tenant_id = \$1/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::storage_cap -- --exact"
PLACEHOLDER=0
