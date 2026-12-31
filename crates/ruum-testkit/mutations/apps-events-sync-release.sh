# A release that changes only subscriptions changes nothing (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a release that changes only subscriptions changes nothing"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/(may change only `events\.subscribes`\.\n\s+)self\.sync_event_subscriptions\(ctx\.tenant, app\)\.await\?;/$1/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_release_that_changes_only_the_subscriptions_changes_the_rows -- --exact"
PLACEHOLDER=0
