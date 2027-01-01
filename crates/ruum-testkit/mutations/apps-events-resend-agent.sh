# An agent sends events again (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an agent sends events again"
FILE="crates/ruum-core/src/apps/events/resend.rs"
PERL='s/crate::actor::require_user_actor\(ctx\)\?;\n//'
TESTS="-p ruum-core --lib apps::bindings::tests::resend::who_sees_and_who_sends_again -- --exact"
PLACEHOLDER=0
