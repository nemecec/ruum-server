# A replay takes a time that RFC 3339 cannot write in UTC (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a replay takes a time that RFC 3339 cannot write in UTC"
FILE="crates/ruum-core/src/apps/events/resend.rs"
PERL='s/\.filter\(\|at\| \(0\.\.=9999\)\.contains\(&at\.year\(\)\)\)//'
TESTS="-p ruum-core --lib apps::bindings::tests::resend::a_range_at_the_edge_of_the_calendar_is_refused -- --exact"
PLACEHOLDER=0
