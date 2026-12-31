# An app in the trash gets its subscriptions from the repair (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an app in the trash gets its subscriptions from the repair"
FILE="crates/ruum-core/src/apps/events/subscriptions.rs"
PERL='s/!d\.store\.standing\(tenant, app\)\.await\?\.trashed/(!d.store.standing(tenant, app).await?.trashed || true)/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::the_round_ends_what_no_version_asks_for -- --exact"
PLACEHOLDER=0
