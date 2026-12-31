# The repair of a cut release forgets the subscriptions (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the repair of a cut release forgets the subscriptions"
FILE="crates/ruum-core/src/apps/deployments/runs.rs"
PERL='s/self\.sync_event_subscriptions\(tenant, app\)\.await\?;//'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_failed_sync_is_repaired_by_the_next_round_and_by_a_new_publish -- --exact"
PLACEHOLDER=0
