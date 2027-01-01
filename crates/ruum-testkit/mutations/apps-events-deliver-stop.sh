# A server that stops claims events (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a server that stops claims events"
FILE="crates/ruum-runtime-api/src/events.rs"
PERL='s/if self\.stop\.is_stopped\(\) \|\| limit == 0 \{/if limit == 0 {/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::a_server_that_stops_claims_nothing -- --exact"
PLACEHOLDER=0
