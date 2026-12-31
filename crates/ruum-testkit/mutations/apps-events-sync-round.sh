# The round of upkeep does not find an app without its subscriptions (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the round of upkeep does not find an app without its subscriptions"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/page\.add\(self\.repair_subscriptions_of\(tenant, app\)\.await\);/let _ = app;/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_failed_sync_is_repaired_by_the_next_round_and_by_a_new_publish -- --exact"
PLACEHOLDER=0
