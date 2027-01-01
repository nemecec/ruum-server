# An event from before the present binding is delivered (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an event from before the present binding is delivered"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if h\.queued_at < row\.created_at \{/if h.queued_at < row.created_at \&\& false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::an_event_from_before_the_present_binding_is_dropped -- --exact"
PLACEHOLDER=0
