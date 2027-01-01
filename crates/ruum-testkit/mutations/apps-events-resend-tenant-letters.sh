# Dead letters of another tenant are changed (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="dead letters of another tenant are changed"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/(finished_at = null, next_try = \$3, queued_at = \$3 \\\n\s*where )tenant_id = \$1/$1\$1::uuid is not null/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
