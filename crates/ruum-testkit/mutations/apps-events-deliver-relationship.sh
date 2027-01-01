# An event goes to an app that the relationship store does not know (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an event goes to an app that the relationship store does not know"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if !allowed \{/if !allowed \&\& false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_binding_that_ended_or_was_narrowed_gives_no_request -- --exact"
PLACEHOLDER=0
