# What is sent again does not count as new events (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="what is sent again does not count as new events"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(ids\.truncate\(n\);\n\s*let window = match count_many\(usage\.window, limits\.tenant_rate, sub\.now, )n as u32/${1}0/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::redelivery_counts_like_new_events -- --exact"
PLACEHOLDER=0
