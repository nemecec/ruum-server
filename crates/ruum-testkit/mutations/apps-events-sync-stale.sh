# The round of upkeep leaves a subscription that no version asks for (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the round of upkeep leaves a subscription that no version asks for"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/match self\.repair_subscribed_apps\(\*t\)\.await/match Ok::<usize, Error>(0)/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::the_round_ends_what_no_version_asks_for -- --exact"
PLACEHOLDER=0
