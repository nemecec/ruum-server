# A count has events that nobody checked for the app (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a count has events that nobody checked for the app"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s/and d\.event_id is null and d\.last_try is not null/and d.event_id is null/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::places_are_sent_again -- --exact"
PLACEHOLDER=0
