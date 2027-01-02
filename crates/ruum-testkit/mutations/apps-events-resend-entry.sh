# An action leaves no entry of who did it (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an action leaves no entry of who did it"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/crate::journal::postgres::append\(&mut tx, ctx, entry\)\.await\?;/let _ = entry;/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::redelivery -- --exact"
PLACEHOLDER=0
