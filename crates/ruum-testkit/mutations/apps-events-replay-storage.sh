# The rows of a replay take no room (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the rows of a replay take no room"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/let cost = ROW_BYTES \* i64::from\(n\);/let cost = 0;/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_replay_has_a_budget_of_its_own -- --exact"
PLACEHOLDER=0
