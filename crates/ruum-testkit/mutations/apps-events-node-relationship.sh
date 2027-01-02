# The app hears of a folder without the relationship (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the app hears of a folder without the relationship"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/if !allowed \{/if false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::the_app_hears_only_of_what_it_sees_at_the_delivery -- --exact"
PLACEHOLDER=0
