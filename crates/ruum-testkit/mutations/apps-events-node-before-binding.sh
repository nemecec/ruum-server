# The app hears of a change from before its binding (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the app hears of a change from before its binding"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/entry\.at < row\.created_at/false/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_change_from_before_the_present_binding_is_dropped -- --exact"
PLACEHOLDER=0
