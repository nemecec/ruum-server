# A dead letter from before the subscription became active again is sent (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a dead letter from before the subscription became active again is sent"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/s\.active_since\.max\(s\.now - RESEND_AGE\)/s.now - RESEND_AGE/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::redelivery_has_bounds -- --exact"
PLACEHOLDER=0
