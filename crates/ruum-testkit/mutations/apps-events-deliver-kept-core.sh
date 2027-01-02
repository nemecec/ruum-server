# A busy space gets the places that are kept for quiet spaces (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a busy space gets the places that are kept for quiet spaces"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if q\.idle_spaces \{ 1 \}/if false { 1 }/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_kept_place_is_only_for_a_space_that_holds_none -- --exact"
PLACEHOLDER=0
