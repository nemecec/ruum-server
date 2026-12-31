# A binding to an events API is given without the switch (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a binding to an events API is given without the switch"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/protocol == "events" && self\.events_enabled\(\)/protocol == "events"/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::without_the_switch_nothing_with_events_is_accepted -- --exact"
PLACEHOLDER=0
