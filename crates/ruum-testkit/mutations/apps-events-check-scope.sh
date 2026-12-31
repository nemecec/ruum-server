# A deploy subscribes to a topic without its scope (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a deploy subscribes to a topic without its scope"
FILE="crates/ruum-core/src/apps/events/subscriptions.rs"
PERL='s/matches\(topic, name\) && scope\.is_some_and\(\|s\| requested\.iter\(\)\.any\(\|r\| r == s\)\)/matches(topic, name) \&\& (scope.is_some() || requested.is_empty())/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_deploy_with_a_subscription_that_gives_nothing_is_refused -- --exact"
PLACEHOLDER=0
