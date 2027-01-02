# The journal is read with the switch off (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the journal is read with the switch off"
FILE="crates/ruum-core/src/apps/events/nodes.rs"
PERL='s/!s\.apps\.events_enabled\(\)/false/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::the_switch_and_the_number_of_subscriptions -- --exact"
PLACEHOLDER=0
