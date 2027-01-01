# A replay goes back further than the week that an app is told (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a replay goes back further than the week that an app is told"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/\.max\(sub\.now - EVENT_KEPT\)//'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::replays -- --exact"
PLACEHOLDER=0
