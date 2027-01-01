# A dead letter whose scope the subscription lost is sent again (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a dead letter whose scope the subscription lost is sent again"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/ and e\.scope = any\(\$5\)\)\)/ and cardinality(\$5::text[]) >= 0))/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::redelivery_has_bounds -- --exact"
PLACEHOLDER=0
