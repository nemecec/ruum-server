# An app gets an event of its own change, in a circle (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an app gets an event of its own change, in a circle"
FILE="crates/ruum-core/src/apps/events/nodes.rs"
PERL='s/!own_change\(e, r\.app\) && //'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::an_app_gets_no_event_of_its_own_change -- --exact"
PLACEHOLDER=0
