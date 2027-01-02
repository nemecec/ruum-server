# A space has any number of subscriptions to folders (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a space has any number of subscriptions to folders"
FILE="crates/ruum-core/src/apps/events/subscriptions.rs"
PERL='s/n > super::nodes::NODE_SUBSCRIPTIONS/n == 0/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::the_switch_and_the_number_of_subscriptions -- --exact"
PLACEHOLDER=0
