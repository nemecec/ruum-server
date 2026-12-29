# Empty events and their deliveries cost no storage (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="empty events and their deliveries cost no storage"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/let cost \= e\.content\.len\(\) as i64 \+ ROW_BYTES \* \(1 \+ subs\.len\(\) as i64\)\;/let cost = e.content.len() as i64 + 0;/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::storage_cap -- --exact"
PLACEHOLDER=0
