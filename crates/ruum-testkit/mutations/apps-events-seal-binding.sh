# Sealed content opens in the row of another event (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="sealed content opens as another event"
FILE="crates/ruum-core/src/apps/events/mod.rs"
PERL='s/format\!\(\"ruum\-app\-event\:v1\:\{tenant\}\:\{app\}\:\{event\}\"\)/{ let _ = event; format!("ruum-app-event:v1:{tenant}:{app}") }/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_dump_shows_no_content -- --exact"
PLACEHOLDER=0
