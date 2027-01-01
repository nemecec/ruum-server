# A replay starts before the subscription (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a replay starts before the subscription"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/from\.max\(sub\.active_since\)\.max/from.max/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_replay_starts_with_the_subscription -- --exact"
PLACEHOLDER=0
