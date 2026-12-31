# A topic has any number of subscriptions (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a topic has any number of subscriptions"
FILE="crates/ruum-core/src/apps/events/subscriptions.rs"
PERL='s/own \+ theirs > MAX_SUBSCRIBERS/own + theirs > usize::MAX/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_topic_has_at_most_twenty_subscriptions -- --exact"
PLACEHOLDER=0
