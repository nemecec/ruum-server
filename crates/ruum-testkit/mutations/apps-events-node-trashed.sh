# The event says the name of a file in the trash (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the event says the name of a file in the trash"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/if n\.trashed_at\.is_none\(\) =>/if true =>/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::the_app_hears_only_of_what_it_sees_at_the_delivery -- --exact"
PLACEHOLDER=0
