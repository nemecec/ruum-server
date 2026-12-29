# A subscription holds any number of waiting deliveries (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a subscription holds any number of waiting deliveries"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/i64\:\:from\(waiting\) \>\= i64\:\:from\(limits\.waiting\)/i64::from(waiting) < 0/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::waiting_cap -- --exact"
PLACEHOLDER=0
