# One who only sees the app reads its undelivered events (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="one who only sees the app reads its undelivered events"
FILE="crates/ruum-core/src/apps/events/resend.rs"
PERL='s/authz::require\(&\*d\.authz, &\*d\.nodes, ctx, app, Role::Edit\)\.await\?;/authz::require(\&*d.authz, \&*d.nodes, ctx, app, Role::View).await?;/'
TESTS="-p ruum-core --lib apps::bindings::tests::resend::who_sees_and_who_sends_again -- --exact"
PLACEHOLDER=0
