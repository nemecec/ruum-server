# A call that sends nothing waits for the publishes of its space (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a call that sends nothing waits for the publishes of its space"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(let mut tx = self\.tenant\(tenant\)\.await\?;\n)(\s*\/\/ Without a lock)/$1lock_usage(&mut tx, tenant).await?;\n$2/'
TESTS="-p ruum-core --lib apps::events::conformance::resend::postgres_only_a_call_that_changes_something_takes_the_usage_row -- --exact"
PLACEHOLDER=0
