# A change outside the bound folder becomes a delivery (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a change outside the bound folder becomes a delivery"
FILE="crates/ruum-core/src/apps/events/nodes.rs"
PERL='s/ && touches\(e, r\.target, &inside\[&r\.target\]\)//'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::the_app_hears_only_of_what_it_sees_at_the_delivery -- --exact"
PLACEHOLDER=0
