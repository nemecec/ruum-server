# An event of another app than the target is delivered (review of card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an event of another app than the target is delivered"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if event\.app != \*target \{/if event.app != *target \&\& false {/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::an_event_of_another_publisher_is_not_delivered -- --exact"
PLACEHOLDER=0
