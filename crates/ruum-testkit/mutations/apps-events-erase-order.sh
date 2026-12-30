# A member who left goes before every deleted account (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a member who left goes before every deleted account"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/order by generation limit 64/order by all_tenants, generation limit 64/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_erasures_take_turns -- --exact"
PLACEHOLDER=0
