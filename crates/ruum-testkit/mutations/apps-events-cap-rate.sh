# An app publishes at any rate (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an app publishes at any rate"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/count\(rate\, limits\.app_rate\, now\)/count(rate, u32::MAX, now)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::rates -- --exact"
PLACEHOLDER=0
