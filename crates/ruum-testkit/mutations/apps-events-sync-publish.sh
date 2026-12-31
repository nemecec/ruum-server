# A new publish of the live version does not repair the subscriptions (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a new publish of the live version does not repair the subscriptions"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/&& self\.subscriptions_complete\(ctx\.tenant, app\)\.await\?//'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_failed_sync_is_repaired_by_the_next_round_and_by_a_new_publish -- --exact"
PLACEHOLDER=0
