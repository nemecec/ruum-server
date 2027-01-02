# The token of an event names the topic in place of the subscription (card EVTBIND; section 21 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the token of an event names the topic in place of the subscription"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/"subscription": h\.subscription\.topic,/"subscription": event.topic,/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::the_token_covers_the_body_of_its_try_and_names_the_subscription -- --exact"
PLACEHOLDER=0
