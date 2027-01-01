# The token of an event has the digest of something else than its body (card EVTBIND; section 21 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the token of an event has the digest of something else than its body"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/"body_sha256": body\.sha256\(\),/"body_sha256": EventBody(event.id.to_string()).sha256(),/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::the_token_covers_the_body_of_its_try_and_names_the_subscription -- --exact"
PLACEHOLDER=0
